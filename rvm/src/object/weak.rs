//! Weak references: weak hash tables and guardians (kernel half; the
//! primitives are in `runtime::hashtab` and `runtime::system`).
//!
//! A weak table keeps its entries in objects the collector does not scan
//! (`weak-buckets`, `weak-entry`), so tracing the table reaches neither
//! keys nor values. Every weak table and guardian is in a process-wide
//! registry; after the strong closure the collector calls [`process`]:
//!
//! 1. Ephemerons: an entry whose weak side is live keeps its other side
//!    alive (weak-key: a live key keeps its value). Repeated until nothing
//!    new is reached.
//! 2. Clearing: entries whose weak side died are unlinked; survivors and
//!    the entry objects are forwarded. Weak words that held a dead object
//!    become FALSE. When C code is to run as a finalizer now, what a dead
//!    entry held strongly is kept for this collection, as in Guile, where
//!    the entry goes after it: libraries say with a weak table which object
//!    must outlive another until its finalizer has run (Guile-Git: a
//!    commit, its repository).
//! 3. Guardians: each registered object that is still unreached is moved
//!    to its guardian's ready list and kept alive (resurrected). If any
//!    was, the collector closes over it and step 1 runs again. Clearing
//!    first matches Guile (BDW-GC short disappearing links): a weak entry
//!    for a resurrected object is gone.
//! 4. Dead tables and guardians leave the registry.
//!
//! Guile's BDW-GC has no ephemerons: a weak-key entry whose value refers
//! to its own key is never collected there; here it is.

use super::*;
use crate::heap::WeakTracer;

static T_WEAK_ENTRY: OnceLock<u16> = OnceLock::new();
static T_WEAK_BUCKETS: OnceLock<u16> = OnceLock::new();
static T_GUARDIAN: OnceLock<u16> = OnceLock::new();

/// Weak tables and guardians, by address. Only touched by mutators under
/// the lock, and by the collector while mutators are stopped.
static REGISTRY: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// Objects that own memory outside the heap (buffers, compiled
/// regexes, mutexes, fibers): (object, data, bytes, free, whether `free`
/// runs C code of the program's). When the object dies, `free(data, bytes)`
/// runs and its `bytes` leave the collector's count of external memory
/// (`heap::external`).
type Finalizer = (u64, usize, usize, fn(usize, usize), bool);
static FINALIZERS: Mutex<Vec<Finalizer>> = Mutex::new(Vec::new());

/// Run `free(data, bytes)` once `obj` is unreachable; `obj` owns `bytes` until
/// then.
pub fn add_finalizer(obj: Value, data: usize, bytes: usize, free: fn(usize, usize)) {
    add(obj, data, bytes, free, false);
}

/// The same when `free` runs C code of the program's, which may use objects
/// that `obj` only names (step 2).
pub fn add_c_finalizer(obj: Value, data: usize, bytes: usize, free: fn(usize, usize)) {
    add(obj, data, bytes, free, true);
}

fn add(obj: Value, data: usize, bytes: usize, free: fn(usize, usize), runs_c: bool) {
    FINALIZERS.lock().unwrap().push((obj.0, data, bytes, free, runs_c));
    crate::heap::external(bytes, true);
}

/// Words that name an object without keeping it (`weak_words`).
static WORDS: Mutex<Vec<&'static [AtomicU64]>> = Mutex::new(Vec::new());

/// `n` words, never released, that `set_root_word` writes: FALSE at
/// first, and again once the object in them dies.
pub fn weak_words(n: usize) -> &'static [AtomicU64] {
    let w: &'static [AtomicU64] = Box::leak((0..n).map(|_| AtomicU64::new(FALSE.0)).collect());
    WORDS.lock().unwrap().push(w);
    w
}

pub fn register_types() {
    T_WEAK_ENTRY.get_or_init(|| {
        register_type(TypeDesc { name: "weak-entry", scan: Scan::None, print: None, equal: None })
    });
    T_WEAK_BUCKETS.get_or_init(|| {
        register_type(TypeDesc { name: "weak-buckets", scan: Scan::None, print: None, equal: None })
    });
    // payload 0: registered chain (weak), payload 1: ready chain (kept
    // alive by `process`, not by scanning). Both are `weak-entry` chains.
    T_GUARDIAN.get_or_init(|| {
        register_type(TypeDesc { name: "guardian", scan: Scan::None, print: None, equal: None })
    });
}

fn entry_type() -> u16 {
    *T_WEAK_ENTRY.get().unwrap()
}

pub fn guardian_type() -> u16 {
    *T_GUARDIAN.get().unwrap()
}

/// `[key, value, next]`; the next link is NIL at the end of a chain.
pub fn make_entry(key: Value, val: Value, next: Value) -> Value {
    let e = alloc_object(entry_type(), 3, NIL);
    init(e, 0, key);
    init(e, 1, val);
    init(e, 2, next);
    e
}

pub fn make_buckets(n: usize) -> Value {
    alloc_object(*T_WEAK_BUCKETS.get().unwrap(), n, NIL)
}

/// For publishing (heap tree): visit every payload word of a weak object
/// (entries, buckets, guardians hold values the collector does not scan).
/// False if `v` is not one.
pub fn scan_weak(v: Value, f: &mut dyn FnMut(*mut u64)) -> bool {
    let t = type_of(v);
    if t != entry_type() && t != *T_WEAK_BUCKETS.get().unwrap() && t != guardian_type() {
        return false;
    }
    for i in 0..len_of(v) {
        f(unsafe { ptr(v).add(1 + i) });
    }
    true
}

pub fn register(v: Value) {
    REGISTRY.lock().unwrap().push(v.0);
}

// Writes into unscanned objects need no barrier: every collection visits
// every registered table.
#[inline]
pub fn put(v: Value, i: usize, x: Value) {
    // The heap tree still has to see a store that publishes `x`.
    set(v, i, x);
}

// ---------------------------------------------------------------- guardians

pub fn make_guardian() -> Value {
    let g = alloc_object(guardian_type(), 2, NIL);
    register(g);
    g
}

/// Threads share a guardian, so both chains change by compare-and-swap. An
/// entry cannot leave a chain and come back between the load and the swap:
/// only a collection fills the ready chain, and none runs here (no poll).
fn swap_head(g: Value, chain: usize, from: Value, to: Value) -> bool {
    use std::sync::atomic::Ordering::SeqCst;
    crate::heap::store(g, to, || slot(g, chain).compare_exchange(from.0, to.0, SeqCst, SeqCst).is_ok())
}

pub fn guard(g: Value, obj: Value) {
    if !obj.is_heap() {
        return; // never collected
    }
    let e = make_entry(obj, NIL, NIL);
    loop {
        let head = get(g, 0);
        put(e, 2, head);
        if swap_head(g, 0, head, e) {
            return;
        }
    }
}

/// The next collected object, if any: each goes to one caller.
pub fn guardian_pop(g: Value) -> Option<Value> {
    loop {
        let r = get(g, 1);
        if r == NIL {
            return None;
        }
        if swap_head(g, 1, r, get(r, 2)) {
            return Some(get(r, 0));
        }
    }
}

// ---------------------------------------------------------------- collector

const WK: i64 = hashtab::WEAK_KEY;
const WV: i64 = hashtab::WEAK_VALUE;

fn table_weakness(t: Value) -> i64 {
    hashtab::weakness(t)
}

/// Step 1 for one table: keep the strong side of entries whose weak side
/// is live. True if that reached something new.
fn propagate(tr: &mut dyn WeakTracer, t: Value) -> bool {
    let w = table_weakness(t);
    if w == WK | WV {
        return false;
    }
    let b = get(t, 0);
    let mut changed = false;
    for i in 0..len_of(b) {
        let mut e = get(b, i);
        while e != NIL {
            let (k, v) = (get(e, 0), get(e, 1));
            let (weak, strong) = if w == WK { (k, v) } else { (v, k) };
            if tr.is_live(weak) && !tr.is_live(strong) {
                tr.trace(strong);
                changed = true;
            }
            e = get(e, 2);
        }
    }
    changed
}

/// Step 3 for one guardian: unlink the entries of unreached objects into
/// `dead`. Nothing is traced until every guardian has been asked, so an
/// object guarded twice is found unreached twice.
fn take_unreached(tr: &mut dyn WeakTracer, g: Value, dead: &mut Vec<(Value, Value)>) {
    let mut prev = NIL;
    let mut e = get(g, 0);
    while e != NIL {
        let next = get(e, 2);
        if !tr.is_live(get(e, 0)) {
            if prev == NIL { put(g, 0, next) } else { put(prev, 2, next) }
            dead.push((g, e));
        } else {
            prev = e;
        }
        e = next;
    }
}

/// The lengths of a guardian's registered and ready chains.
pub fn guardian_counts(g: Value) -> (usize, usize) {
    let len = |mut e: Value| {
        let mut n = 0;
        while e != NIL {
            n += 1;
            e = get(e, 2);
        }
        n
    };
    (len(get(g, 0)), len(get(g, 1)))
}

/// Ready objects are strong until popped. True if one was unreached.
fn keep_ready(tr: &mut dyn WeakTracer, g: Value) -> bool {
    let mut changed = false;
    let mut e = get(g, 1);
    while e != NIL {
        let obj = get(e, 0);
        if !tr.is_live(obj) {
            tr.trace(obj);
            changed = true;
        }
        e = get(e, 2);
    }
    changed
}

/// Forward a chain of entries starting in slot `i` of `head`; with
/// slot 0 of each entry is forwarded.
fn forward_chain(tr: &mut dyn WeakTracer, head: Value, i: usize) {
    let mut prev = NIL;
    let mut e = get(head, i);
    while e != NIL {
        let ne = tr.trace(e);
        let next = get(ne, 2);
        put(ne, 0, tr.trace(get(ne, 0)));
        if prev == NIL { put(head, i, ne) } else { put(prev, 2, ne) }
        prev = ne;
        e = next;
    }
}

/// Step 2 for one table (already forwarded): unlink dead entries, forward
/// the rest. What a dead entry held strongly goes to `held`, if there is one.
fn clear_table(tr: &mut dyn WeakTracer, t: Value, mut held: Option<&mut Vec<Value>>) {
    let w = table_weakness(t);
    let b = get(t, 0);
    let mut removed = 0i64;
    for i in 0..len_of(b) {
        let mut prev = NIL;
        let mut e = get(b, i);
        while e != NIL {
            let (k, v, next) = (get(e, 0), get(e, 1), get(e, 2));
            let keep = (w & WK == 0 || tr.is_live(k)) && (w & WV == 0 || tr.is_live(v));
            if keep {
                let ne = tr.trace(e);
                let (k, v) = (tr.trace(k), tr.trace(v));
                put(ne, 0, k);
                put(ne, 1, v);
                if prev == NIL { put(b, i, ne) } else { put(prev, 2, ne) }
                prev = ne;
            } else {
                removed += 1;
                if let Some(held) = &mut held {
                    held.extend((w & WK == 0).then_some(k));
                    held.extend((w & WV == 0).then_some(v));
                }
            }
            e = next;
        }
        if prev == NIL { put(b, i, NIL) } else { put(prev, 2, NIL) }
    }
    if removed > 0 {
        init(t, 1, Value::fix(get(t, 1).fix_val() - removed));
    }
}

/// Step 3 for one guardian.
fn clear_guardian(tr: &mut dyn WeakTracer, g: Value) {
    forward_chain(tr, g, 0);
    forward_chain(tr, g, 1);
}

/// The collector hook (see the module comment).
///
/// An object the collector copied has its header overwritten by the
/// forwarding pointer, so nothing here reads a registrant's header before
/// `trace` has returned its new copy.
pub fn process(tr: &mut dyn WeakTracer) -> bool {
    mark_symbols(tr);
    let mut reg = REGISTRY.lock().unwrap();
    let mut live = Vec::with_capacity(reg.len());
    // Registrants another task owns (a local collection): kept, untouched.
    let mut others = Vec::new();
    for &a in reg.iter() {
        let v = Value(a);
        if !tr.owns(v) {
            others.push(a);
        } else if tr.is_live(v) {
            live.push(tr.trace(v));
        }
    }
    // Step 1: ephemerons, to a fixpoint (the collector closes over what we
    // trace and calls again).
    let mut changed = false;
    for &t in &live {
        changed |= if is(t, guardian_type()) { keep_ready(tr, t) } else { propagate(tr, t) };
    }
    if changed {
        return true;
    }
    // Step 2: clear tables before guardians resurrect anything, so an
    // entry for a resurrected object is gone, as with Guile's short
    // disappearing links. Idempotent, so later rounds repeat it safely.
    // Weak-key tables first: a value they hold is still in the weak-value
    // table that names it, which then holds its key a collection longer.
    // (Every object with a finalizer that `define-wrapped-pointer-type`
    // wraps is such a value, and its pointer such a key.)
    let dying = |tr: &dyn WeakTracer, o: u64| tr.owns(Value(o)) && !tr.is_live(Value(o));
    let c_runs = FINALIZERS.lock().unwrap().iter().any(|&(o, .., runs_c)| runs_c && dying(tr, o));
    for weak_values in [false, true] {
        let mut held = Vec::new();
        for &t in &live {
            if !is(t, guardian_type()) && (table_weakness(t) == WV) == weak_values {
                clear_table(tr, t, c_runs.then_some(&mut held));
            }
        }
        held.retain(|&v| !tr.is_live(v));
        for &v in &held {
            tr.trace(v);
        }
        if !held.is_empty() {
            return true;
        }
    }
    for w in WORDS.lock().unwrap().iter().flat_map(|b| b.iter()) {
        let v = Value(w.load(Relaxed));
        if tr.owns(v) && !tr.is_live(v) {
            w.store(FALSE.0, Relaxed);
        }
    }
    // Step 3: guardians.
    let mut dead = Vec::new();
    for &g in &live {
        if is(g, guardian_type()) {
            take_unreached(tr, g, &mut dead);
        }
    }
    // Resurrect: the entries move to the ready chains, in guarding order.
    for &(g, e) in dead.iter().rev() {
        tr.trace(get(e, 0));
        put(e, 2, get(g, 1));
        put(g, 1, e);
    }
    if !dead.is_empty() {
        return true;
    }
    // Step 4: forward guardian chains; dead registrants leave.
    for &g in &live {
        if is(g, guardian_type()) {
            clear_guardian(tr, g);
        }
    }
    *reg = live.iter().map(|v| v.0).chain(others).collect();
    // Step 5: finalizers of dead objects (Rust memory only).
    let mut fins = FINALIZERS.lock().unwrap();
    let mut dead = Vec::new();
    fins.retain_mut(|(o, data, bytes, free, _)| {
        let v = Value(*o);
        if !tr.owns(v) || tr.is_live(v) {
            *o = tr.trace(v).0;
            true
        } else {
            dead.push((*data, *bytes, *free));
            false
        }
    });
    drop(fins);
    // Newest first, as destructors run: what was made from another object
    // goes before it.
    for (data, bytes, free) in dead.into_iter().rev() {
        free(data, bytes);
        crate::heap::external(bytes, false);
    }
    // Step 6: symbols nothing holds (in a local collection every symbol of
    // the table is pinned).
    if tr.is_global() {
        sweep_symbols(tr);
    }
    false
}
