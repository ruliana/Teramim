//! Object model. Kernel: value tagging, the object header, the type
//! descriptor table, and the layouts of the core types. This is the only
//! module that knows core layouts; everything else uses the accessors here.
//!
//! Every heap object but a pair is a header word followed by `len`
//! payload words (a pair is its two payload words, and its pointer tag
//! says it is a pair: `value.rs`):
//!
//! ```text
//!   word 0   header: bits 0-15 type id, 16-23 flags, 32-63 payload words
//!   word 1.. payload
//! ```
//!
//! The size of every object is `8 * (1 + len)` bytes, so the GC never asks
//! a type for its size. Payload words that hold `Value`s are described by
//! the type's `Scan` entry.

pub mod fluids;
pub mod hashtab;
pub mod utf8;
pub mod weak;
pub mod value;

pub use fluids::*;
pub use value::*;

use crate::heap;
use rustc_hash::FxHashMap as HashMap;
use std::cell::Cell;
use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, Ordering::Relaxed, Ordering::Release, Ordering::SeqCst};
use std::sync::{Mutex, OnceLock};

// ---------------------------------------------------------------- header

pub const TYPE_MASK: u64 = 0xffff;
/// Object is a literal: mutation raises an error (R6, item 5).
pub const F_RO: u64 = 1 << 16;
/// Applicable struct: calling it calls payload field 1 (Guile semantics).
pub const F_APPLICABLE: u64 = 1 << 17;
/// A GOOPS generic's dispatcher (a struct, `runtime::goops`): calling it
/// calls the method cached for the classes of the arguments.
pub const F_DISPATCH: u64 = 1 << 26;
/// Deeply immutable: this object and everything reachable from it never
/// changes (docs/architecture.md, 10.4). Reserved; set from M3.2 (G1).
#[allow(dead_code)]
pub const F_DEEP: u64 = 1 << 19;
/// Bits 20-23 are reserved for the collector (spare: pin bits are in a
/// side table, since pairs have no header). New flags go in bits 24-31.
#[allow(dead_code)]
pub const F_GC_RESERVED: u64 = 0xf << 20;

/// Types whose objects are deeply immutable by construction (10.4, G1):
/// numbers, symbols and keywords.
const DEEP_TYPES: u64 =
    1 << T_FLONUM | 1 << T_SYMBOL | 1 << T_KEYWORD | 1 << T_BIGNUM | 1 << T_FRACTION | 1 << T_COMPLEX;

#[inline(always)]
pub fn make_header(ty: u16, flags: u64, len: u32) -> u64 {
    let deep = if (ty as u64) < 64 && DEEP_TYPES >> ty & 1 != 0 { F_DEEP } else { 0 };
    ty as u64 | flags | deep | ((len as u64) << 32)
}

/// `eq?` (G1): one word compare. Objects never move, so one object has one
/// address.
#[inline(always)]
pub fn eq(a: Value, b: Value) -> bool {
    a == b
}

/// G1: `v` is an immediate or a deeply immutable object.
#[inline(always)]
pub fn is_deep(v: Value) -> bool {
    !v.is_heap() || header(v) & F_DEEP != 0
}

/// Whether storing `x` into a closure under construction keeps it deep: an
/// immediate or a deep object that is not a closure with free variables (a
/// captured closure may still be under construction in the same group, so
/// it is conservatively not deep).
#[inline(always)]
pub fn capture_keeps_deep(x: Value) -> bool {
    if !x.is_heap() {
        return true;
    }
    let h = header(x);
    h & F_DEEP != 0 && (h as u16 != T_CLOSURE || h >> 32 == 1)
}

/// Initialize free variable `i` of a closure under construction (the
/// `FreeSet` instruction): clears the closure's deep bit unless `x` keeps
/// it deep.
#[inline(always)]
pub fn closure_init_free(c: Value, i: usize, x: Value) {
    if !capture_keeps_deep(x) {
        unsafe { (*(ptr(c) as *const AtomicU64)).fetch_and(!F_DEEP, Relaxed) };
    }
    set(c, 1 + i, x);
}

/// The header word of an object that has one (not a pair).
#[inline(always)]
pub fn ptr(v: Value) -> *mut u64 {
    debug_assert!(v.is_heap() && !v.is_pair());
    v.0 as *mut u64
}

/// Address of payload word 0: after the header, or the car of a pair
/// (the pair tag 3 becomes -8 + 8 = 0 here, branch-free).
#[inline(always)]
pub fn payload(v: Value) -> *mut u64 {
    debug_assert!(v.is_heap());
    ((v.0 & !7) + 8 - ((v.0 & 2) << 2)) as *mut u64
}

/// What a pair's header would be: it has none.
pub const PAIR_HEADER: u64 = T_PAIR as u64 | 2 << 32;

#[inline(always)]
pub fn header(v: Value) -> u64 {
    if v.is_pair() {
        return PAIR_HEADER;
    }
    unsafe { (*(ptr(v) as *const AtomicU64)).load(Relaxed) }
}

#[inline(always)]
pub fn type_of(v: Value) -> u16 {
    header(v) as u16
}

#[inline(always)]
pub fn len_of(v: Value) -> usize {
    (header(v) >> 32) as usize
}

/// Is `v` a heap object of type `t`?
#[inline(always)]
pub fn is(v: Value, t: u16) -> bool {
    v.is_heap() && type_of(v) == t
}

/// Is `v` a mutable heap object of type `t`?
#[inline(always)]
pub fn is_mut(v: Value, t: u16) -> bool {
    v.is_heap() && header(v) & (TYPE_MASK | F_RO) == t as u64
}

/// Payload word `i` as an atomic: the one accessor for value slots of
/// heap objects (G3). `get`, `set` and the atomic-box primitives go through
/// it; the JIT's equivalent is `codegen::load_field`.
#[inline(always)]
fn slot(v: Value, i: usize) -> &'static AtomicU64 {
    unsafe { &*(payload(v).add(i) as *const AtomicU64) }
}

/// Where payload word `i` is (for the trace).
pub fn address_of(v: Value, i: usize) -> usize {
    slot(v, i) as *const _ as usize
}

/// Payload word `i` as a value. Relaxed atomic load: same instruction as a
/// plain load, and a race cannot tear it (R6, item 2).
#[inline(always)]
pub fn get(v: Value, i: usize) -> Value {
    Value(slot(v, i).load(READ))
}

/// The order of a load that can find another thread's object (see `set`).
/// ThreadSanitizer does not know that what is read through a pointer comes
/// after the pointer: its build says so. A store without release order
/// stays a report.
const READ: std::sync::atomic::Ordering = if cfg!(feature = "tsan") { std::sync::atomic::Ordering::Acquire } else { Relaxed };

/// Store a value into payload word `i`, through the write barrier.
/// Release order: a thread that reads `x` from here sees what `x` was
/// filled with. (AArch64 may show it the pointer first; on x86-64 this is
/// a plain store. The reader needs no more than the load: what it reads
/// through a pointer comes after the pointer on both.)
#[inline(always)]
pub fn set(v: Value, i: usize, x: Value) {
    // The collector does not look into literals: what is stored there is lost.
    debug_assert!(!heap::is_immortal(v) || header(v) & F_RO == 0, "store into a literal");
    heap::store(v, x, || heap::share::write(slot(v, i), x.0));
}

/// Store `x`, which nobody reads before `v` and `x` are in one heap (the
/// result of a fork).
pub fn set_result(v: Value, i: usize, x: Value) {
    heap::store_result(v, x, || heap::share::write(slot(v, i), x.0));
}

/// Store `x` and return what was there, in one step.
pub fn swap(v: Value, i: usize, x: Value) -> Value {
    Value(heap::store(v, x, || slot(v, i).swap(x.0, SeqCst)))
}

/// Store `x` if `old` is there, in one step; what was there.
pub fn compare_and_swap(v: Value, i: usize, old: Value, x: Value) -> Result<Value, Value> {
    heap::store(v, x, || slot(v, i).compare_exchange(old.0, x.0, SeqCst, SeqCst)).map(Value).map_err(Value)
}

/// Word `.1` of an object: the head of a chain that threads share.
pub struct Chain(pub Value, pub usize);
impl heap::share::Head for Chain {
    fn first(&self) -> u64 {
        get(self.0, self.1).0
    }
    fn swap(&self, from: u64, to: u64) -> bool {
        compare_and_swap(self.0, self.1, Value(from), Value(to)).is_ok()
    }
}

/// Payload word `i`, in the one order of all SeqCst operations.
pub fn get_in_order(v: Value, i: usize) -> Value {
    Value(slot(v, i).load(SeqCst))
}

/// Initializing store into a just-allocated object (no barrier needed).
#[inline(always)]
pub fn init(v: Value, i: usize, x: Value) {
    slot(v, i).store(x.0, Relaxed);
}

#[inline(always)]
pub fn get_raw(v: Value, i: usize) -> u64 {
    slot(v, i).load(Relaxed)
}

/// A word that is no reference: a number, an address. References have
/// `set`, or `init` in a new object. (`u64` is not taken as one, for a
/// `Value` is a `u64` inside: say `Word::bits`.)
#[derive(Clone, Copy)]
pub struct Word(u64);

impl Word {
    pub fn bits(x: u64) -> Word {
        Word(x)
    }
}
impl From<usize> for Word {
    fn from(x: usize) -> Word {
        Word(x as u64)
    }
}
impl From<f64> for Word {
    fn from(x: f64) -> Word {
        Word(x.to_bits())
    }
}

#[inline(always)]
pub fn set_raw(v: Value, i: usize, x: impl Into<Word>) {
    slot(v, i).store(x.into().0, Relaxed);
}

/// Store a value that is no heap object, which needs no barrier.
#[inline(always)]
pub fn set_now(v: Value, i: usize, x: Value) {
    assert!(!x.is_heap(), "a reference stored without its barrier");
    slot(v, i).store(x.0, Relaxed);
}

// ---------------------------------------------------------------- types

/// Kernel type ids. Plugin types get ids from `register_type`.
pub const T_PAIR: u16 = 1;
pub const T_FLONUM: u16 = 2;
pub const T_SYMBOL: u16 = 3;
pub const T_KEYWORD: u16 = 4;
pub const T_VECTOR: u16 = 5;
pub const T_VARIABLE: u16 = 6;
pub const T_CLOSURE: u16 = 7;
pub const T_PRIM: u16 = 8;
pub const T_STRUCT: u16 = 9;
pub const T_CONT: u16 = 10;
pub const T_FLUID: u16 = 11;
pub const T_STRING: u16 = 12;
pub const T_BIGNUM: u16 = 13;
pub const T_FRACTION: u16 = 14;
pub const T_COMPLEX: u16 = 15;
const FIRST_PLUGIN_TYPE: u16 = 32;
const MAX_TYPES: usize = 256;

pub type PrintFn = fn(Value, bool, &mut String);
/// Whether two objects of the type are `equal?`; the last argument compares
/// what they contain (`equal_with`).
pub type EqualFn = fn(Value, Value, &mut dyn FnMut(Value, Value) -> Eq) -> Eq;
pub type ScanFn = fn(Value, &mut dyn FnMut(*mut u64));

/// Which payload words hold values.
#[derive(Clone, Copy)]
pub enum Scan {
    /// No values (flonum box, symbol, string, primitive).
    None,
    /// Payload words `from..len` are values.
    From(usize),
    /// The type walks its own fields (continuations).
    Custom(ScanFn),
}

pub struct TypeDesc {
    pub name: &'static str,
    pub scan: Scan,
    pub print: Option<PrintFn>,
    pub equal: Option<EqualFn>,
}

static TYPES: [OnceLock<TypeDesc>; MAX_TYPES] = [const { OnceLock::new() }; MAX_TYPES];
static NEXT_TYPE: AtomicU16 = AtomicU16::new(FIRST_PLUGIN_TYPE);

/// Register a kernel type at a fixed id.
pub fn register_kernel_type(id: u16, d: TypeDesc) {
    let _ = TYPES[id as usize].set(d);
}

/// Register a plugin type; returns its id. Called before the first thread
/// starts; the table is read-only afterwards.
pub fn register_type(d: TypeDesc) -> u16 {
    let id = NEXT_TYPE.fetch_add(1, Relaxed);
    assert!((id as usize) < MAX_TYPES, "too many types");
    let _ = TYPES[id as usize].set(d);
    id
}

#[inline(always)]
pub fn desc(id: u16) -> Option<&'static TypeDesc> {
    TYPES.get(id as usize).and_then(|t| t.get())
}

/// Visit the address of every payload word of `v` that holds a value.
#[inline]
pub fn scan_object(v: Value, f: &mut dyn FnMut(*mut u64)) {
    let h = header(v);
    let len = (h >> 32) as usize;
    match desc(h as u16).map(|d| d.scan) {
        Some(Scan::From(from)) => {
            for i in from..len {
                f(unsafe { payload(v).add(i) });
            }
        }
        Some(Scan::Custom(scan)) => scan(v, f),
        Some(Scan::None) => {}
        None => panic!("scan of object with unknown type {}", h as u16),
    }
}

pub fn register_kernel_types() {
    let k = |name, scan| TypeDesc {
        name,
        scan,
        print: None,
        equal: None,
    };
    register_kernel_type(T_PAIR, k("pair", Scan::From(0)));
    register_kernel_type(T_FLONUM, k("flonum", Scan::None));
    register_kernel_type(T_SYMBOL, k("symbol", Scan::None));
    register_kernel_type(T_KEYWORD, k("keyword", Scan::From(0)));
    register_kernel_type(T_VECTOR, k("vector", Scan::From(0)));
    register_kernel_type(T_VARIABLE, k("variable", Scan::From(0)));
    register_kernel_type(T_CLOSURE, k("closure", Scan::From(1)));
    register_kernel_type(T_PRIM, k("primitive", Scan::None));
    register_kernel_type(T_STRUCT, k("struct", Scan::From(0)));
    register_kernel_type(T_FLUID, k("fluid", Scan::From(0)));
    register_kernel_type(T_STRING, k("string", Scan::Custom(scan_string)));
    register_kernel_type(T_STRBUF, k("string-buffer", Scan::None));
    // T_CONT is registered by `interp`, which owns the stack layout.
}

// ---------------------------------------------------------------- allocation

#[inline(always)]
pub fn new_obj(ty: u16, flags: u64, len: usize) -> Value {
    let p = heap::alloc_words(1 + len);
    unsafe { *p = make_header(ty, flags, len as u32) };
    Value(p as u64)
}

/// Allocate an object that never moves and is never freed (literals,
/// symbols, top-level variables, code constants).
fn new_immortal(ty: u16, flags: u64, len: usize) -> Value {
    let p = heap::alloc_immortal_words(1 + len);
    unsafe { *p = make_header(ty, flags, len as u32) };
    Value(p as u64)
}

/// An immortal plugin object (a code literal), payload set to `fill`.
pub fn alloc_immortal_object(ty: u16, len: usize, fill: Value) -> Value {
    let v = new_immortal(ty, F_RO, len);
    for i in 0..len {
        init(v, i, fill);
    }
    v
}

/// Constructors for literals the exporter encodes as `(%%rvm:NAME%% args...)`
/// (objects `write` cannot print readably). Plugins register them.
pub type LiteralCtor = fn(&[Value]) -> Value;
static LITERAL_CTORS: Mutex<Vec<(&'static str, LiteralCtor)>> = Mutex::new(Vec::new());

pub fn register_literal_ctor(name: &'static str, f: LiteralCtor) {
    LITERAL_CTORS.lock().unwrap().push((name, f));
}

pub fn literal_ctor(name: &str) -> Option<LiteralCtor> {
    LITERAL_CTORS.lock().unwrap().iter().find(|(n, _)| *n == name).map(|(_, f)| *f)
}

/// Allocate a plugin object with `len` payload words, all set to `fill`.
pub fn alloc_object(ty: u16, len: usize, fill: Value) -> Value {
    let v = new_obj(ty, 0, len);
    for i in 0..len {
        init(v, i, fill);
    }
    v
}

// ---------------------------------------------------------------- pairs

#[inline(always)]
pub fn cons(a: Value, b: Value) -> Value {
    let p = heap::alloc_words(2);
    unsafe {
        *p = a.0;
        *p.add(1) = b.0;
    }
    Value(p as u64 | PAIR_TAG)
}
#[inline(always)]
pub fn is_pair(v: Value) -> bool {
    v.is_pair()
}
pub fn car(v: Value) -> Option<Value> {
    if is_pair(v) { Some(get(v, 0)) } else { None }
}
pub fn cdr(v: Value) -> Option<Value> {
    if is_pair(v) { Some(get(v, 1)) } else { None }
}
pub fn list(items: &[Value]) -> Value {
    list_with_tail(items, NIL)
}
pub fn list_with_tail(items: &[Value], tail: Value) -> Value {
    items.iter().rev().fold(tail, |acc, &x| cons(x, acc))
}
/// Call `f` with each element of a list; None if it is improper or cyclic,
/// which shows only once `f` has seen all of it (a circle: some turns).
#[inline(always)]
fn each(mut v: Value, mut f: impl FnMut(Value)) -> Option<()> {
    let mut slow = v;
    let mut odd = false;
    // #nil ends a list too, as in Guile (Elisp lists).
    while is_pair(v) {
        f(get(v, 0));
        v = get(v, 1);
        if odd {
            slow = get(slow, 1);
            if slow == v {
                return None;
            }
        }
        odd = !odd;
    }
    (v == NIL || v == ELISP_NIL).then_some(())
}
/// Length of a proper list; None if improper or cyclic.
pub fn list_len(v: Value) -> Option<usize> {
    let mut n = 0;
    each(v, |_| n += 1)?;
    Some(n)
}
/// A copy of the proper list `v` that ends in `tail`; None if `v` is
/// improper or cyclic.
pub fn copy_onto(v: Value, tail: Value) -> Option<Value> {
    let mut copy = tail;
    let mut last = None;
    each(v, |x| {
        let p = cons(x, tail);
        match last.replace(p) {
            Some(l) => init(l, 1, p),
            None => copy = p,
        }
    })?;
    Some(copy)
}
/// Proper list to Vec; None if improper or cyclic.
pub fn list_to_vec(v: Value) -> Option<Vec<Value>> {
    let mut out = Vec::with_capacity(list_len(v)?);
    each(v, |x| out.push(x))?;
    Some(out)
}

// ---------------------------------------------------------------- numbers

#[inline(always)]
pub fn flonum(f: f64) -> Value {
    match Value::imm_flonum(f) {
        Some(v) => v,
        None => box_flonum(f),
    }
}
#[inline(never)]
pub fn box_flonum(f: f64) -> Value {
    let v = new_obj(T_FLONUM, 0, 1);
    set_raw(v, 0, f);
    v
}
pub fn immortal_flonum(f: f64) -> Value {
    match Value::imm_flonum(f) {
        Some(v) => v,
        None => {
            let v = new_immortal(T_FLONUM, F_RO, 1);
            set_raw(v, 0, f);
            v
        }
    }
}
#[inline(always)]
pub fn is_flonum(v: Value) -> bool {
    v.is_imm_flonum() || is(v, T_FLONUM)
}
#[inline(always)]
pub fn flonum_val(v: Value) -> f64 {
    if v.is_imm_flonum() {
        v.imm_flonum_val()
    } else {
        f64::from_bits(get_raw(v, 0))
    }
}
pub fn is_number(v: Value) -> bool {
    v.is_fix() || is_flonum(v) || is_heap_number(v)
}

/// A bignum, fraction or complex number (not a flonum).
pub fn is_heap_number(v: Value) -> bool {
    v.is_heap() && matches!(type_of(v), T_BIGNUM | T_FRACTION | T_COMPLEX)
}

// ---------------------------------------------------------------- symbols

/// The symbol table (spec/Intern.tla): open addressing over atomic slots
/// holding symbols. A running program probes without a lock; inserts and
/// growth run under `SYMBOLS`, re-probe, and publish a fully built symbol
/// with a release store. A grown table is published last; old tables are
/// kept (leaked), so a reader holding one still sees every symbol it had.
///
/// A symbol the program makes (`symbol`) is an ordinary heap object, and
/// the table does not keep it: a global collection takes the unreached
/// ones out (`sweep_symbols`). One that Rust or code names (`intern`) is
/// kept for good: those places are no roots. Symbols never move, so the
/// address of a live one is its identity.
struct SymTable {
    mask: usize,
    slots: Box<[AtomicU64]>,
}
static SYMTAB: std::sync::atomic::AtomicPtr<SymTable> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

/// A symbol that is never freed (`keep_symbol`).
const F_KEPT: u64 = 1 << 27;

struct Symbols {
    /// How many the table holds.
    count: usize,
    /// The interned ones in the collected heap.
    collected: Vec<u64>,
    /// Heap symbols that something kept (`keep_symbol`).
    kept: Vec<u64>,
}
static SYMBOLS: Mutex<Symbols> = Mutex::new(Symbols { count: 0, collected: Vec::new(), kept: Vec::new() });

/// Guile's string hash (libguile/hash.c: Jenkins lookup3 `hashword2`
/// over the code points). Symbols store it: compiled `case` dispatch reads
/// it (`word-ref/immediate (symbol . 2)`) and switches on its top bits, so
/// it must equal Guile's value bit for bit.
pub fn guile_string_hash(s: &str) -> u64 {
    if s.is_ascii() {
        return hash_ascii(s.as_bytes());
    }
    let cs: Vec<u32> = s.chars().map(|c| c as u32).collect();
    hashword2(cs.len(), |i| cs[i])
}

fn hash_ascii(b: &[u8]) -> u64 {
    hashword2(b.len(), |i| b[i] as u32)
}

/// `guile_string_hash` of a Scheme string, without copying it to a Rust
/// string first.
pub fn guile_string_value_hash(v: Value) -> u64 {
    let w = view(v);
    if !w.wide && w.blen == w.clen {
        return hash_ascii(&w.bytes()[w.base..w.base + w.len]);
    }
    if let Some(s) = w.utf8().and_then(|b| std::str::from_utf8(b).ok()) {
        return guile_string_hash(s);
    }
    let mut k = Vec::with_capacity(string_len(v));
    string_for_each(v, |c| k.push(c as u32));
    hashword2(k.len(), |i| k[i])
}

/// libguile's hash of `len` code points.
#[inline(always)]
fn hashword2(len: usize, k: impl Fn(usize) -> u32) -> u64 {
    let mut length = len;
    let init = 0xdeadbeefu32.wrapping_add((length as u32) << 2).wrapping_add(47);
    let (mut a, mut b, mut c) = (init, init, init);
    let rot = |x: u32, n: u32| x.rotate_left(n);
    let mut i = 0;
    while length > 3 {
        a = a.wrapping_add(k(i));
        b = b.wrapping_add(k(i + 1));
        c = c.wrapping_add(k(i + 2));
        // mix
        a = a.wrapping_sub(c); a ^= rot(c, 4); c = c.wrapping_add(b);
        b = b.wrapping_sub(a); b ^= rot(a, 6); a = a.wrapping_add(c);
        c = c.wrapping_sub(b); c ^= rot(b, 8); b = b.wrapping_add(a);
        a = a.wrapping_sub(c); a ^= rot(c, 16); c = c.wrapping_add(b);
        b = b.wrapping_sub(a); b ^= rot(a, 19); a = a.wrapping_add(c);
        c = c.wrapping_sub(b); c ^= rot(b, 4); b = b.wrapping_add(a);
        length -= 3;
        i += 3;
    }
    if length > 0 {
        if length == 3 {
            c = c.wrapping_add(k(i + 2));
        }
        if length >= 2 {
            b = b.wrapping_add(k(i + 1));
        }
        a = a.wrapping_add(k(i));
        // final
        c ^= b; c = c.wrapping_sub(rot(b, 14));
        a ^= c; a = a.wrapping_sub(rot(c, 11));
        b ^= a; b = b.wrapping_sub(rot(a, 25));
        c ^= b; c = c.wrapping_sub(rot(b, 16));
        a ^= c; a = a.wrapping_sub(rot(c, 4));
        b ^= a; b = b.wrapping_sub(rot(a, 14));
        c ^= b; c = c.wrapping_sub(rot(b, 24));
    }
    let _ = a;
    (((c as u64) << 32) | b as u64) >> 2
}

fn hash_str(s: &str) -> u64 {
    guile_string_hash(s)
}

/// The symbol `name`, kept for good: for names in Rust and in code.
pub fn intern(name: &str) -> Value {
    let h = hash_str(name);
    match find_symbol(name, h) {
        Some(v) if header(v) & F_KEPT != 0 => v,
        Some(v) => keep_symbol(v),
        None => keep_symbol(add_symbol(name, h, || build_symbol(new_immortal(T_SYMBOL, F_RO | F_KEPT, symbol_words(name)), name, h))),
    }
}

/// The symbol `name` for a running program: freed when nothing holds it.
pub fn symbol(name: &str) -> Value {
    let h = hash_str(name);
    find_symbol(name, h).unwrap_or_else(|| {
        // Before the lock: an allocation may collect, which takes it.
        let v = make_uninterned_symbol(name);
        // Every task finds it in the table.
        heap::publish(v);
        add_symbol(name, h, || v)
    })
}

/// The symbol `name`, if there is one.
pub fn interned(name: &str) -> Option<Value> {
    find_symbol(name, hash_str(name))
}

/// A fresh symbol that is not in the table.
pub fn make_uninterned_symbol(name: &str) -> Value {
    build_symbol(new_obj(T_SYMBOL, F_RO, symbol_words(name)), name, hash_str(name))
}

/// Keep `v` for good: something that is no root (a keyword, a top-level
/// variable, code) names it.
pub fn keep_symbol(v: Value) -> Value {
    if header(v) & F_KEPT == 0 {
        let mut s = SYMBOLS.lock().unwrap();
        if header(v) & F_KEPT == 0 {
            unsafe { *ptr(v) |= F_KEPT };
            s.kept.push(v.0);
        }
    }
    v
}

/// Payload: hash, address and length of the name, then its bytes.
fn symbol_words(name: &str) -> usize {
    3 + name.len().div_ceil(8)
}
fn build_symbol(v: Value, name: &str, h: u64) -> Value {
    let bytes = unsafe { ptr(v).add(4) } as *mut u8;
    unsafe { std::ptr::copy_nonoverlapping(name.as_ptr(), bytes, name.len()) };
    set_raw(v, 0, Word::bits(h));
    set_raw(v, 1, bytes as usize);
    set_raw(v, 2, name.len() as usize);
    v
}

fn find_symbol(name: &str, h: u64) -> Option<Value> {
    // A collection does not stop a thread without a heap (a helper that
    // decodes cached code): the lock keeps it out of the table meanwhile.
    let _lock = heap::current().is_null().then(|| SYMBOLS.lock().unwrap());
    let t = SYMTAB.load(std::sync::atomic::Ordering::Acquire);
    if t.is_null() { None } else { probe(unsafe { &*t }, name, h) }
}

/// Spec action ReadProbe: acquire loads until the name or an empty slot.
#[inline]
fn probe(t: &SymTable, name: &str, h: u64) -> Option<Value> {
    let mut i = h as usize & t.mask;
    loop {
        let v = t.slots[i].load(std::sync::atomic::Ordering::Acquire);
        if v == 0 {
            return None;
        }
        let sv = Value(v);
        if get_raw(sv, 0) == h && symbol_name(sv) == Some(name) {
            return Some(sv);
        }
        i = (i + 1) & t.mask;
    }
}

fn new_symtab(cap: usize) -> *mut SymTable {
    Box::into_raw(Box::new(SymTable {
        mask: cap - 1,
        slots: (0..cap).map(|_| AtomicU64::new(0)).collect(),
    }))
}

/// Store `v` in the first empty slot from its hash on.
fn publish_symbol(t: &SymTable, v: Value) {
    let mut i = get_raw(v, 0) as usize & t.mask;
    while t.slots[i].load(Relaxed) != 0 {
        i = (i + 1) & t.mask;
    }
    t.slots[i].store(v.0, std::sync::atomic::Ordering::Release);
}

/// Spec actions Lock, LockedProbe, Alloc and Publish.
#[cold]
fn add_symbol(name: &str, h: u64, make: impl FnOnce() -> Value) -> Value {
    use std::sync::atomic::Ordering::{Acquire, Release};
    let mut s = SYMBOLS.lock().unwrap();
    let mut t = SYMTAB.load(Acquire);
    if t.is_null() {
        t = new_symtab(1 << 12);
        SYMTAB.store(t, Release);
    }
    if let Some(v) = probe(unsafe { &*t }, name, h) {
        return v;
    }
    // Grow at half full: copy into a new table, then publish it.
    let tab = unsafe { &*t };
    if (s.count + 1) * 2 > tab.slots.len() {
        t = new_symtab(tab.slots.len() * 2);
        for v in tab.slots.iter().map(|x| x.load(Relaxed)).filter(|&v| v != 0) {
            publish_symbol(unsafe { &*t }, Value(v));
        }
        SYMTAB.store(t, Release);
    }
    let v = make();
    publish_symbol(unsafe { &*t }, v);
    s.count += 1;
    if !heap::is_immortal(v) {
        s.collected.push(v.0);
    }
    v
}

/// Weak processing: reach the symbols that were kept.
pub fn mark_symbols(tr: &mut dyn heap::WeakTracer) {
    for &v in &SYMBOLS.lock().unwrap().kept {
        tr.trace(Value(v));
    }
}

/// The end of a global collection: the unreached symbols leave the table
/// (spec action Collect). Only threads that take the lock run meanwhile.
pub fn sweep_symbols(tr: &mut dyn heap::WeakTracer) {
    let mut s = SYMBOLS.lock().unwrap();
    // (A helper thread may have kept one since `mark_symbols`.)
    s.kept.iter().for_each(|&v| drop(tr.trace(Value(v))));
    let before = s.collected.len();
    s.collected.retain(|&v| {
        let live = tr.is_live(Value(v));
        if !live {
            remove_symbol(unsafe { &*SYMTAB.load(Relaxed) }, v);
        }
        live
    });
    s.count -= before - s.collected.len();
}

/// Empty the slot of `v`; later symbols of its run that a probe would no
/// longer reach move into the gap.
fn remove_symbol(t: &SymTable, v: u64) {
    let home = |v: u64| get_raw(Value(v), 0) as usize & t.mask;
    let mut gap = home(v);
    while t.slots[gap].load(Relaxed) != v {
        gap = (gap + 1) & t.mask;
    }
    let mut i = gap;
    loop {
        i = (i + 1) & t.mask;
        let w = t.slots[i].load(Relaxed);
        if w == 0 {
            break;
        }
        if i.wrapping_sub(home(w)) & t.mask >= i.wrapping_sub(gap) & t.mask {
            t.slots[gap].store(w, Relaxed);
            gap = i;
        }
    }
    t.slots[gap].store(0, Relaxed);
}

#[inline(always)]
pub fn is_symbol(v: Value) -> bool {
    is(v, T_SYMBOL)
}
/// (`'static` as long as the program holds `v`.)
pub fn symbol_name(v: Value) -> Option<&'static str> {
    if !is_symbol(v) {
        return None;
    }
    unsafe {
        let p = get_raw(v, 1) as *const u8;
        let n = get_raw(v, 2) as usize;
        Some(std::str::from_utf8_unchecked(std::slice::from_raw_parts(p, n)))
    }
}
pub fn symbol_hash(v: Value) -> u64 {
    get_raw(v, 0)
}

static KEYWORDS: OnceLock<Mutex<HashMap<u64, Value>>> = OnceLock::new();

pub fn keyword(sym: Value) -> Value {
    keep_symbol(sym);
    let mut t = KEYWORDS.get_or_init(Default::default).lock().unwrap();
    *t.entry(sym.0).or_insert_with(|| {
        let v = new_immortal(T_KEYWORD, F_RO, 1);
        init(v, 0, sym);
        v
    })
}
pub fn is_keyword(v: Value) -> bool {
    is(v, T_KEYWORD)
}

// ---------------------------------------------------------------- vectors

pub fn vector(items: &[Value]) -> Value {
    let v = new_obj(T_VECTOR, 0, items.len());
    for (i, &x) in items.iter().enumerate() {
        init(v, i, x);
    }
    v
}
pub fn make_vector(n: usize, fill: Value) -> Value {
    let v = new_obj(T_VECTOR, 0, n);
    // Fresh and unpublished: a plain (vectorizable) fill.
    unsafe { std::slice::from_raw_parts_mut((v.0 as *mut u64).add(1), n).fill(fill.0) };
    v
}
#[inline(always)]
pub fn is_vector(v: Value) -> bool {
    is(v, T_VECTOR)
}
pub fn vector_items(v: Value) -> Vec<Value> {
    (0..len_of(v)).map(|i| get(v, i)).collect()
}

// ---------------------------------------------------------------- strings

/// Strings: one payload word, the buffer that holds the characters.
///
/// A buffer (`T_STRBUF`) is word 0 = byte length (low half) and
/// character count (high half), then the characters. The lengths live
/// in the buffer so that a reader who loads the buffer once sees
/// lengths that match the characters.
///
/// A buffer is UTF-8 unless it is wide (`F_WIDE`: UTF-32 code points).
/// A UTF-8 buffer whose two lengths are equal is ASCII: index = offset.
/// A UTF-8 buffer that is not ASCII ends with its index table (`utf8`):
/// one 20-byte entry per 64 characters, built with the buffer and never
/// changed, because a write in place keeps every character's width. A
/// write that would change a width makes the string wide (`widen`), as
/// Guile widens a narrow string. Compiled code reads all three kinds
/// (`Gen::locate` in jit/loops).
pub const T_STRBUF: u16 = 16;
pub const F_WIDE: u64 = 1 << 25;

#[inline(always)]
fn buf_lens(buf: Value) -> (usize, usize) {
    let w = get_raw(buf, 0);
    ((w & 0xffff_ffff) as usize, (w >> 32) as usize)
}
#[inline(always)]
fn buf_data(buf: Value) -> *mut u8 {
    unsafe { ptr(buf).add(2) as *mut u8 }
}
#[inline(always)]
fn buf_table(buf: Value, blen: usize) -> *mut utf8::Entry {
    unsafe { buf_data(buf).add(blen.div_ceil(8) * 8) as *mut utf8::Entry }
}
fn table_words(blen: usize, clen: usize) -> usize {
    if blen == clen { 0 } else { (utf8::entries(clen) * size_of::<utf8::Entry>()).div_ceil(8) }
}
/// A string holds fewer bytes of text than this.
pub const MAX_TEXT: usize = u32::MAX as usize;

fn check_len(n: usize) {
    assert!(n < MAX_TEXT, "string too long");
}

/// A string over a new UTF-8 buffer of `blen` bytes and `clen`
/// characters; `fill` writes the bytes.
fn new_utf8(flags: u64, immortal: bool, blen: usize, clen: usize, fill: impl FnOnce(&mut [u8])) -> Value {
    check_len(blen);
    let dw = blen.div_ceil(8);
    let words = 1 + dw + table_words(blen, clen);
    let buf = if immortal { new_immortal(T_STRBUF, flags, words) } else { new_obj(T_STRBUF, flags, words) };
    set_raw(buf, 0, (clen as usize) << 32 | blen as usize);
    let bytes = unsafe {
        if dw > 0 {
            (ptr(buf).add(1 + dw) as *mut u64).write(0);
        }
        std::slice::from_raw_parts_mut(buf_data(buf), blen)
    };
    fill(bytes);
    if words > 1 + dw {
        let t = unsafe { std::slice::from_raw_parts_mut(buf_table(buf, blen), utf8::entries(clen)) };
        utf8::build(bytes, t);
    }
    wrap(buf, flags, immortal)
}
fn new_wide(flags: u64, clen: usize) -> Value {
    check_len(4 * clen);
    let buf = new_obj(T_STRBUF, F_WIDE | flags, 1 + clen.div_ceil(2));
    set_raw(buf, 0, (clen as usize) << 32 | 4 * clen as usize);
    buf
}
fn wrap(buf: Value, flags: u64, immortal: bool) -> Value {
    let v = if immortal { new_immortal(T_STRING, flags, 1) } else { new_obj(T_STRING, flags, 1) };
    init(v, 0, buf);
    v
}
fn utf8_of(flags: u64, immortal: bool, s: &str) -> Value {
    new_utf8(flags, immortal, s.len(), s.chars().count(), |b| b.copy_from_slice(s.as_bytes()))
}
fn utf8_of_chars(flags: u64, cs: &[char]) -> Value {
    let blen = cs.iter().map(|c| c.len_utf8()).sum();
    new_utf8(flags, false, blen, cs.len(), |b| {
        let mut at = 0;
        for c in cs {
            at += c.encode_utf8(&mut b[at..]).len();
        }
    })
}

pub fn make_string(n: usize, fill: char) -> Value {
    let w = fill.len_utf8();
    let mut e = [0u8; 4];
    fill.encode_utf8(&mut e);
    new_utf8(0, false, n * w, n, |b| {
        if w == 1 {
            b.fill(e[0]);
        } else {
            for ch in b.chunks_exact_mut(w) {
                ch.copy_from_slice(&e[..w]);
            }
        }
    })
}
pub fn string(s: &str) -> Value {
    utf8_of(0, false, s)
}
/// A new string made of the pieces `(string, start, end)` that `each`
/// passes to its argument (string-append, string-join). `each` runs
/// twice, to size the string and to fill it, so no list of the pieces
/// is built (200,000 pieces took 42 MB). Indices are trusted. None when
/// the text is too long for a string or for the memory.
///
/// Another thread may give a piece other characters between the two runs.
/// Then the pieces are copied to a text first, which has one size.
pub fn string_concat_by(each: impl Fn(&mut dyn FnMut(Value, usize, usize))) -> Option<Value> {
    let (mut clen, mut blen) = (0, 0);
    each(&mut |s, a, b| {
        let v = view(s);
        clen += b - a;
        // A wide piece is encoded: its byte count is found first.
        blen += if v.wide { (a..b).map(|i| v.wide_ref(i).len_utf8()).sum() } else { v.locate(b) - v.locate(a) };
    });
    if blen >= MAX_TEXT || !crate::heap::has_room(blen) {
        return None;
    }
    let mut same = true;
    let all = new_utf8(0, false, blen, clen, |out| {
        let mut at = 0;
        each(&mut |s, a, b| {
            let v = view(s);
            if v.wide {
                for j in a..b {
                    let c = v.wide_ref(j);
                    match out.get_mut(at..at + c.len_utf8()) {
                        Some(to) => at += c.encode_utf8(to).len(),
                        None => same = false,
                    }
                }
            } else {
                let x = v.locate(a);
                let n = v.locate(b) - x;
                match out.get_mut(at..at + n) {
                    Some(to) => to.copy_from_slice(unsafe { std::slice::from_raw_parts(v.data.add(x), n) }),
                    None => same = false,
                }
                at += n;
            }
        });
        same &= at == blen;
        if !same {
            out.fill(0x80); // starts no character: nothing for the index table
        }
    });
    if same {
        return Some(all);
    }
    let mut text = String::with_capacity(blen);
    each(&mut |s, a, b| text.push_str(&substring_to_rust(s, a, b)));
    (text.len() < MAX_TEXT).then(|| string(&text))
}
/// `b` as text. It is copied before it is checked: another thread may
/// write to it.
fn text_of(b: &[u8]) -> String {
    String::from_utf8(b.to_vec()).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}
pub fn string_from_chars(cs: &[char]) -> Value {
    utf8_of_chars(0, cs)
}
/// A string that string-set! refuses (substring/read-only, symbol->string).
pub fn read_only_string(cs: &[char]) -> Value {
    utf8_of_chars(F_RO | F_DEEP, cs)
}
/// `read_only_string` of the characters of `s`.
pub fn read_only_string_of(s: &str) -> Value {
    utf8_of(F_RO | F_DEEP, false, s)
}
fn immortal_string(s: &str) -> Value {
    utf8_of(F_RO | F_DEEP, true, s)
}
#[inline(always)]
pub fn is_string(v: Value) -> bool {
    is(v, T_STRING)
}

/// A string made by `substring/shared`: its characters are a range of
/// another string's, so writes through either show in both.
pub const F_SHARED: u64 = 1 << 24;

/// Payload of a shared substring: length, the string that owns the
/// characters (never itself shared), start. Both count characters:
/// they stay true when the owner's buffer changes.
pub fn shared_substring(s: Value, start: usize, end: usize) -> Value {
    let (owner, base) = if header(s) & F_SHARED != 0 { (get(s, 1), get_raw(s, 2) as usize) } else { (s, 0) };
    let v = new_obj(T_STRING, F_SHARED | header(s) & (F_RO | F_DEEP), 3);
    set_raw(v, 0, (end - start) as usize);
    init(v, 1, owner);
    set_raw(v, 2, (base + start) as usize);
    v
}
fn scan_string(v: Value, f: &mut dyn FnMut(*mut u64)) {
    // The buffer, or the owner of a shared substring.
    f(unsafe { ptr(v).add(if header(v) & F_SHARED != 0 { 2 } else { 1 }) });
}

/// The characters of a string as they are at one moment: the owner's
/// buffer, loaded once, and the range of it the string covers.
#[derive(Clone, Copy)]
struct View {
    owner: Value,
    buf: Value,
    data: *mut u8,
    wide: bool,
    /// Byte length and character count of the whole buffer.
    blen: usize,
    clen: usize,
    /// First character of the string in the buffer, and its length.
    base: usize,
    len: usize,
}
#[inline(always)]
fn view(v: Value) -> View {
    let (owner, base, len) = if header(v) & F_SHARED != 0 { (get(v, 1), get_raw(v, 2) as usize, Some(get_raw(v, 0) as usize)) } else { (v, 0, None) };
    let buf = get(owner, 0);
    let (blen, clen) = buf_lens(buf);
    View { owner, buf, data: buf_data(buf), wide: header(buf) & F_WIDE != 0, blen, clen, base, len: len.unwrap_or(clen) }
}
impl View {
    #[inline(always)]
    fn wide_ref(&self, i: usize) -> char {
        let c = unsafe { (*(self.data as *const AtomicU32).add(self.base + i)).load(Relaxed) };
        char::from_u32(c).unwrap_or('\u{fffd}')
    }
    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.data, self.blen) }
    }
    /// Byte offset of character `i` of the string (`i` = length gives
    /// the end). UTF-8 buffers only.
    #[inline(always)]
    fn locate(&self, i: usize) -> usize {
        let i = self.base + i;
        if self.blen == self.clen {
            return i;
        }
        utf8::locate(self.table(), i)
    }
    /// The index of a UTF-8 buffer that is not ASCII.
    #[inline(always)]
    fn table(&self) -> &[utf8::Entry] {
        unsafe { std::slice::from_raw_parts(buf_table(self.buf, self.blen), utf8::entries(self.clen)) }
    }
    #[inline(always)]
    fn get(&self, i: usize) -> char {
        if self.wide {
            return self.wide_ref(i);
        }
        if self.blen == self.clen {
            return unsafe { *self.data.add(self.base + i) } as char;
        }
        utf8::decode(self.bytes(), self.locate(i)).0
    }
    /// The bytes of the string when it is UTF-8.
    #[inline]
    fn utf8(&self) -> Option<&[u8]> {
        if self.wide {
            return None;
        }
        if self.blen == self.clen {
            return Some(&self.bytes()[self.base..self.base + self.len]);
        }
        let (a, b) = (self.locate(0), self.locate(self.len));
        Some(&self.bytes()[a..b])
    }
}

#[inline(always)]
pub fn string_len(v: Value) -> usize {
    if header(v) & F_SHARED != 0 {
        return get_raw(v, 0) as usize;
    }
    (get_raw(get(v, 0), 0) >> 32) as usize
}
#[inline(always)]
pub fn string_ref(v: Value, i: usize) -> char {
    view(v).get(i)
}
/// Character `i`, if the string has one.
#[inline(always)]
pub fn string_get(v: Value, i: usize) -> Option<char> {
    let w = view(v);
    (i < w.len).then(|| w.get(i))
}
/// Store character `i`. False when the string has to become wide for it
/// and there is no memory for that (`strings::store_char` raises it).
#[must_use]
pub fn string_set(v: Value, i: usize, c: char) -> bool {
    let w = view(v);
    let i = w.base + i;
    if !w.wide {
        let mut e = [0u8; 4];
        let n = c.encode_utf8(&mut e).len();
        let p = View { base: 0, ..w }.locate(i);
        if utf8::width(unsafe { *w.data.add(p) }) == n && p + n <= w.blen {
            // Same width: in place. A reader racing this sees old or
            // new bytes, or a mix that decodes to U+FFFD.
            for k in 0..n {
                unsafe { (*(w.data.add(p + k) as *const std::sync::atomic::AtomicU8)).store(e[k], Relaxed) };
            }
            return true;
        }
        if 4 * w.clen >= MAX_TEXT || !heap::has_room(4 * w.clen) {
            return false;
        }
        widen(w);
        string_set_wide(get(w.owner, 0), i, c);
        return true;
    }
    string_set_wide(w.buf, i, c);
    true
}
fn string_set_wide(buf: Value, i: usize, c: char) {
    unsafe { (*(buf_data(buf) as *const AtomicU32).add(i)).store(c as u32, Relaxed) };
}
/// Give the owner a UTF-32 copy of its characters. Two threads that
/// widen one string at once each install a full copy; the write of
/// one of them may be lost, like any unsynchronized pair of writes.
#[cold]
fn widen(w: View) {
    let all = View { base: 0, len: w.clen, ..w };
    let buf = new_wide(header(w.owner) & (F_RO | F_DEEP), w.clen);
    let dst = buf_data(buf) as *mut u32;
    let mut k = 0;
    all.for_each(|c| {
        unsafe { dst.add(k).write(c as u32) };
        k += 1;
    });
    if w.clen % 2 == 1 {
        unsafe { dst.add(w.clen).write(0) };
    }
    set(w.owner, 0, buf);
}
impl View {
    fn for_each(&self, mut f: impl FnMut(char)) {
        if self.wide {
            for i in 0..self.len {
                f(self.wide_ref(i));
            }
        } else {
            let b = self.utf8().unwrap();
            let mut p = 0;
            while p < b.len() {
                let (c, n) = utf8::decode(b, p);
                f(c);
                p += n;
            }
        }
    }
}
/// Call `f` with each character in order (no index lookups).
pub fn string_for_each(v: Value, f: impl FnMut(char)) {
    view(v).for_each(f)
}
/// Characters `a..b` of a string, from either end, without a copy.
/// Indices are trusted.
pub fn string_iter(v: Value, a: usize, b: usize) -> impl DoubleEndedIterator<Item = char> {
    let w = view(v);
    // Code units: UTF-32 ones, or the bytes of `a..b`.
    let (mut at, mut end) = if w.wide { (a, b) } else { (w.locate(a), w.locate(b)) };
    StringIter {
        next: move |back: bool| {
            if at >= end {
                return None;
            }
            if w.wide {
                if back {
                    end -= 1;
                    return Some(w.wide_ref(end));
                }
                at += 1;
                return Some(w.wide_ref(at - 1));
            }
            let s = &w.bytes()[..end];
            if back {
                end -= 1;
                while end > at && s[end] & 0xc0 == 0x80 {
                    end -= 1;
                }
                return Some(utf8::decode(s, end).0);
            }
            let (c, n) = utf8::decode(s, at);
            at += n;
            Some(c)
        },
    }
}
struct StringIter<F> {
    next: F,
}
impl<F: FnMut(bool) -> Option<char>> Iterator for StringIter<F> {
    type Item = char;
    #[inline]
    fn next(&mut self) -> Option<char> {
        (self.next)(false)
    }
}
impl<F: FnMut(bool) -> Option<char>> DoubleEndedIterator for StringIter<F> {
    #[inline]
    fn next_back(&mut self) -> Option<char> {
        (self.next)(true)
    }
}
/// A new string, with `f` of each character from `start` to `end`; `ascii` is
/// `f` on ASCII bytes.
pub fn string_map(v: Value, (start, end): (usize, usize), ascii: fn(&mut [u8]), f: fn(char) -> char) -> Value {
    let w = view(v);
    if !w.wide && w.blen == w.clen {
        let mut b = w.bytes()[w.base..w.base + w.len].to_vec();
        ascii(&mut b[start..end]);
        return string(&String::from_utf8_lossy(&b));
    }
    let (mut out, mut i) = (String::with_capacity(w.len), 0);
    w.for_each(|c| {
        out.push(if (start..end).contains(&i) { f(c) } else { c });
        i += 1;
    });
    string(&out)
}
/// `f` on the text of a string. The text is a copy, so `f` may allocate
/// or block; a short one is copied to the stack.
pub fn with_str<R>(v: Value, f: impl FnOnce(&str) -> R) -> R {
    let w = view(v);
    if let Some(b) = w.utf8().filter(|b| b.len() <= 256) {
        let mut copy = [0u8; 256];
        copy[..b.len()].copy_from_slice(b);
        if let Ok(s) = std::str::from_utf8(&copy[..b.len()]) {
            return f(s);
        }
    }
    f(&string_to_rust(v))
}
pub fn string_chars(v: Value) -> Vec<char> {
    let w = view(v);
    let mut out = Vec::with_capacity(w.len);
    w.for_each(|c| out.push(c));
    out
}
pub fn string_to_rust(v: Value) -> String {
    let w = view(v);
    match w.utf8() {
        Some(b) => text_of(b),
        None => {
            let mut out = String::with_capacity(w.len);
            w.for_each(|c| out.push(c));
            out
        }
    }
}
/// Characters `a..b` of a string as Rust text.
pub fn substring_to_rust(v: Value, a: usize, b: usize) -> String {
    let w = view(v);
    if w.wide {
        return (a..b).map(|i| w.wide_ref(i)).collect();
    }
    text_of(&w.bytes()[w.locate(a)..w.locate(b)])
}
/// The first (`right`: last) character of `a..b` that `p` accepts.
pub fn string_find(v: Value, a: usize, b: usize, right: bool, mut p: impl FnMut(char) -> bool) -> Option<usize> {
    let w = view(v);
    if !w.wide && w.blen == w.clen {
        let s = &w.bytes()[w.base + a..w.base + b];
        let i = if right { s.iter().rposition(|&c| p(c as char)) } else { s.iter().position(|&c| p(c as char)) };
        return i.map(|i| a + i);
    }
    if right || w.wide {
        let at = |i: &usize| p(w.get(*i));
        return if right { (a..b).rev().find(at) } else { (a..b).find(at) };
    }
    let mut at = w.locate(a);
    for i in a..b {
        let (c, n) = utf8::decode(w.bytes(), at);
        if p(c) {
            return Some(i);
        }
        at += n;
    }
    None
}
/// The UTF-8 bytes of a string with both conversions between its
/// character indices and offsets in those bytes: `f(bytes, byte_of,
/// char_of)`. For code that hands the text to something that counts
/// bytes (the C library's regex).
pub fn with_text<R>(v: Value, f: impl FnOnce(&[u8], &dyn Fn(usize) -> usize, &dyn Fn(usize) -> usize) -> R) -> R {
    let w = view(v);
    if w.wide {
        return with_text(string(&string_to_rust(v)), f);
    }
    let all = w.bytes();
    let (a, e) = (w.locate(0), w.locate(w.len));
    let char_of = |p: usize| {
        let p = (a + p).min(e);
        let n = if w.blen == w.clen {
            p
        } else {
            utf8::rank(all, w.table(), p)
        };
        n - w.base
    };
    f(&all[a..e], &|i| w.locate(i.min(w.len)) - a, &char_of)
}
/// The UTF-8 bytes of a string, for hashing and comparing: `f` gets
/// them without a copy when the string is stored that way.
pub fn with_utf8<R>(v: Value, f: impl FnOnce(&[u8]) -> R) -> R {
    let w = view(v);
    match w.utf8() {
        Some(b) => f(b),
        None => f(string_to_rust(v).as_bytes()),
    }
}

// ---------------------------------------------------------------- variables

/// A top-level variable or a box: payload [value, name]; name is #f for boxes.
pub fn variable(val: Value, name: Value) -> Value {
    let v = new_obj(T_VARIABLE, 0, 2);
    init(v, 0, val);
    init(v, 1, name);
    v
}
pub fn immortal_variable(val: Value, name: Value) -> Value {
    let v = new_immortal(T_VARIABLE, 0, 2);
    init(v, 0, val);
    init(v, 1, name);
    v
}
#[inline(always)]
pub fn is_variable(v: Value) -> bool {
    is(v, T_VARIABLE)
}

// ---------------------------------------------------------------- closures

/// A closure: payload [code (raw function id), free variables...].
#[inline(always)]
/// A closure with `nfree` free variables, all #f: deep until `FreeSet`
/// stores a capture that is not (G1).
pub fn closure(code: u32, nfree: usize) -> Value {
    let v = new_obj(T_CLOSURE, F_DEEP, 1 + nfree);
    set_raw(v, 0, code as usize);
    for i in 0..nfree {
        init(v, 1 + i, FALSE);
    }
    v
}
pub fn immortal_closure(code: u32) -> Value {
    let v = new_immortal(T_CLOSURE, F_RO | F_DEEP, 1);
    set_raw(v, 0, code as usize);
    v
}
#[inline(always)]
pub fn closure_code(v: Value) -> u32 {
    get_raw(v, 0) as u32
}
pub fn is_closure(v: Value) -> bool {
    is(v, T_CLOSURE)
}

// ---------------------------------------------------------------- primitives

pub fn prim_object(id: u16) -> Value {
    let v = new_immortal(T_PRIM, F_RO | F_DEEP, 1);
    set_raw(v, 0, id as usize);
    v
}
pub fn prim_id(v: Value) -> u16 {
    get_raw(v, 0) as u16
}

pub fn is_procedure(v: Value) -> bool {
    if !v.is_heap() {
        return false;
    }
    let h = header(v);
    match h as u16 {
        T_CLOSURE | T_PRIM | T_CONT => true,
        T_STRUCT => h & (F_APPLICABLE | F_DISPATCH) != 0,
        _ => false,
    }
}

// ---------------------------------------------------------------- structs

/// Minimal structs (records arrive in M3): payload [vtable, fields...].
/// Guile's `struct-ref/immediate i` is field i, payload word 1+i.
pub fn make_struct(vtable: Value, fields: &[Value], applicable: bool) -> Value {
    let v = new_obj(
        T_STRUCT,
        if applicable { F_APPLICABLE } else { 0 },
        1 + fields.len(),
    );
    init(v, 0, vtable);
    for (i, &f) in fields.iter().enumerate() {
        init(v, 1 + i, f);
    }
    v
}
pub fn is_struct(v: Value) -> bool {
    is(v, T_STRUCT)
}

// ---------------------------------------------------------------- equality

pub fn eqv(a: Value, b: Value) -> bool {
    if a == b {
        return true;
    }
    if is_flonum(a) && is_flonum(b) {
        return flonum_val(a).to_bits() == flonum_val(b).to_bits();
    }
    if is_heap_number(a) && is_heap_number(b) && type_of(a) == type_of(b) {
        return match type_of(a) {
            T_FRACTION => eqv(get(a, 0), get(b, 0)) && eqv(get(a, 1), get(b, 1)),
            _ => len_of(a) == len_of(b) && (0..len_of(a)).all(|i| get_raw(a, i) == get_raw(b, i)),
        };
    }
    false
}

/// The answer of an equality on two objects, when there is one.
pub type Eq = Result<bool, NoAnswer>;

/// Why `equal?` has no answer here; `From` in `runtime::goops` says what a
/// primitive does with it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NoAnswer {
    /// Two instances of one GOOPS class: a method of the generic
    /// `equal?` decides, which only Scheme can call. The primitive's
    /// Scheme version starts over: the primitive must not have changed
    /// anything it would then see.
    Generic,
    /// The objects are circular, or nested deeper than the machine stack.
    TooDeep,
}

thread_local! {
    /// The lowest address native recursion may reach on this thread.
    static NATIVE_LIMIT: Cell<usize> = const { Cell::new(0) };
    /// Below this address `equal` looks for circular data as it goes down.
    static DEEP: Cell<usize> = const { Cell::new(0) };
    static KEPT: Cell<(Value, Value)> = const { Cell::new((FALSE, FALSE)) };
    /// Pairs to look at until another one is kept, and how many it was.
    static LAP: Cell<(u64, u64)> = const { Cell::new((1, 1)) };
}
/// Call near the top of the thread's stack.
pub fn set_native_limit(low: usize) {
    let here = 0u8;
    NATIVE_LIMIT.set(low);
    DEEP.set((&raw const here as usize - (1 << 20)).max(low));
}

/// `equal` on a part of an object.
fn equal_part(a: Value, b: Value) -> Eq {
    if a == b {
        return Ok(true);
    }
    let here = 0u8;
    if (&raw const here as usize) < DEEP.get() {
        if (&raw const here as usize) < NATIVE_LIMIT.get() || (a, b) == KEPT.get() {
            return Err(NoAnswer::TooDeep);
        }
        let (left, lap) = LAP.get();
        if left == 1 {
            LAP.set((lap * 2, lap * 2));
            return equal_kept(a, b);
        }
        LAP.set((left - 1, lap));
    }
    equal(a, b)
}

/// `equal`, with this pair as the one kept: two circular objects come back
/// to a pair they were at. The next pair kept, further down, stays twice as
/// long, so one stays for a whole turn. Few levels do this: the others use
/// no more stack than `equal` does, or less deep data would have an answer.
#[cold]
#[inline(never)]
fn equal_kept(a: Value, b: Value) -> Eq {
    let above = KEPT.replace((a, b));
    let answer = equal(a, b);
    KEPT.set(above);
    answer
}

pub fn equal(a: Value, b: Value) -> Eq {
    let (mut a, mut b) = (a, b);
    let mut short = 64;
    while is_pair(a) && is_pair(b) && a != b {
        if short == 0 {
            return equal_long(a, b);
        }
        short -= 1;
        if !equal_part(get(a, 0), get(b, 0))? {
            return Ok(false);
        }
        (a, b) = (get(a, 1), get(b, 1));
    }
    equal_with(a, b, &mut equal_part)
}

/// `equal` on long lists. They have no depth: two circular ones come back
/// to a pair of pairs they were at, here one kept for twice as many steps
/// each time. (Apart from `equal`, whose stack each level of deep data uses.)
#[inline(never)]
fn equal_long(a: Value, b: Value) -> Eq {
    let (mut a, mut b) = (a, b);
    let (mut kept, mut left, mut lap) = ((a, b), 64u64, 64u64);
    while is_pair(a) && is_pair(b) && a != b {
        if !equal_part(get(a, 0), get(b, 0))? {
            return Ok(false);
        }
        (a, b) = (get(a, 1), get(b, 1));
        if (a, b) == kept {
            return Err(NoAnswer::TooDeep);
        }
        left -= 1;
        if left == 0 {
            lap *= 2;
            (kept, left) = ((a, b), lap);
        }
    }
    equal_part(a, b)
}

/// (Its own function, so that its views take no stack at each level of
/// deep data.)
#[inline(never)]
fn equal_strings(a: Value, b: Value) -> bool {
    let (x, y) = (view(a), view(b));
    x.len == y.len
        && match (x.utf8(), y.utf8()) {
            (Some(x), Some(y)) => x == y,
            _ => with_utf8(a, |x| with_utf8(b, |y| x == y)),
        }
}

/// `equal?` on `a` and `b`, with `rec` for what they contain, in the
/// order of eq.c. This is the one definition of what `equal?` compares:
/// Scheme's walk, which can call the generic, uses it through
/// `%equal-parts`.
#[inline(always)]
pub fn equal_with<F: FnMut(Value, Value) -> Eq>(a: Value, b: Value, rec: &mut F) -> Eq {
    if a == b {
        return Ok(true);
    }
    // Strings are what most keys of tables and association lists are.
    if is_string(a) && is_string(b) {
        return Ok(equal_strings(a, b));
    }
    if eqv(a, b) {
        return Ok(true);
    }
    if !a.is_heap() || !b.is_heap() {
        return Ok(false);
    }
    let (ta, tb) = (type_of(a), type_of(b));
    if ta != tb {
        // Vectors can be equal to one-dimensional arrays (eq.c).
        return crate::runtime::arrays::mixed_equal(a, b, rec);
    }
    match ta {
        T_PAIR => Ok(rec(get(a, 0), get(b, 0))? && rec(get(a, 1), get(b, 1))?),
        T_VECTOR => Ok(len_of(a) == len_of(b) && all_equal((0..len_of(a)).rev(), |i| rec(get(a, i), get(b, i)))?),
        T_STRUCT if get(a, 0) != get(b, 0) => Ok(false),
        // Classes point at each other in cycles: what makes two instances
        // equal is for the generic to say, whose default method says #f.
        T_STRUCT if crate::runtime::goops::is_instance(a) => Err(NoAnswer::Generic),
        // Same vtable and equal fields (scm_i_struct_equalp); unboxed
        // fields hold fixnums, so `equal` on them is `eqv`. A field that
        // points at its own struct is skipped (R6RS enums).
        T_STRUCT => Ok(len_of(a) == len_of(b)
            && all_equal(1..len_of(a), |i| {
                let (x, y) = (get(a, i), get(b, i));
                if x == a || y == b { Ok(true) } else { rec(x, y) }
            })?),
        t => match desc(t).and_then(|d| d.equal) {
            Some(f) => f(a, b, rec),
            None => Ok(false),
        },
    }
}

/// Whether `f` holds for every index, asked in order (libguile compares
/// the elements of vectors and arrays from the last one).
#[inline]
pub fn all_equal(ix: impl Iterator<Item = usize>, mut f: impl FnMut(usize) -> Eq) -> Eq {
    for i in ix {
        if !f(i)? {
            return Ok(false);
        }
    }
    Ok(true)
}

// ---------------------------------------------------------------- literals

/// Literal pairs: immortal (code embeds their address) but mutable, as
/// in Guile, which has no immutable pairs (`append-reverse!` on a quoted
/// list is legal). Their two slots are roots.
static LITERAL_PAIRS: Mutex<Vec<Value>> = Mutex::new(Vec::new());

/// Build an immortal literal (used by the CPS loader for constants).
/// Literals never move, so code can embed them directly.
pub fn literal_pair(a: Value, b: Value) -> Value {
    let p = heap::alloc_immortal_words(2);
    let v = Value(p as u64 | PAIR_TAG);
    init(v, 0, a);
    init(v, 1, b);
    LITERAL_PAIRS.lock().unwrap().push(v);
    v
}
pub fn literal_vector(items: &[Value]) -> Value {
    let deep = if items.iter().all(|&x| is_deep(x)) { F_DEEP } else { 0 };
    let v = new_immortal(T_VECTOR, F_RO | deep, items.len());
    for (i, &x) in items.iter().enumerate() {
        init(v, i, x);
    }
    v
}
pub fn literal_string(s: &str) -> Value {
    immortal_string(s)
}
pub fn literal_flonum(f: f64) -> Value {
    immortal_flonum(f)
}

/// The text of a string or symbol.
pub fn string_or_symbol(v: Value) -> Option<String> {
    if is_string(v) {
        Some(string_to_rust(v))
    } else {
        symbol_name(v).map(|s| s.to_string())
    }
}

// ---------------------------------------------------------------- roots

/// A process-wide root: a word the collector scans and updates, for
/// values the Rust side keeps (the root obarray, standard vtables). Any
/// thread may read it, and the local collection of a task's heap does not
/// scan it, so every value is published on its way in.
pub struct Root(AtomicU64);

static ROOTS: Mutex<Vec<&'static Root>> = Mutex::new(Vec::new());

impl Root {
    #[inline]
    pub fn get(&self) -> Value {
        Value(self.0.load(READ))
    }
    pub fn set(&self, v: Value) {
        set_root_word(&self.0, v);
    }
    /// One more root for the same value (for a thread that is not a VM
    /// thread: the value is published already).
    pub fn again(&self) -> &'static Root {
        new_root(self.get())
    }
}

/// Store `v` in a root word (`Root`, `root_words`).
pub fn set_root_word(w: &AtomicU64, v: Value) {
    heap::publish(v);
    w.store(v.0, Release);
}

/// How many roots are registered (`gc-stats`).
pub fn root_count() -> usize {
    ROOTS.lock().unwrap().len()
}

/// Register a new root holding `v`.
pub fn root(v: Value) -> &'static Root {
    heap::publish(v);
    new_root(v)
}

fn new_root(v: Value) -> &'static Root {
    let r: &'static Root = Box::leak(Box::new(Root(AtomicU64::new(v.0))));
    ROOTS.lock().unwrap().push(r);
    r
}

/// Release a root made by `root` (by a running thread: a collection is
/// not scanning the list).
pub fn unroot(r: &'static Root) {
    let mut g = ROOTS.lock().unwrap();
    if let Some(i) = g.iter().position(|x| std::ptr::eq(*x, r)) {
        g.swap_remove(i);
        drop(g);
        unsafe { drop(Box::from_raw(r as *const Root as *mut Root)) };
    }
}

/// Root words handed out in blocks (`root_words`): JIT call-site caches,
/// one or two words per call site, never released.
static ROOT_BLOCKS: Mutex<(Vec<&'static [AtomicU64]>, usize)> = Mutex::new((Vec::new(), 0));
const ROOT_BLOCK: usize = 1024;

/// `n` consecutive root words (n <= 1024) holding `init`, never released.
/// Each word must always hold a valid Value.
pub fn root_words(init: &[Value]) -> &'static [AtomicU64] {
    let n = init.len();
    assert!(n <= ROOT_BLOCK);
    init.iter().for_each(|&v| heap::publish(v));
    let mut g = ROOT_BLOCKS.lock().unwrap();
    if g.0.is_empty() || g.1 + n > ROOT_BLOCK {
        let b: &'static [AtomicU64] =
            Box::leak((0..ROOT_BLOCK).map(|_| AtomicU64::new(FALSE.0)).collect::<Vec<_>>().into_boxed_slice());
        g.0.push(b);
        g.1 = 0;
    }
    let start = g.1;
    g.1 += n;
    let w = &g.0.last().unwrap()[start..start + n];
    for (a, v) in w.iter().zip(init) {
        a.store(v.0, Release);
    }
    w
}

/// Visit every registered root (the world is stopped).
pub fn scan_roots(f: &mut dyn FnMut(*mut u64)) {
    for r in ROOTS.lock().unwrap().iter() {
        f(r.0.as_ptr());
    }
    for b in ROOT_BLOCKS.lock().unwrap().0.iter() {
        for w in b.iter() {
            f(w.as_ptr());
        }
    }
    for &p in LITERAL_PAIRS.lock().unwrap().iter() {
        f(payload(p));
        f(unsafe { payload(p).add(1) });
    }
}

#[cfg(test)]
mod intern_tests {
    use super::*;

    /// spec/Intern.tla, OneSymbolPerName and PublishedComplete, on the real
    /// table: threads intern overlapping names (forcing growth) in
    /// different orders.
    #[test]
    fn concurrent_intern_one_symbol_per_name() {
        const N: usize = 1 << 14; // odd strides permute it
        let handles: Vec<_> = (0..8)
            .map(|k| {
                std::thread::spawn(move || {
                    let mut out = vec![0u64; N];
                    for j in 0..N {
                        let i = if k % 2 == 0 { j } else { N - 1 - j };
                        let i = (i * (2 * k + 1)) % N;
                        let name = format!("intern-test-{}", i);
                        let v = intern(&name);
                        assert_eq!(symbol_name(v), Some(name.as_str()));
                        out[i] = v.0;
                    }
                    out
                })
            })
            .collect();
        let results: Vec<Vec<u64>> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        for i in 0..N {
            assert!(results.iter().all(|r| r[i] == results[0][i]), "name {} interned twice", i);
            assert_eq!(intern(&format!("intern-test-{}", i)).0, results[0][i]);
        }
    }
}
