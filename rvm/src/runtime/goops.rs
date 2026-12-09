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
use std::sync::Mutex;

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

/// Guile's primitive generics (SCM_GPROC / SCM_PRIMITIVE_GENERIC).
const GENERIC_CAPABLE: &[&str] = &[
    "equal?", "setter", "write", "display", "exact?", "inexact?", "odd?", "even?", "finite?", "inf?", "nan?",
    "abs", "quotient", "remainder", "modulo", "floor-quotient", "floor-remainder", "floor/", "ceiling-quotient",
    "ceiling-remainder", "ceiling/", "truncate-quotient", "truncate-remainder", "truncate/", "centered-quotient",
    "centered-remainder", "centered/", "round-quotient", "round-remainder", "round/", "gcd", "lcm", "=", "<", ">",
    "<=", ">=", "zero?", "positive?", "negative?", "max", "min", "+", "-", "*", "/", "truncate", "round", "floor",
    "ceiling", "expt", "sin", "cos", "tan", "sinh", "cosh", "tanh", "asin", "acos", "atan", "asinh", "acosh",
    "atanh", "real-part", "imag-part", "numerator", "denominator", "magnitude", "angle", "exact->inexact",
    "inexact->exact", "log", "log10", "exp", "sqrt",
];

/// Primitive object -> (generic, trampoline). The trampoline takes the
/// primitive first (Error::Redirect's convention) and calls the generic.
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

/// After a primitive call through the general call path: a primitive
/// generic whose arguments it cannot handle dispatches to its generic.
#[inline]
pub fn after_prim(p: Value, args: &[Value], r: R<Value>) -> R<Value> {
    match &r {
        Ok(v) if *v == FALSE && args.len() == 2 && is_instance(args[0]) && is_instance(args[1]) => {
            // equal? on two GOOPS instances goes to the generic.
            match generic_of(p) {
                Some((_, t)) if prim_name(p) == Some("equal?") => Err(Error::Redirect(t)),
                _ => r,
            }
        }
        Ok(_) => {
            if !args.is_empty() && is_instance(args[0]) && matches!(prim_name(p), Some("write" | "display")) {
                // Handled before the call (below); never reached.
            }
            r
        }
        Err(Error::Throw { key: "wrong-type-arg", .. }) => match generic_of(p) {
            Some((_, t)) => Err(Error::Redirect(t)),
            None => r,
        },
        _ => r,
    }
}

/// Before a primitive call: write and display of a GOOPS instance go to
/// the generic (print.c).
#[inline]
pub fn before_prim(p: Value, args: &[Value]) -> Option<Value> {
    if args.is_empty() || !is_instance(args[0]) {
        return None;
    }
    match prim_name(p) {
        Some("write" | "display") => generic_of(p).map(|(_, t)| t),
        _ => None,
    }
}

static SLOW: Mutex<Option<&'static o::Root>> = Mutex::new(None);

static CLASSES: Mutex<Vec<&'static o::Root>> = Mutex::new(Vec::new());

fn class(i: usize) -> Value {
    CLASSES.lock().unwrap().get(i).map(|r| r.get()).unwrap_or(FALSE)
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

pub fn class_of(x: Value) -> Value {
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

/// Set once any primitive generic has methods.
pub static EXTENDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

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
    prim!(b, "%class-of", 1, 1, PURE, |c, a| Ok(class_of(a[0])));
    // class-of: the slow cases redirect to Scheme (called as (prim x)).
    prim!(b, "class-of", 1, 1, 0, |c, a| {
        let r = class_of(a[0]);
        if r != FALSE {
            return Ok(r);
        }
        match *SLOW.lock().unwrap() {
            Some(f) => Err(Error::Redirect(f.get())),
            None => Ok(FALSE),
        }
    });
    prim!(b, "%make-vtable-vtable", 1, 1, ALLOCATES, |c, a| {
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
        // A primitive may now run user code: no function that calls one
        // can be assumed pure any more (10.6).
        EXTENDED.store(true, std::sync::atomic::Ordering::Relaxed);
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

/// An inline arithmetic or comparison instruction raised `e` on operands
/// read with `get`: if its primitive has a generic (as Guile's
/// scm_wta_dispatch), the generic and the arguments to call it with.
pub fn op_generic(i: &crate::code::bytecode::I, e: &Error, get: &dyn Fn(u16) -> Value) -> Option<(Value, Vec<Value>)> {
    use crate::code::bytecode::{CmpI, B2, I, O2, OI};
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
        I::BrLt { a, b, .. } => ("<", vec![get(a), get(b)]),
        I::BrNumEq { a, b, .. } => ("=", vec![get(a), get(b)]),
        I::Br2 { op: B2::Le, a, b, .. } => ("<=", vec![get(a), get(b)]),
        I::BrCmpI { op, a, imm, .. } => {
            let n = match op {
                CmpI::Lt => "<",
                CmpI::Gt => ">",
                CmpI::Le => "<=",
                CmpI::Ge => ">=",
                CmpI::Eq => "=",
            };
            (n, vec![get(a), fx(imm as i64)])
        }
        _ => return None,
    };
    generic_named(name).map(|g| (g, args))
}

/// Finish instruction `i` with the generic's value `v`: the next pc.
pub fn op_generic_resume(i: &crate::code::bytecode::I, pc: usize, v: Value, set: &mut dyn FnMut(u16, Value)) -> usize {
    use crate::code::bytecode::I;
    match *i {
        I::Add { d, .. } | I::Sub { d, .. } | I::AddImm { d, .. } | I::SubImm { d, .. } | I::Op2 { d, .. } | I::OpI { d, .. } => {
            set(d, v);
            pc + 1
        }
        I::BrLt { neg, t, .. } | I::BrNumEq { neg, t, .. } | I::Br2 { neg, t, .. } | I::BrCmpI { neg, t, .. } => {
            if (v != FALSE) != neg { t as usize } else { pc + 1 }
        }
        _ => pc + 1,
    }
}
