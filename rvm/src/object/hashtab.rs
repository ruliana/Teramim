//! Hash tables (kernel data structure: module obarrays are hash tables;
//! the Scheme-visible primitives are the `runtime::hashtab` plugin).
//!
//! Layout, as in Guile: a vector of buckets, each bucket a list of
//! handles `(key . value)`. Handles are the pairs `hash-get-handle`
//! returns, so `set-cdr!` on a handle updates the table.
//!
//! ```text
//!   payload 0  buckets (vector)
//!   payload 1  entry count (fixnum)
//!   payload 2  flags (fixnum): kind, weakness
//!   payload 3  unused
//!   payload 4  lock word (fixnum 0 or 1)
//! ```
//!
//! Thread safety: once a second VM thread exists, every operation holds
//! the table's spin lock (payload 4). Guile's weak tables lock internally,
//! and object properties (`thread-join-data`) are weak tables shared by
//! all threads, so every table locks. Operations run no Scheme code and
//! reach no safepoint poll, so a holder never waits for a collection.
//!
//! No address as identity (section 4): keys that are symbols or keywords
//! hash by their stored name hash, immediates by their bits. Other heap
//! keys hash by address, which is stable: the collector never moves an
//! object.
//!
//! Weak tables chain `weak-entry` objects `[key, value, next]` from a
//! `weak-buckets` vector, neither scanned by the collector (see
//! `object::weak`). An entry doubles as the handle internally; Guile
//! refuses handle access on weak tables, and so do the primitives.

use super::*;
use crate::sync::OnceLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Eq = 0,
    Eqv = 1,
    Equal = 2,
}

pub const WEAK_KEY: i64 = 1 << 4;
pub const WEAK_VALUE: i64 = 1 << 5;
const KIND_MASK: i64 = 3;

static T_HASHTABLE: OnceLock<u16> = OnceLock::new();

pub fn register_type() {
    T_HASHTABLE.get_or_init(|| {
        super::register_type(TypeDesc {
            name: "hash-table",
            scan: Scan::From(0),
            print: Some(print_table),
            equal: None,
        })
    });
}

/// `#<hash-table ADDR n/size>`, or `#<weak-table n/size>`, as Guile.
fn print_table(t: Value, _write: bool, out: &mut String) {
    let size = len_of(get(t, 0));
    if is_weak(t) {
        out.push_str(&format!("#<weak-table {}/{}>", count(t), size));
    } else {
        out.push_str(&format!("#<hash-table {:x} {}/{}>", t.0, count(t), size));
    }
}

#[inline]
pub fn type_id() -> u16 {
    *T_HASHTABLE.get().expect("hash table type not registered")
}

pub fn is_table(v: Value) -> bool {
    is(v, type_id())
}

fn flags(t: Value) -> i64 {
    get(t, 2).fix_val()
}

pub fn kind(t: Value) -> Kind {
    match flags(t) & KIND_MASK {
        0 => Kind::Eq,
        1 => Kind::Eqv,
        _ => Kind::Equal,
    }
}

pub fn weakness(t: Value) -> i64 {
    flags(t) & (WEAK_KEY | WEAK_VALUE)
}

/// libguile's bucket-vector sizes (hashtab.c); a table prints its size.
const SIZES: [usize; 24] = [
    31, 61, 113, 223, 443, 883, 1759, 3517, 7027, 14051, 28099, 56197, 112363, 224717, 449419, 898823, 1797641,
    3595271, 7190537, 14381041, 28762081, 57524111, 115048217, 230096423,
];
/// Bit position in the flags of the index of the size the table was made
/// with: it never shrinks below that.
const MIN_SHIFT: u32 = 8;

fn size_index(n: usize) -> usize {
    SIZES.iter().position(|&s| s == n).expect("hash table size")
}

fn min_index(t: Value) -> usize {
    (flags(t) >> MIN_SHIFT) as usize
}

pub fn make(kind: Kind, weak: i64, size: usize) -> Value {
    let i = SIZES.iter().position(|&s| s >= size).unwrap_or(SIZES.len() - 1);
    let n = SIZES[i];
    let t = alloc_object(type_id(), 5, Value::fix(0));
    init(t, 0, if weak != 0 { super::weak::make_buckets(n) } else { make_vector(n, NIL) });
    init(t, 2, Value::fix(kind as i64 | weak | (i as i64) << MIN_SHIFT));
    if weak != 0 {
        super::weak::register(t);
    }
    t
}

/// Set once the program has a second thread (never cleared).
static SHARED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Called before a second VM thread starts.
pub fn enable_locking() {
    SHARED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// A table whose lock this thread holds: the one way to what the lock
/// guards, the buckets and the count. No collection can run while it is
/// held (no poll).
struct Locked {
    t: Value,
    alone: bool,
}

impl Drop for Locked {
    #[inline]
    fn drop(&mut self) {
        if !self.alone {
            slot(self.t, LOCK).store(Value::fix(0).0, std::sync::atomic::Ordering::Release);
        }
    }
}

const BUCKETS: usize = 0;
const COUNT: usize = 1;
const LOCK: usize = 4;

#[inline]
fn lock(t: Value) -> Locked {
    use std::sync::atomic::Ordering::{Acquire, Relaxed};
    if !SHARED.load(Relaxed) {
        // Only this thread exists, and only it could start another.
        return Locked { t, alone: true };
    }
    let (free, held) = (Value::fix(0).0, Value::fix(1).0);
    let s = slot(t, LOCK);
    let mut spins = 0u32;
    while s.compare_exchange_weak(free, held, Acquire, Relaxed).is_err() {
        spins += 1;
        if spins < 64 { std::hint::spin_loop() } else { std::thread::yield_now() }
    }
    Locked { t, alone: false }
}

#[inline]
fn is_weak(t: Value) -> bool {
    weakness(t) != 0
}

// Chains: a strong bucket is a list of handles; a weak bucket is a chain
// of entries that are their own handles.
#[inline]
fn link_handle(weak: bool, l: Value) -> Value {
    if weak { l } else { get(l, 0) }
}
#[inline]
fn link_next(weak: bool, l: Value) -> Value {
    if weak { get(l, 2) } else { get(l, 1) }
}
#[inline]
fn set_next(weak: bool, l: Value, n: Value) {
    if weak { super::weak::put(l, 2, n) } else { set(l, 1, n) }
}
#[inline]
fn set_bucket(weak: bool, b: Value, j: usize, l: Value) {
    if weak { super::weak::put(b, j, l) } else { set(b, j, l) }
}

pub fn count(t: Value) -> usize {
    get(t, COUNT).fix_val() as usize
}

// ---------------------------------------------------------------- hashing

#[inline]
fn mix(x: u64) -> u64 {
    // splitmix64 finalizer
    let mut z = x.wrapping_add(0x9e3779b97f4a7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}

/// Hash for `eq?`. Heap objects other than symbols and keywords hash by
/// address: the collector never moves an object.
#[inline]
pub fn hash_eq(v: Value) -> u64 {
    if !v.is_heap() {
        return mix(v.0);
    }
    match type_of(v) {
        T_SYMBOL => symbol_hash(v),
        T_KEYWORD => mix(symbol_hash(get(v, 0))),
        _ => mix(v.0),
    }
}

/// Hash for `eqv?`: numbers by value, else as `eq?`.
pub fn hash_eqv(v: Value) -> u64 {
    if v.is_heap() && type_of(v) == T_FLONUM {
        return mix(flonum_val(v).to_bits());
    }
    if v.is_heap() {
        if let Some(h) = number_hash(v) {
            return h;
        }
    }
    hash_eq(v)
}

/// Value hash of non-fixnum exact numbers (bignums, rationals), if `v` is one.
fn number_hash(v: Value) -> Option<u64> {
    let f = NUMBER_HASH.get()?;
    f(v)
}

/// Set by the numeric tower plugin.
pub static NUMBER_HASH: OnceLock<fn(Value) -> Option<u64>> = OnceLock::new();

/// Hash for `equal?`: structure for pairs, vectors and strings (bounded
/// depth), else as `eqv?`.
pub fn hash_equal(v: Value) -> u64 {
    fn go(v: Value, depth: u32) -> u64 {
        if depth == 0 || !v.is_heap() {
            if v.is_heap() {
                return 0;
            }
            return mix(v.0);
        }
        match type_of(v) {
            T_PAIR => mix(go(get(v, 0), depth - 1) ^ go(get(v, 1), depth - 1).rotate_left(17)),
            T_VECTOR => {
                let n = len_of(v);
                let mut h = mix(n as u64);
                for i in 0..n.min(8) {
                    h = mix(h ^ go(get(v, i), depth - 1));
                }
                h
            }
            T_STRING => {
                let mut h: u64 = 0xcbf29ce484222325;
                string_for_each(v, |c| {
                    h ^= c as u64;
                    h = h.wrapping_mul(0x100000001b3);
                });
                h
            }
            _ if crate::runtime::foreign::is_pointer(v) => mix(crate::runtime::foreign::address(v)),
            // Hashes must agree with `equal?`, which compares these by
            // content: structs by vtable and fields, syntax objects by
            // expression, wrap and module.
            T_STRUCT => {
                let vt = hash_eq(get(v, 0));
                let n = len_of(v);
                let mut h = mix(vt ^ n as u64);
                for i in 1..n.min(5) {
                    let x = get(v, i);
                    if x != v {
                        h = mix(h ^ go(x, depth - 1));
                    }
                }
                h
            }
            t if crate::runtime::system::is_syntax(v) => {
                let mut h = mix(t as u64);
                for i in 0..3 {
                    h = mix(h ^ go(get(v, i), depth - 1));
                }
                h
            }
            t if crate::object::desc(t).is_some_and(|d| d.equal.is_some()) => mix(t as u64),
            _ => hash_eqv(v),
        }
    }
    go(v, 4)
}

/// Guile's hash (runtime/hashtab.rs), which `hash', `hashv' and `hashq'
/// return.
pub fn hash_for(kind: Kind, v: Value) -> u64 {
    crate::runtime::hashtab::guile_hash(kind, v)
}

/// Whether the key `a` of an entry matches `b`. As in weak-table.c, a weak
/// table compares only keys of the same hash (looked at last here: it is
/// not stored).
fn same(kind: Kind, weak: bool, a: Value, b: Value) -> Eq {
    match kind {
        Kind::Eq => Ok(a == b),
        Kind::Eqv => Ok(eqv(a, b)),
        Kind::Equal => match equal(a, b) {
            Err(_) if weak && hash_for(kind, a) != hash_for(kind, b) => Ok(false),
            r => r,
        },
    }
}

// ---------------------------------------------------------------- access

impl Locked {
    fn buckets(&self) -> Value {
        get(self.t, BUCKETS)
    }
    fn set_buckets(&self, b: Value) {
        set(self.t, BUCKETS, b)
    }
    fn count(&self) -> usize {
        count(self.t)
    }
    fn set_count(&self, n: usize) {
        set(self.t, COUNT, Value::fix(n as i64))
    }

    /// libguile's resize rule (scm_i_rehash): a table grows one size past
    /// 9/10 full, and shrinks below 1/4 full to the largest size that is
    /// again at least 1/4 full, never below its initial size. None: stay.
    fn wanted_size(&self) -> Option<usize> {
        let n = self.count();
        let i = size_index(len_of(self.buckets()));
        if n > 9 * SIZES[i] / 10 {
            return SIZES.get(i + 1).copied();
        }
        let min = min_index(self.t);
        let mut j = i;
        while j > min && n < SIZES[j] / 4 {
            j -= 1;
        }
        (j != i).then(|| SIZES[j])
    }

    fn rehash(&self, n: usize) {
        let kind = kind(self.t);
        let old = self.buckets();
        let w = is_weak(self.t);
        let b = if w { super::weak::make_buckets(n) } else { make_vector(n, NIL) };
        for i in 0..len_of(old) {
            let mut l = get(old, i);
            while l != NIL {
                let next = link_next(w, l);
                let h = link_handle(w, l);
                let hv = hash_for(kind, get(h, 0));
                let j = (hv % n as u64) as usize;
                // Reuse the spine link: relink it into the new bucket.
                set_next(w, l, get(b, j));
                set_bucket(w, b, j, l);
                l = next;
            }
        }
        self.set_buckets(b);
    }

    fn bucket_of(&self, key: Value) -> (Value, usize) {
        let b = self.buckets();
        let h = hash_for(kind(self.t), key);
        (b, (h % len_of(b) as u64) as usize)
    }

    fn handle(&self, key: Value) -> Result<Option<Value>, NoAnswer> {
        let kind = kind(self.t);
        let w = is_weak(self.t);
        let (b, j) = self.bucket_of(key);
        let mut l = get(b, j);
        while l != NIL {
            let h = link_handle(w, l);
            if same(kind, w, get(h, 0), key)? {
                return Ok(Some(h));
            }
            l = link_next(w, l);
        }
        Ok(None)
    }

    fn make_handle(&self, key: Value, init_val: Value) -> Result<Value, NoAnswer> {
        if let Some(h) = self.handle(key)? {
            return Ok(h);
        }
        let (b, j) = self.bucket_of(key);
        let h = if is_weak(self.t) {
            let e = super::weak::make_entry(key, init_val, get(b, j));
            super::weak::put(b, j, e);
            e
        } else {
            let h = cons(key, init_val);
            set(b, j, cons(h, get(b, j)));
            h
        };
        let n = self.count() + 1;
        self.set_count(n);
        if let Some(size) = self.wanted_size() {
            self.rehash(size);
        }
        Ok(h)
    }
}

/// The handle `(key . value)` for `key`, if present.
pub fn get_handle(t: Value, key: Value) -> Result<Option<Value>, NoAnswer> {
    lock(t).handle(key)
}

pub fn lookup(t: Value, key: Value) -> Result<Option<Value>, NoAnswer> {
    Ok(lock(t).handle(key)?.map(|h| get(h, 1)))
}

/// The handle for `key`, created with `init` if absent.
pub fn create_handle(t: Value, key: Value, init_val: Value) -> Result<Value, NoAnswer> {
    lock(t).make_handle(key, init_val)
}

/// `expect` text of the VM's own tables, which are keyed by `eq?` or `eqv?`.
pub const OWN_KEYS: &str = "eq? and eqv? keys need no generic";

pub fn insert(t: Value, key: Value, val: Value) -> Result<(), NoAnswer> {
    let g = lock(t);
    let h = g.make_handle(key, val)?;
    if is_weak(t) { super::weak::put(h, 1, val) } else { set(h, 1, val) }
    Ok(())
}

/// Remove `key`; returns its handle if it was present.
pub fn remove(t: Value, key: Value) -> Result<Option<Value>, NoAnswer> {
    let g = lock(t);
    let kind = kind(t);
    let w = is_weak(t);
    let (b, j) = g.bucket_of(key);
    let mut prev = FALSE;
    let mut l = get(b, j);
    while l != NIL {
        let h = link_handle(w, l);
        if same(kind, w, get(h, 0), key)? {
            let next = link_next(w, l);
            if prev == FALSE {
                set_bucket(w, b, j, next);
            } else {
                set_next(w, prev, next);
            }
            g.set_count(g.count() - 1);
            if let Some(size) = g.wanted_size() {
                g.rehash(size);
            }
            return Ok(Some(if w { cons(get(h, 0), get(h, 1)) } else { h }));
        }
        prev = l;
        l = link_next(w, l);
    }
    Ok(None)
}

pub fn clear(t: Value) {
    let g = lock(t);
    let b = g.buckets();
    let w = is_weak(t);
    for i in 0..len_of(b) {
        set_bucket(w, b, i, NIL);
    }
    g.set_count(0);
}

/// Every handle, in bucket order (fresh pairs for a weak table).
pub fn handles(t: Value) -> Vec<Value> {
    let g = lock(t);
    let b = g.buckets();
    let w = is_weak(t);
    let mut out = Vec::with_capacity(g.count());
    for i in 0..len_of(b) {
        let mut l = get(b, i);
        while l != NIL {
            out.push(if w { cons(get(l, 0), get(l, 1)) } else { get(l, 0) });
            l = link_next(w, l);
        }
    }
    out
}

pub fn is_weak_table(t: Value) -> bool {
    is_table(t) && is_weak(t)
}

/// Change the table's equality (Guile tables have none of their own: the
/// accessor family decides). Rehashes existing entries.
pub fn set_kind(t: Value, k: Kind) {
    let g = lock(t);
    let f = flags(t) & !KIND_MASK;
    set(t, 2, Value::fix(f | k as i64));
    g.rehash(len_of(g.buckets()));
}

/// Adjust the entry count (`hashx-*` links handles itself).
/// For `hashx-*`: the count changes by `d`; the size the table should
/// have now, if not its own (the caller rehashes with its procedure).
pub fn add_count(t: Value, d: i64) -> Option<usize> {
    let g = lock(t);
    g.set_count((g.count() as i64 + d) as usize);
    g.wanted_size()
}

/// A bucket vector the caller filled, of a size from `add_count`.
pub fn set_buckets(t: Value, b: Value) {
    lock(t).set_buckets(b);
}

/// The bucket vector (for `hashx-*`, which hash with user procedures).
pub fn buckets(t: Value) -> Value {
    get(t, BUCKETS)
}
