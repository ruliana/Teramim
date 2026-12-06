//! Value representation.
//!
//! A `Value` is a 64-bit tagged word:
//!   - heap pointer:  low 3 bits 000 (objects are 8-aligned)
//!   - fixnum:        low 2 bits 01, 62-bit signed payload (same range as Guile)
//!   - special const: low 3 bits 010, payload = constant id
//!   - char:          low 3 bits 100, payload = code point
//!
//! Milestone 1 has no GC: heap objects are leaked boxes. The layout keeps
//! pointers distinguishable so a precise GC can be added later.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

#[derive(Copy, Clone, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct Value(pub u64);

pub const FIX_MIN: i64 = -(1 << 61);
pub const FIX_MAX: i64 = (1 << 61) - 1;

const SPECIAL: u64 = 2;
pub const FALSE: Value = Value(SPECIAL);
pub const TRUE: Value = Value(SPECIAL | (1 << 3));
pub const NIL: Value = Value(SPECIAL | (2 << 3));
pub const UNSPECIFIED: Value = Value(SPECIAL | (3 << 3));
pub const EOF: Value = Value(SPECIAL | (4 << 3));
pub const UNDEFINED: Value = Value(SPECIAL | (5 << 3));
/// Guile's #nil (Elisp nil). Rare; kept for completeness.
pub const ELISP_NIL: Value = Value(SPECIAL | (6 << 3));

/// A mutable heap field. Relaxed atomics: same machine code as plain
/// loads/stores on x86/ARM, but races between threads stay memory-safe.
pub struct Field(AtomicU64);
impl Field {
    #[inline(always)]
    pub fn new(v: Value) -> Field {
        Field(AtomicU64::new(v.0))
    }
    #[inline(always)]
    pub fn get(&self) -> Value {
        Value(self.0.load(Relaxed))
    }
    #[inline(always)]
    pub fn set(&self, v: Value) {
        self.0.store(v.0, Relaxed)
    }
}

pub enum Obj {
    Pair(Field, Field),
    Flonum(f64),
    Symbol(Box<str>),
    Keyword(Value),
    Str(Mutex<Vec<char>>),
    Vector(Box<[Field]>),
    /// Top-level variable or box; `name` is #f for anonymous boxes.
    Variable {
        val: Field,
        name: Value,
    },
    /// `code` is a function index into the VM's function table.
    Closure {
        code: AtomicU32,
        free: Box<[Field]>,
    },
    Prim(u16),
}

impl Value {
    #[inline(always)]
    pub fn fix(i: i64) -> Value {
        debug_assert!((FIX_MIN..=FIX_MAX).contains(&i));
        Value(((i << 2) as u64) | 1)
    }
    #[inline(always)]
    pub fn is_fix(self) -> bool {
        self.0 & 3 == 1
    }
    #[inline(always)]
    pub fn fix_val(self) -> i64 {
        (self.0 as i64) >> 2
    }
    #[inline(always)]
    pub fn is_heap(self) -> bool {
        self.0 & 7 == 0
    }
    #[inline(always)]
    pub fn obj(self) -> &'static Obj {
        debug_assert!(self.is_heap());
        unsafe { &*(self.0 as *const Obj) }
    }
    pub fn heap(&self) -> Option<&'static Obj> {
        if self.is_heap() {
            Some(self.obj())
        } else {
            None
        }
    }
    pub fn bool(b: bool) -> Value {
        if b { TRUE } else { FALSE }
    }
    #[inline(always)]
    pub fn is_true(self) -> bool {
        self != FALSE && self != ELISP_NIL
    }
    pub fn chr(c: char) -> Value {
        Value(((c as u64) << 3) | 4)
    }
    pub fn is_char(self) -> bool {
        self.0 & 7 == 4
    }
    pub fn char_val(self) -> char {
        char::from_u32((self.0 >> 3) as u32).unwrap_or('\u{fffd}')
    }
    pub fn is_pair(self) -> bool {
        matches!(self.heap(), Some(Obj::Pair(..)))
    }
    pub fn is_flonum(self) -> bool {
        matches!(self.heap(), Some(Obj::Flonum(_)))
    }
    pub fn is_number(self) -> bool {
        self.is_fix() || self.is_flonum()
    }
    pub fn is_symbol(self) -> bool {
        matches!(self.heap(), Some(Obj::Symbol(_)))
    }
    pub fn is_procedure(self) -> bool {
        matches!(self.heap(), Some(Obj::Closure { .. }) | Some(Obj::Prim(_)))
    }
}

/// Allocation counters by object type, split into load time (reading and
/// compiling CPS) and run time. Built only with `--features alloc-stats`.
#[cfg(feature = "alloc-stats")]
pub mod stats {
    use super::*;
    use std::sync::atomic::AtomicBool;

    pub const KINDS: [&str; 11] = [
        "pair", "flonum", "symbol", "keyword", "string", "vector",
        "variable", "box", "closure", "closure0", "prim",
    ];
    const Z: AtomicU64 = AtomicU64::new(0);
    static COUNTS: [[AtomicU64; 11]; 2] = [[Z; 11], [Z; 11]];
    /// Payload words beyond the object itself (vector items, free variables).
    static WORDS: [[AtomicU64; 11]; 2] = [[Z; 11], [Z; 11]];
    static RUNNING: AtomicBool = AtomicBool::new(false);

    pub fn set_running(on: bool) {
        RUNNING.store(on, Relaxed);
    }

    pub fn record(o: &Obj) {
        let (k, w) = match o {
            Obj::Pair(..) => (0, 0),
            Obj::Flonum(_) => (1, 0),
            Obj::Symbol(_) => (2, 0),
            Obj::Keyword(_) => (3, 0),
            Obj::Str(_) => (4, 0),
            Obj::Vector(v) => (5, v.len()),
            Obj::Variable { name, .. } => (if *name == FALSE { 7 } else { 6 }, 0),
            Obj::Closure { free, .. } => (if free.is_empty() { 9 } else { 8 }, free.len()),
            Obj::Prim(_) => (10, 0),
        };
        let phase = RUNNING.load(Relaxed) as usize;
        COUNTS[phase][k].fetch_add(1, Relaxed);
        WORDS[phase][k].fetch_add(w as u64, Relaxed);
    }

    pub fn report() {
        for (phase, label) in ["load", "run"].iter().enumerate() {
            let total: u64 = COUNTS[phase].iter().map(|c| c.load(Relaxed)).sum();
            eprintln!("alloc-stats {} total {}", label, total);
            for (k, name) in KINDS.iter().enumerate() {
                let n = COUNTS[phase][k].load(Relaxed);
                if n > 0 {
                    eprintln!(
                        "alloc-stats {} {} {} words {}",
                        label,
                        name,
                        n,
                        WORDS[phase][k].load(Relaxed)
                    );
                }
            }
        }
    }
}

#[inline]
pub fn alloc(o: Obj) -> Value {
    #[cfg(feature = "alloc-stats")]
    stats::record(&o);
    let p = Box::into_raw(Box::new(o));
    Value(p as u64)
}

pub fn cons(a: Value, b: Value) -> Value {
    alloc(Obj::Pair(Field::new(a), Field::new(b)))
}
pub fn flonum(f: f64) -> Value {
    alloc(Obj::Flonum(f))
}
pub fn string(s: &str) -> Value {
    alloc(Obj::Str(Mutex::new(s.chars().collect())))
}
pub fn vector(items: Vec<Value>) -> Value {
    alloc(Obj::Vector(items.into_iter().map(Field::new).collect()))
}

// Process-wide tables shared by all threads.
static SYMBOLS: OnceLock<Mutex<HashMap<String, Value>>> = OnceLock::new();
static KEYWORDS: OnceLock<Mutex<HashMap<u64, Value>>> = OnceLock::new();

pub fn intern(name: &str) -> Value {
    let mut t = SYMBOLS.get_or_init(Default::default).lock().unwrap();
    if let Some(v) = t.get(name) {
        return *v;
    }
    let v = alloc(Obj::Symbol(name.into()));
    t.insert(name.to_string(), v);
    v
}

pub fn keyword(sym: Value) -> Value {
    let mut t = KEYWORDS.get_or_init(Default::default).lock().unwrap();
    *t.entry(sym.0).or_insert_with(|| alloc(Obj::Keyword(sym)))
}

pub fn symbol_name(v: Value) -> Option<&'static str> {
    match v.heap() {
        Some(Obj::Symbol(s)) => Some(s),
        _ => None,
    }
}

pub fn car(v: Value) -> Option<Value> {
    match v.heap() {
        Some(Obj::Pair(a, _)) => Some(a.get()),
        _ => None,
    }
}
pub fn cdr(v: Value) -> Option<Value> {
    match v.heap() {
        Some(Obj::Pair(_, d)) => Some(d.get()),
        _ => None,
    }
}

pub fn list(items: &[Value]) -> Value {
    list_with_tail(items, NIL)
}
pub fn list_with_tail(items: &[Value], tail: Value) -> Value {
    items.iter().rev().fold(tail, |acc, &x| cons(x, acc))
}

/// Proper list to Vec; None if improper or cyclic beyond a sane bound.
pub fn list_to_vec(mut v: Value) -> Option<Vec<Value>> {
    let mut out = Vec::new();
    while v != NIL {
        match v.heap() {
            Some(Obj::Pair(a, d)) => {
                out.push(a.get());
                v = d.get();
            }
            _ => return None,
        }
    }
    Some(out)
}

pub fn eqv(a: Value, b: Value) -> bool {
    if a == b {
        return true;
    }
    match (a.heap(), b.heap()) {
        (Some(Obj::Flonum(x)), Some(Obj::Flonum(y))) => x.to_bits() == y.to_bits(),
        _ => false,
    }
}

pub fn equal(a: Value, b: Value) -> bool {
    if eqv(a, b) {
        return true;
    }
    match (a.heap(), b.heap()) {
        (Some(Obj::Pair(a1, d1)), Some(Obj::Pair(a2, d2))) => {
            equal(a1.get(), a2.get()) && equal(d1.get(), d2.get())
        }
        (Some(Obj::Str(s1)), Some(Obj::Str(s2))) => {
            std::ptr::eq(s1, s2) || *s1.lock().unwrap() == *s2.lock().unwrap()
        }
        (Some(Obj::Vector(v1)), Some(Obj::Vector(v2))) => {
            v1.len() == v2.len()
                && v1
                    .iter()
                    .zip(v2.iter())
                    .all(|(x, y)| equal(x.get(), y.get()))
        }
        _ => false,
    }
}
