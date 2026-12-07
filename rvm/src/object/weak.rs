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
//!    the entry objects are forwarded.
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

/// Objects that own Rust memory (mutexes, condition variables, threads):
/// (object, data, free). When the object dies, `free(data)` runs.
type Finalizer = (u64, usize, fn(usize));
static FINALIZERS: Mutex<Vec<Finalizer>> = Mutex::new(Vec::new());

/// Run `free(data)` once `obj` is unreachable.
pub fn add_finalizer(obj: Value, data: usize, free: fn(usize)) {
    FINALIZERS.lock().unwrap().push((obj.0, data, free));
}

pub fn register_types() {
    T_WEAK_ENTRY.get_or_init(|| {
        register_type(TypeDesc { name: "weak-entry", scan: Scan::None, print: None, equal: None, finalize: None })
    });
    T_WEAK_BUCKETS.get_or_init(|| {
        register_type(TypeDesc { name: "weak-buckets", scan: Scan::None, print: None, equal: None, finalize: None })
    });
    // payload 0: registered chain (weak), payload 1: ready chain (kept
    // alive by `process`, not by scanning). Both are `weak-entry` chains.
    T_GUARDIAN.get_or_init(|| {
        register_type(TypeDesc { name: "guardian", scan: Scan::None, print: None, equal: None, finalize: None })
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
    #[cfg(feature = "heap-tree")]
    heap::write_barrier(v, i, x);
    init(v, i, x);
}

// ---------------------------------------------------------------- guardians

pub fn make_guardian() -> Value {
    let g = alloc_object(guardian_type(), 2, NIL);
    register(g);
    g
}

pub fn is_guardian(v: Value) -> bool {
    is(v, guardian_type())
}

pub fn guard(g: Value, obj: Value) {
    if !obj.is_heap() {
        return; // never collected
    }
    let e = make_entry(obj, NIL, get(g, 0));
    put(g, 0, e);
}

/// The next collected object, if any.
pub fn guardian_pop(g: Value) -> Option<Value> {
    let r = get(g, 1);
    if r == NIL {
        return None;
    }
    put(g, 1, get(r, 2));
    Some(get(r, 0))
}

/// (registered, ready) counts, for printing.
pub fn guardian_counts(g: Value) -> (usize, usize) {
    let mut n = 0;
    let mut e = get(g, 0);
    while e != NIL {
        n += 1;
        e = get(e, 2);
    }
    let mut m = 0;
    let mut r = get(g, 1);
    while r != NIL {
        m += 1;
        r = get(r, 2);
    }
    (n, m)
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

/// Step 2 for one guardian: resurrect unreached objects. True if any.
fn resurrect(tr: &mut dyn WeakTracer, g: Value) -> bool {
    let mut changed = false;
    let mut prev = NIL;
    let mut e = get(g, 0);
    while e != NIL {
        let next = get(e, 2);
        let obj = get(e, 0);
        if !tr.is_live(obj) {
            // Move the entry from the registered chain to the ready chain.
            if prev == NIL { put(g, 0, next) } else { put(prev, 2, next) }
            tr.trace(obj);
            put(e, 2, get(g, 1));
            put(g, 1, e);
            changed = true;
        } else {
            prev = e;
        }
        e = next;
    }
    changed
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

/// Step 3 for one table (already forwarded): unlink dead entries, forward
/// the rest.
fn clear_table(tr: &mut dyn WeakTracer, t: Value) {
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
    for &t in &live {
        if !is(t, guardian_type()) {
            clear_table(tr, t);
        }
    }
    // Step 3: guardians.
    for &g in &live {
        if is(g, guardian_type()) {
            changed |= resurrect(tr, g);
        }
    }
    if changed {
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
    fins.retain_mut(|(o, data, free)| {
        let v = Value(*o);
        if !tr.owns(v) || tr.is_live(v) {
            *o = tr.trace(v).0;
            true
        } else {
            dead.push((*data, *free));
            false
        }
    });
    drop(fins);
    for (data, free) in dead {
        free(data);
    }
    false
}
