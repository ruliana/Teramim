//! GOOPS builtins (libguile/goops.c): the extension `scm_init_goops_builtins`
//! that module/oop/goops.scm loads. `class-of` answers from Rust for
//! everything but structs whose vtable has no class yet, ports and other
//! plugin types; for those it returns #f and the Scheme wrapper
//! (runtime/kernel.scm, `%goops-class-of-slow`) makes the class.

use super::{Builder, Error, R, ALLOCATES, PURE};
use super::structs::{self as st, OFFSET_USER};
use crate::object::{self as o, FALSE, NIL, TRUE, UNSPECIFIED, Value};
use crate::prim;
use crate::runtime::numbers::{self, Num};
use std::sync::{Mutex, OnceLock};

pub const F_GOOPS_CLASS: i64 = 1 << 9;
pub const F_GOOPS_SLOT: i64 = 1 << 10;
pub const F_GOOPS_STATIC: i64 = 1 << 11;
pub const F_GOOPS_INDIRECT: i64 = 1 << 12;
pub const F_GOOPS_NEEDS_MIGRATION: i64 = 1 << 13;

/// The builtin classes, in this order (looked up by `%goops-early-init`).
pub const CLASS_NAMES: [&str; 27] = [
    "<boolean>", "<char>", "<pair>", "<procedure>", "<string>", "<symbol>", "<primitive-generic>",
    "<vector>", "<null>", "<integer>", "<real>", "<complex>", "<fraction>", "<unknown>", "<keyword>",
    "<syntax>", "<atomic-box>", "<foreign>", "<hashtable>", "<fluid>", "<dynamic-state>", "<frame>",
    "<vm-continuation>", "<bytevector>", "<uvec>", "<array>", "<bitvector>",
];
const C_BOOLEAN: usize = 0;
const C_CHAR: usize = 1;
const C_PAIR: usize = 2;
const C_PROCEDURE: usize = 3;
const C_STRING: usize = 4;
const C_SYMBOL: usize = 5;
const C_VECTOR: usize = 7;
const C_NULL: usize = 8;
const C_INTEGER: usize = 9;
const C_REAL: usize = 10;
const C_COMPLEX: usize = 11;
const C_FRACTION: usize = 12;
const C_UNKNOWN: usize = 13;
const C_KEYWORD: usize = 14;
const C_SYNTAX: usize = 15;
const C_FOREIGN: usize = 17;
const C_HASHTABLE: usize = 18;
const C_FLUID: usize = 19;
const C_BYTEVECTOR: usize = 23;
const C_UVEC: usize = 24;
const C_ARRAY: usize = 25;
const C_BITVECTOR: usize = 26;

const _: () = assert!(GENERIC_CAPABLE.len() <= 128);
/// Guile's primitive generics (SCM_GPROC / SCM_PRIMITIVE_GENERIC). The
/// primitives of the two-valued divisions answer a pair (kernel.scm).
pub const GENERIC_CAPABLE: &[&str] = &[
    "equal?", "setter", "write", "display", "exact?", "inexact?", "odd?", "even?", "finite?", "inf?", "nan?",
    "abs", "quotient", "remainder", "modulo", "floor-quotient", "floor-remainder", "%floor/", "ceiling-quotient",
    "ceiling-remainder", "%ceiling/", "truncate-quotient", "truncate-remainder", "%truncate/", "centered-quotient",
    "centered-remainder", "%centered/", "round-quotient", "round-remainder", "%round/", "gcd", "lcm", "=", "<", ">",
    "<=", ">=", "zero?", "positive?", "negative?", "max", "min", "+", "-", "*", "/", "truncate", "round", "floor",
    "ceiling", "expt", "sin", "cos", "tan", "sinh", "cosh", "tanh", "asin", "acos", "atan", "asinh", "acosh",
    "atanh", "real-part", "imag-part", "numerator", "denominator", "magnitude", "angle", "exact->inexact",
    "inexact->exact", "log", "log10", "exp", "sqrt",
];

/// Primitive object -> (generic, trampoline). The trampoline takes the
/// primitive and #f first (Error::Redirect's convention) and calls the generic.
static GENERICS: Mutex<Vec<(Value, &'static o::Root, &'static o::Root)>> = Mutex::new(Vec::new());

fn prim_name(p: Value) -> Option<&'static str> {
    if !o::is(p, o::T_PRIM) {
        return None;
    }
    let reg = super::registry();
    reg.objects.iter().position(|&x| x == p).map(|i| reg.prims[i].name)
}

/// Scheme procedures that act as primitive generics (write and display
/// are Scheme in rvm).
static EXTRA_CAPABLE: Mutex<Vec<&'static o::Root>> = Mutex::new(Vec::new());

fn capable(p: Value) -> bool {
    prim_name(p).is_some_and(|n| GENERIC_CAPABLE.contains(&n))
        || EXTRA_CAPABLE.lock().unwrap().iter().any(|r| r.get() == p)
}

fn generic_of(p: Value) -> Option<(Value, Value)> {
    let g = GENERICS.lock().unwrap();
    g.iter().find(|e| e.0 == p).map(|e| (e.1.get(), e.2.get()))
}

/// Call a primitive generic through the general call path: `write` and
/// `display` of a GOOPS instance (print.c) and arguments the primitive
/// rejects go to its generic. (`equal?` finds the instances to ask its
/// generic about wherever they are: `object::NoAnswer::Generic`.)
pub fn call_generic(ctx: &mut super::Ctx, pd: &super::PrimDef, p: Value, args: &[Value]) -> R<Value> {
    let inst0 = !args.is_empty() && is_instance(args[0]);
    if inst0 && matches!(pd.name, "write" | "display") {
        if let Some((_, t)) = generic_of(p) {
            return Err(Error::Redirect(t, FALSE));
        }
    }
    let r = (pd.f)(ctx, args);
    if let Err(Error::Throw { key: "wrong-type-arg", .. }) = &r {
        if let Some((_, t)) = generic_of(p) {
            return Err(Error::Redirect(t, FALSE));
        }
    }
    r
}

/// The Scheme versions of the primitives that compare with `equal?`
/// (kernel.scm, `%equal-by-generic`), called with the primitive and #f first.
static EQUAL_BY_GENERIC: OnceLock<&'static o::Root> = OnceLock::new();

/// The generic of `equal?`, also in `GENERICS` (here without a search).
static EQUAL_GENERIC: OnceLock<&'static o::Root> = OnceLock::new();

impl From<o::NoAnswer> for Error {
    fn from(why: o::NoAnswer) -> Error {
        match why {
            o::NoAnswer::Generic => Error::Redirect(EQUAL_BY_GENERIC.get().expect("the kernel is loaded").get(), FALSE),
            o::NoAnswer::TooDeep => Error::stack_overflow(),
        }
    }
}

/// What asks the generics of `<`, `>`, `<=` and `>=` (kernel.scm,
/// `%order-by-generic`).
static ORDER_BY_GENERIC: OnceLock<&'static o::Root> = OnceLock::new();

/// The compiler has `<` and `<=` only: `(> x y)` is `(< y x)` to it. So
/// the methods to look for are those of both names. The answer is a
/// procedure and its arguments: the first generic that has met these
/// arguments, or what finds out which one has a method for them.
fn order_generic(strict: bool, x: Value, y: Value) -> Option<(Value, Vec<Value>)> {
    let names = if strict { ["<", ">"] } else { ["<=", ">="] };
    for (name, args) in names.into_iter().zip([[x, y], [y, x]]) {
        let met = |g: &Value| {
            let d = st::field(*g, 0);
            o::is_struct(d) && o::header(d) & o::F_DISPATCH != 0 && dispatch_entry(d, 2, &|i| args[i]).is_some()
        };
        if let Some(g) = generic_named(name).filter(met) {
            return Some((g, args.to_vec()));
        }
    }
    let any = ["<", ">", "<=", ">="].into_iter().any(|name| generic_named(name).is_some());
    any.then(|| (ORDER_BY_GENERIC.get().expect("the kernel is loaded").get(), vec![Value::bool(strict), x, y]))
}

static SLOW: Mutex<Option<&'static o::Root>> = Mutex::new(None);

/// The built-in classes, in CLASS_NAMES order. The roots keep them alive;
/// `class` reads the same values without a lock (dispatch calls it per argument).
static CLASSES: Mutex<Vec<&'static o::Root>> = Mutex::new(Vec::new());
static CLASS_TAB: [std::sync::atomic::AtomicU64; CLASS_NAMES.len()] =
    [const { std::sync::atomic::AtomicU64::new(FALSE.0) }; CLASS_NAMES.len()];

#[inline]
fn class(i: usize) -> Value {
    Value(CLASS_TAB[i].load(std::sync::atomic::Ordering::Relaxed))
}

pub fn is_instance(x: Value) -> bool {
    o::is_struct(x) && {
        let vt = st::vtable_of(x);
        o::is_struct(vt) && st::vtable_flags(vt) & F_GOOPS_CLASS != 0
    }
}

/// Field 7 of a non-GOOPS vtable caches its class (scm_i_define_class_for_vtable
/// keeps a weak table instead).
const I_CLASS_CACHE: usize = 7;

/// Instances of GOOPS classes are checked inline: they are what generics
/// dispatch on.
#[inline]
pub fn class_of(x: Value) -> Value {
    if x.is_heap() && o::type_of(x) == o::T_STRUCT {
        let vt = st::vtable_of(x);
        if st::vtable_flags(vt) & (F_GOOPS_CLASS | F_GOOPS_INDIRECT) == F_GOOPS_CLASS {
            return vt;
        }
    }
    class_of_any(x)
}

fn class_of_any(x: Value) -> Value {
    if x.is_fix() {
        return class(C_INTEGER);
    }
    if x.is_char() {
        return class(C_CHAR);
    }
    if x == TRUE || x == FALSE {
        return class(C_BOOLEAN);
    }
    if x == NIL {
        return class(C_NULL);
    }
    if let Some(n) = numbers::get(x) {
        return class(match n {
            Num::I(_) | Num::B(_) => C_INTEGER,
            Num::Q(_) => C_FRACTION,
            Num::F(_) => C_REAL,
            Num::C(..) => C_COMPLEX,
        });
    }
    if !x.is_heap() {
        return class(C_UNKNOWN);
    }
    match o::type_of(x) {
        o::T_PAIR => class(C_PAIR),
        o::T_SYMBOL => class(C_SYMBOL),
        o::T_VECTOR => class(C_VECTOR),
        o::T_STRING => class(C_STRING),
        o::T_KEYWORD => class(C_KEYWORD),
        o::T_FLUID => class(C_FLUID),
        o::T_PRIM | o::T_CLOSURE if generic_of(x).is_some() => class(6),
        o::T_CLOSURE | o::T_PRIM => class(C_PROCEDURE),
        // A continuation is called like any procedure (<vm-continuation>
        // is libguile's unwrapped object).
        o::T_CONT => class(C_PROCEDURE),
        o::T_STRUCT => {
            let vt = st::vtable_of(x);
            let f = st::vtable_flags(vt);
            if f & F_GOOPS_CLASS != 0 {
                if f & F_GOOPS_INDIRECT != 0 {
                    // The slots object is the last field.
                    let slots = st::field(x, st::size(x) - 1);
                    if o::is_struct(slots) && st::vtable_flags(st::vtable_of(slots)) & F_GOOPS_NEEDS_MIGRATION != 0 {
                        return FALSE;
                    }
                }
                return vt;
            }
            let c = st::field(vt, I_CLASS_CACHE);
            if o::is_struct(c) { c } else { FALSE }
        }
        t => {
            if super::arrays::is_array_obj(x) {
                return class(C_ARRAY);
            }
            if super::bitvectors::is_bitvector(x) {
                return class(C_BITVECTOR);
            }
            if super::bytevectors::is_bv(x) {
                return class(if super::bytevectors::etype(x) == 0 { C_BYTEVECTOR } else { C_UVEC });
            }
            match o::desc(t).map(|d| d.name) {
                Some("hash-table") => class(C_HASHTABLE),
                Some("syntax") => class(C_SYNTAX),
                Some("bignum") => class(C_INTEGER),
                Some("fraction") => class(C_FRACTION),
                Some("complex") => class(C_COMPLEX),
                Some("pointer") => class(C_FOREIGN),
                _ => FALSE,
            }
        }
    }
}

/// The primitive generics that have methods: a bit per GENERIC_CAPABLE name.
static EXTENDED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The bit of the primitive generic `name`; 0 for other names.
pub fn generic_bit(name: &str) -> u128 {
    GENERIC_CAPABLE.iter().position(|n| *n == name).map_or(0, |i| 1 << i)
}

/// The generics that extend `generics` (bits): what these primitives may
/// also run.
pub fn extensions(generics: u128) -> impl Iterator<Item = Value> {
    let e = |i: usize| EXTENDED[i].load(std::sync::atomic::Ordering::Relaxed) as u128;
    let on = if generics == 0 { 0 } else { generics & (e(0) | e(1) << 64) };
    (0..if on == 0 { 0 } else { GENERIC_CAPABLE.len() })
        .filter(move |i| on >> i & 1 != 0)
        .map(|i| generic_named(GENERIC_CAPABLE[i]).unwrap_or(FALSE))
}

pub fn register(b: &mut Builder) {
    // Kernel-side helpers (root module).
    prim!(b, "%goops-class-names", 0, 0, ALLOCATES, |c, a| {
        Ok(o::list(&CLASS_NAMES.iter().map(|n| o::intern(n)).collect::<Vec<_>>()))
    });
    prim!(b, "%goops-set-classes!", 1, 1, 0, |c, a| {
        let v = super::proper_list(a[0], "%goops-set-classes!", 1)?;
        let mut cl = CLASSES.lock().unwrap();
        cl.clear();
        cl.extend(v.into_iter().map(o::root));
        for (i, slot) in CLASS_TAB.iter().enumerate() {
            slot.store(cl.get(i).map_or(FALSE, |r| r.get()).0, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "%set-class-of-slow!", 1, 1, 0, |c, a| {
        *SLOW.lock().unwrap() = Some(o::root(a[0]));
        Ok(UNSPECIFIED)
    });
    prim!(b, "%set-vtable-class!", 2, 2, 0, |c, a| {
        if st::is_vtable(a[0]) {
            o::set(a[0], 1 + I_CLASS_CACHE, a[1]);
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "%set-equal-by-generic!", 1, 1, 0, |c, a| {
        EQUAL_BY_GENERIC.get_or_init(|| o::root(a[0]));
        Ok(UNSPECIFIED)
    });
    prim!(b, "%set-order-by-generic!", 1, 1, 0, |c, a| {
        ORDER_BY_GENERIC.get_or_init(|| o::root(a[0]));
        Ok(UNSPECIFIED)
    });
    // (%equal-parts x y): #t or #f when that is the answer of `equal?`,
    // the pairs (x . y) of parts to compare in order when it depends on
    // them, or the generic to ask.
    prim!(b, "%equal-parts", 2, 2, ALLOCATES, |c, a| {
        let mut parts = Vec::new();
        let r = o::equal_with(a[0], a[1], &mut |x, y| {
            parts.push(o::cons(x, y));
            Ok(true)
        });
        Ok(match r {
            Err(o::NoAnswer::TooDeep) => return Err(Error::stack_overflow()),
            Err(o::NoAnswer::Generic) => EQUAL_GENERIC.get().map_or(FALSE, |g| g.get()),
            Ok(true) if !parts.is_empty() => o::list(&parts),
            Ok(same) => Value::bool(same),
        })
    });
    // (%rvm-class-key x): what the slow path needs to name a class.
    prim!(b, "%rvm-class-key", 1, 1, ALLOCATES, |c, a| {
        let x = a[0];
        if super::ports::is_port(x) {
            let (n, d) = super::ports::class_key(x);
            return Ok(o::list(&[o::intern("port"), o::string(&n), Value::fix(d as i64)]));
        }
        if o::is_struct(x) {
            return Ok(o::list(&[o::intern("struct"), st::vtable_of(x)]));
        }
        if x.is_heap() {
            if let Some(d) = o::desc(o::type_of(x)) {
                return Ok(o::list(&[o::intern("smob"), o::string(d.name)]));
            }
        }
        Ok(FALSE)
    });

    b.begin_extension("scm_init_goops_builtins");
    register_dispatch(b);
    prim!(b, "%class-of", 1, 1, PURE, |c, a| Ok(class_of(a[0])));
    // class-of: the slow cases redirect to Scheme (called as (prim #f x)),
    // which makes the class of a struct type the first time.
    prim!(b, "class-of", 1, 1, ALLOCATES, |c, a| {
        let r = class_of(a[0]);
        if r != FALSE {
            return Ok(r);
        }
        match *SLOW.lock().unwrap() {
            Some(f) => Err(Error::Redirect(f.get(), FALSE)),
            None => Ok(FALSE),
        }
    });
    prim!(b, "%make-vtable-vtable", 1, 1, 0, |c, a| {
        if !o::is_string(a[0]) {
            return Err(Error::wrong_type("make-vtable-vtable", 1, "string", a[0]));
        }
        let layout = st::make_layout(a[0])?;
        let fields = o::symbol_name(layout).unwrap_or("").to_string();
        if !fields.starts_with(st::VTABLE_BASE_LAYOUT) {
            return Err(Error::misc(Some("make-vtable-vtable"), "invalid user fields", vec![a[0]]));
        }
        let vt = st::make_vtable_vtable(&fields);
        let n = fields.len() / 2;
        for i in OFFSET_USER..n {
            if fields.as_bytes()[2 * i] == b'u' {
                o::set(vt, 1 + i, Value::fix(0));
            }
        }
        Ok(vt)
    });
    prim!(b, "%init-layout!", 2, 2, 0, |c, a| {
        let (cls, layout) = (a[0], a[1]);
        if !is_instance(cls) {
            return Err(Error::wrong_type("%init-layout!", 1, "instance", cls));
        }
        if !o::is_string(layout) {
            return Err(Error::wrong_type("%init-layout!", 2, "string", layout));
        }
        o::set(cls, 1 + st::I_LAYOUT, st::make_layout(layout)?);
        st::inherit_vtable_magic(st::vtable_of(cls), cls, "%init-layout!")?;
        let f = st::vtable_flags(cls);
        o::set(cls, 1 + st::I_FLAGS, Value::fix(f | F_GOOPS_CLASS));
        Ok(UNSPECIFIED)
    });
    prim!(b, "instance?", 1, 1, PURE, |c, a| Ok(Value::bool(is_instance(a[0]))));
    prim!(b, "%clear-fields!", 2, 2, 0, |c, a| {
        let s = a[0];
        if !o::is_struct(s) {
            return Err(Error::wrong_type("%clear-fields!", 1, "struct", s));
        }
        for i in 0..st::size(s) {
            if !st::field_unboxed(s, i) {
                o::set(s, 1 + i, a[1]);
            }
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "%modify-instance", 2, 2, 0, |c, a| {
        let (old, new) = (a[0], a[1]);
        if !is_instance(old) {
            return Err(Error::wrong_type("%modify-instance", 1, "instance", old));
        }
        if !is_instance(new) {
            return Err(Error::wrong_type("%modify-instance", 2, "instance", new));
        }
        if st::size(old) != st::size(new) {
            return Err(Error::wrong_type("%modify-instance", 2, "instance", new));
        }
        for i in 0..=st::size(old) {
            let t = o::get(old, i);
            o::set(old, i, o::get(new, i));
            o::set(new, i, t);
        }
        Ok(UNSPECIFIED)
    });
    prim!(b, "generic-capability?", 1, 1, PURE, |c, a| {
        if !o::is_procedure(a[0]) {
            return Err(Error::wrong_type("generic-capability?", 1, "procedure", a[0]));
        }
        Ok(Value::bool(capable(a[0])))
    });
    // (%set-primitive-generic! subr generic trampoline); the checks and
    // the trampoline are Scheme (kernel.scm).
    b.end_extension();
    prim!(b, "%add-generic-capable!", 1, 1, 0, |c, a| {
        EXTRA_CAPABLE.lock().unwrap().push(o::root(a[0]));
        Ok(UNSPECIFIED)
    });
    prim!(b, "%set-primitive-generic!", 3, 3, 0, |c, a| {
        if !capable(a[0]) {
            return Err(Error::wrong_type("set-primitive-generic!", 1, "primitive generic", a[0]));
        }
        // It may now run user code, which `%pure?` has to look at (10.6).
        let bit = prim_name(a[0]).map_or(0, generic_bit);
        EXTENDED[0].fetch_or(bit as u64, std::sync::atomic::Ordering::Relaxed);
        EXTENDED[1].fetch_or((bit >> 64) as u64, std::sync::atomic::Ordering::Relaxed);
        if prim_name(a[0]) == Some("equal?") {
            EQUAL_GENERIC.get_or_init(|| o::root(a[1])).set(a[1]);
        }
        let mut g = GENERICS.lock().unwrap();
        g.retain(|e| e.0 != a[0]);
        g.push((a[0], o::root(a[1]), o::root(a[2])));
        Ok(UNSPECIFIED)
    });
    prim!(b, "%primitive-generic-ref", 1, 1, PURE, |c, a| {
        if !capable(a[0]) {
            return Err(Error::wrong_type("primitive-generic-generic", 1, "primitive generic", a[0]));
        }
        Ok(generic_of(a[0]).map(|g| g.0).unwrap_or(FALSE))
    });
    b.begin_extension("scm_init_goops_builtins");
    for (n, v) in [
        ("vtable-flag-vtable", st::F_VTABLE),
        ("vtable-flag-applicable-vtable", st::F_APPLICABLE_VTABLE),
        ("vtable-flag-setter-vtable", st::F_SETTER_VTABLE),
        ("vtable-flag-validated", st::F_VALIDATED),
        ("vtable-flag-goops-class", F_GOOPS_CLASS),
        ("vtable-flag-goops-slot", F_GOOPS_SLOT),
        ("vtable-flag-goops-static-slot-allocation", F_GOOPS_STATIC),
        ("vtable-flag-goops-indirect", F_GOOPS_INDIRECT),
        ("vtable-flag-goops-needs-migration", F_GOOPS_NEEDS_MIGRATION),
    ] {
        super::define_extension_value("scm_init_goops_builtins", n, Value::fix(v));
    }
    b.end_extension();
}

/// The generic of the primitive named `name`, if one was set.
fn generic_named(name: &str) -> Option<Value> {
    let g = GENERICS.lock().unwrap();
    if g.is_empty() {
        return None;
    }
    g.iter().find(|e| prim_name(e.0) == Some(name)).map(|e| e.1.get())
}

/// An instruction that stands for a primitive raised `e` on operands
/// read with `get`: if its primitive has a generic (as Guile's
/// scm_wta_dispatch), the generic and the arguments to call it with.
pub fn op_generic(i: &crate::code::bytecode::I, e: &Error, get: &dyn Fn(u16) -> Value) -> Option<(Value, Vec<Value>)> {
    use crate::code::bytecode::{CmpI, B2, I, O1, O2, OI};
    let (key, _) = e.to_key_args();
    if o::symbol_name(key).as_deref() != Some("wrong-type-arg") {
        return None;
    }
    let fx = |n: i64| Value::fix(n);
    let (name, args) = match *i {
        I::Add { a, b, .. } => ("+", vec![get(a), get(b)]),
        I::Sub { a, b, .. } => ("-", vec![get(a), get(b)]),
        I::AddImm { a, imm, .. } => ("+", vec![get(a), fx(imm)]),
        I::SubImm { a, imm, .. } => ("-", vec![get(a), fx(imm)]),
        I::Op2 { op: O2::Mul, a, b, .. } => ("*", vec![get(a), get(b)]),
        I::OpI { op: OI::MulImm, a, imm, .. } => ("*", vec![get(a), fx(imm)]),
        I::Op2 { op: O2::Div, a, b, .. } => ("/", vec![get(a), get(b)]),
        I::Op2 { op: O2::Quo, a, b, .. } => ("quotient", vec![get(a), get(b)]),
        I::Op2 { op: O2::Rem, a, b, .. } => ("remainder", vec![get(a), get(b)]),
        I::Op2 { op: O2::Mod, a, b, .. } => ("modulo", vec![get(a), get(b)]),
        I::Op1 { op: O1::Sqrt, a, .. } => ("sqrt", vec![get(a)]),
        I::Op1 { op: O1::Abs, a, .. } => ("abs", vec![get(a)]),
        I::Op1 { op: O1::Inexact, a, .. } => ("exact->inexact", vec![get(a)]),
        I::PrimCall { id, f, nargs, .. } => {
            (super::registry().prims[id as usize].name, (1..=nargs).map(|k| get(f + k)).collect())
        }
        I::BrLt { a, b, .. } => return order_generic(true, get(a), get(b)),
        I::BrNumEq { a, b, .. } => ("=", vec![get(a), get(b)]),
        I::Br2 { op: B2::Le, a, b, .. } => return order_generic(false, get(a), get(b)),
        I::BrCmpI { op, a, imm, .. } => {
            let (x, i) = (get(a), fx(imm as i64));
            match op {
                CmpI::Lt => return order_generic(true, x, i),
                CmpI::Gt => return order_generic(true, i, x),
                CmpI::Le => return order_generic(false, x, i),
                CmpI::Ge => return order_generic(false, i, x),
                CmpI::Eq => ("=", vec![x, i]),
            }
        }
        _ => return None,
    };
    generic_named(name).map(|g| (g, args))
}

/// Finish instruction `i` with the generic's value `v`: the next pc.
pub fn op_generic_resume(i: &crate::code::bytecode::I, pc: usize, v: Value, set: &mut dyn FnMut(u16, Value)) -> usize {
    use crate::code::bytecode::I;
    match *i {
        I::Add { d, .. } | I::Sub { d, .. } | I::AddImm { d, .. } | I::SubImm { d, .. } | I::Op1 { d, .. }
        | I::Op2 { d, .. } | I::OpI { d, .. } | I::PrimCall { d, .. } => {
            set(d, v);
            pc + 1
        }
        I::BrLt { neg, t, .. } | I::BrNumEq { neg, t, .. } | I::Br2 { neg, t, .. } | I::BrCmpI { neg, t, .. } => {
            if (v != FALSE) != neg { t as usize } else { pc + 1 }
        }
        _ => pc + 1,
    }
}

// ---------------------------------------------------------------- dispatch

/// A generic's dispatcher (the `procedure` slot of a `<generic>`, built
/// by our goops.scm). Guile builds a chain of closures, one per entry of
/// the generic's cache, so a call costs one closure per class combination
/// seen. Here the cache is searched natively: linearly up to
/// `LINEAR_MAX` entries, through a hash index beyond.
///
/// A struct with `F_DISPATCH` (not `F_APPLICABLE`): [vtable, miss, table].
/// `miss` is called with the arguments when no entry matches (it
/// memoizes, then calls the generic again). `table` is an immutable
/// vector built from Guile's `effective-methods` alist of (typev . cmethod):
/// #(index width e...) where each entry e is `nargs k method c0 .. c(k-1)`
/// (k = classes of typev before its first #f), newest first; `index` is
/// #f or a vector of entry offsets by hash of `width` classes. Adding an
/// entry stores a new table (one word), so callers on other threads see
/// the old table or the new one, and the dispatcher keeps its identity
/// (call-site caches can key on it).
const LINEAR_MAX: usize = 8;

fn pair_car(p: Value) -> Value {
    o::get(p, 0)
}
fn pair_cdr(p: Value) -> Value {
    o::get(p, 1)
}
/// The vtable of dispatchers (`<generic-dispatcher>`), made on first use.
static DISPATCHER_VTABLE: std::sync::OnceLock<&'static o::Root> = std::sync::OnceLock::new();
const D_MISS: usize = 0;
const D_TABLE: usize = 1;
const T_INDEX: usize = 0;
const T_WIDTH: usize = 1;
const T_ENTRIES: usize = 2;
/// Most arguments a cache entry can key on (beyond: always `miss`).
const MAX_ARGS: usize = 20;

/// Number of classes before the first #f in `typev`.
fn key_width(typev: Value) -> usize {
    (0..o::len_of(typev)).take_while(|&i| o::get(typev, i) != FALSE).count()
}

fn hash_key(nargs: usize, classes: impl Iterator<Item = Value>) -> u64 {
    let mut h = (nargs as u64).wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    for c in classes {
        h = (h ^ (c.0 >> 3)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    h
}

/// The table for `cache`; a hash index when the cache is long and every
/// entry keys on min(nargs, width) classes (one `n-specialized`).
fn make_table(cache: Value) -> R<Value> {
    let mut typevs = Vec::new();
    let mut x = cache;
    while o::is_pair(x) {
        let e = pair_car(x);
        if !(o::is_pair(e) && o::is_vector(pair_car(e)) && o::len_of(pair_car(e)) <= MAX_ARGS) {
            return Err(Error::wrong_type("%make-dispatcher", 1, "list of (typev . method)", cache));
        }
        typevs.push((pair_car(e), pair_cdr(e)));
        x = pair_cdr(x);
    }
    let width = typevs.iter().map(|&(t, _)| key_width(t)).max().unwrap_or(0);
    let mut flat = vec![FALSE, Value::fix(width as i64)];
    let mut offsets = Vec::new();
    for &(t, m) in &typevs {
        offsets.push(flat.len());
        let k = key_width(t);
        flat.extend([Value::fix(o::len_of(t) as i64), Value::fix(k as i64), m]);
        flat.extend((0..k).map(|i| o::get(t, i)));
    }
    let uniform = typevs.iter().all(|&(t, _)| key_width(t) == o::len_of(t).min(width));
    if typevs.len() > LINEAR_MAX && uniform {
        let bits = (2 * typevs.len()).next_power_of_two().trailing_zeros();
        let mut index = vec![FALSE; 1 << bits];
        // Oldest first, so that a newer entry for the same key (the cache
        // lists newest first, and Guile's chain tries newest first) wins.
        for (&(t, _), &off) in typevs.iter().zip(&offsets).rev() {
            let k = key_width(t);
            let h = hash_key(o::len_of(t), (0..k).map(|i| o::get(t, i)));
            let mut s = (h >> (64 - bits)) as usize;
            loop {
                let cur = index[s];
                if cur == FALSE || flat[cur.fix_val() as usize..][..3 + k] == flat[off..][..3 + k] {
                    index[s] = Value::fix(off as i64);
                    break;
                }
                s = (s + 1) & ((1 << bits) - 1);
            }
        }
        flat[T_INDEX] = o::vector(&index);
    }
    Ok(o::vector(&flat))
}

/// Does the entry at `off` match? `classes[..*have]` are the classes of
/// the first arguments, computed on demand.
#[inline]
fn entry_matches(
    table: Value,
    off: usize,
    nargs: usize,
    classes: &mut [Value; MAX_ARGS],
    have: &mut usize,
    arg: &impl Fn(usize) -> Value,
) -> bool {
    if o::get(table, off).fix_val() as usize != nargs {
        return false;
    }
    let k = o::get(table, off + 1).fix_val() as usize;
    for i in 0..k {
        if i == *have {
            classes[i] = class_of(arg(i));
            *have += 1;
        }
        if classes[i] != o::get(table, off + 3 + i) {
            return false;
        }
    }
    true
}

/// What generic `g` (an applicable struct) calls for `nargs` arguments
/// as far as its dispatcher has seen: the dispatcher and, per entry of
/// its table, the method and the classes of the first arguments it is
/// for. None unless `g`'s procedure is a dispatcher whose table is still
/// a list (beyond LINEAR_MAX entries it is hashed: too many to inline).
pub fn cached_methods(g: Value, nargs: usize) -> Option<(Value, Vec<(Value, Vec<Value>)>)> {
    if !(o::is_struct(g) && o::header(g) & o::F_APPLICABLE != 0) {
        return None;
    }
    let d = st::field(g, 0);
    if !(o::is_struct(d) && o::header(d) & o::F_DISPATCH != 0) {
        return None;
    }
    let table = st::field(d, D_TABLE);
    if o::get(table, T_INDEX) != FALSE {
        return None;
    }
    let mut out = Vec::new();
    let mut off = T_ENTRIES;
    while off < o::len_of(table) {
        let k = o::get(table, off + 1).fix_val() as usize;
        if o::get(table, off).fix_val() as usize == nargs {
            out.push((o::get(table, off + 2), (0..k).map(|i| o::get(table, off + 3 + i)).collect()));
        }
        off += 3 + k;
    }
    Some((d, out))
}

/// The table and offset of the entry for these arguments, if any.
#[inline(always)]
fn dispatch_entry(d: Value, nargs: usize, arg: &impl Fn(usize) -> Value) -> Option<(Value, usize)> {
    let table = st::field(d, D_TABLE);
    let index = o::get(table, T_INDEX);
    // Only classes[..have] are read.
    let mut classes = [FALSE; MAX_ARGS];
    let mut have = 0;
    if index == FALSE {
        let len = o::len_of(table);
        let mut off = T_ENTRIES;
        while off < len {
            if entry_matches(table, off, nargs, &mut classes, &mut have, arg) {
                return Some((table, off));
            }
            off += 3 + o::get(table, off + 1).fix_val() as usize;
        }
    } else if nargs <= MAX_ARGS {
        let width = o::get(table, T_WIDTH).fix_val() as usize;
        let k = nargs.min(width);
        for i in 0..k {
            classes[i] = class_of(arg(i));
        }
        have = k;
        let len = o::len_of(index);
        let bits = len.trailing_zeros();
        let mut s = (hash_key(nargs, classes[..k].iter().copied()) >> (64 - bits)) as usize;
        loop {
            let e = o::get(index, s);
            if e == FALSE {
                break;
            }
            let off = e.fix_val() as usize;
            if entry_matches(table, off, nargs, &mut classes, &mut have, arg) {
                return Some((table, off));
            }
            s = (s + 1) & (len - 1);
        }
    }
    None
}

/// What to call for these arguments: the cached method, or `miss`.
#[inline]
pub fn dispatch_target(d: Value, nargs: usize, arg: &impl Fn(usize) -> Value) -> Value {
    match dispatch_entry(d, nargs, arg) {
        Some((table, off)) => o::get(table, off + 2),
        None => st::field(d, D_MISS),
    }
}

// ------------------------------------------------------ call-site caches

/// A JIT call site's cache (stencils.rs, `site_method`): word 0 is an
/// entry #(generic dispatcher row*4), a row being `method class` (#f in
/// rows not used yet), word 1 the number of entries stored (a fixnum).
/// The site calls a row's method when the callee is the entry's generic
/// (an applicable struct), its procedure is still the entry's dispatcher,
/// and the first argument is an instance whose struct vtable is the row's
/// class (a GOOPS class whose instances need no migration: it is their
/// vtable), for generics that dispatch on the first argument only. A row
/// stays right for as long as the dispatcher is the generic's: adding a
/// method makes a new dispatcher. Both words are roots.
pub type SiteCell = [std::sync::atomic::AtomicU64];

const SITE_ROWS: usize = 4;
/// Entries a site may store before it keeps its entry for good (a site
/// that keeps changing generics uses the dispatcher).
const SITE_FILLS: i64 = 8;

/// The entry no generic matches.
fn empty_entry() -> Value {
    static E: std::sync::OnceLock<&'static o::Root> = std::sync::OnceLock::new();
    E.get_or_init(|| o::root(o::vector(&[FALSE; 2 + 2 * SITE_ROWS]))).get()
}

/// A new call-site cache (one per call site the JIT compiles).
pub fn new_site() -> &'static SiteCell {
    o::root_words(&[empty_entry(), Value::fix(0)])
}

/// The JIT's dispatch: as `dispatch_target`, and add the entry found to
/// `site` when the site can check it inline (`g`: the applicable struct
/// whose procedure is `d`, or 0).
#[inline(always)]
pub fn dispatch_site(g: Value, d: Value, nargs: usize, arg: &impl Fn(usize) -> Value, site: &SiteCell) -> Value {
    let Some((table, off)) = dispatch_entry(d, nargs, arg) else {
        return st::field(d, D_MISS);
    };
    if g.0 != 0 && Value(site[1].load(std::sync::atomic::Ordering::Relaxed)).fix_val() < SITE_FILLS {
        refill(g, d, table, off, arg(0), site);
    }
    o::get(table, off + 2)
}

/// Add the dispatcher's entry at `off` of `table` to `site`, if the
/// site can check it inline for a first argument `a`.
#[cold]
#[inline(never)]
fn refill(g: Value, d: Value, table: Value, off: usize, a: Value, site: &SiteCell) {
    use std::sync::atomic::Ordering::{Acquire, Relaxed};
    let m = o::get(table, off + 2);
    let c = o::get(table, off + 3);
    if !(o::get(table, off + 1) == Value::fix(1)
        && o::is_struct(a)
        && st::vtable_of(a) == c
        && st::vtable_flags(c) & F_GOOPS_INDIRECT == 0)
    {
        return;
    }
    let old = Value(site[0].load(Acquire));
    let mut e: Vec<Value> = if o::get(old, 0) == g && o::get(old, 1) == d {
        (0..o::len_of(old)).map(|i| o::get(old, i)).collect()
    } else {
        let mut e = vec![g, d];
        e.resize(2 + 2 * SITE_ROWS, FALSE);
        e
    };
    let Some(row) = (0..SITE_ROWS).find(|r| e[2 + 2 * r] == FALSE) else {
        // Megamorphic: straight to the dispatcher from now on.
        site[1].store(Value::fix(SITE_FILLS).0, Relaxed);
        o::set_root_word(&site[0], empty_entry());
        return;
    };
    e[2 + 2 * row] = m;
    e[3 + 2 * row] = c;
    let e = o::vector(&e);
    let fills = Value(site[1].load(Relaxed)).fix_val();
    site[1].store(Value::fix(fills + 1).0, Relaxed);
    o::set_root_word(&site[0], e);
}

pub fn register_dispatch(b: &mut Builder) {
    // (%make-dispatcher cache miss)
    prim!(b, "%make-dispatcher", 2, 2, ALLOCATES, |c, a| {
        let vt = DISPATCHER_VTABLE
            .get_or_init(|| {
                let layout = o::intern(&format!("{}pwpw", st::VTABLE_BASE_LAYOUT));
                let vt = st::make_structv(st::standard_vtable(), &[layout], "%make-dispatcher").unwrap();
                o::set(vt, 1 + st::I_NAME, o::intern("<generic-dispatcher>"));
                o::root(vt)
            })
            .get();
        let d = o::new_obj(o::T_STRUCT, o::F_DISPATCH, 3);
        o::init(d, 0, vt);
        o::init(d, 1 + D_MISS, a[1]);
        o::init(d, 1 + D_TABLE, make_table(a[0])?);
        Ok(d)
    });
    prim!(b, "%dispatcher?", 1, 1, PURE, |c, a| {
        Ok(Value::bool(o::is(a[0], o::T_STRUCT) && o::header(a[0]) & o::F_DISPATCH != 0))
    });
    // (%dispatcher-set-cache! d cache): the generic's cache grew.
    prim!(b, "%dispatcher-set-cache!", 2, 2, 0, |c, a| {
        if !(o::is(a[0], o::T_STRUCT) && o::header(a[0]) & o::F_DISPATCH != 0) {
            return Err(Error::wrong_type("%dispatcher-set-cache!", 1, "dispatcher", a[0]));
        }
        o::set(a[0], 1 + D_TABLE, make_table(a[1])?);
        Ok(UNSPECIFIED)
    });
}
