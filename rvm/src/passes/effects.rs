//! What a function does besides computing its result (section 10.6).
//!
//! `%pure?` answers whether calling a procedure now has no effect: it
//! writes nothing that existed before the call, does no I/O, captures or
//! changes no control or dynamic state, and calls nothing unknown. Raising
//! an error, reading mutable memory and running forever are allowed.
//!
//! Two halves:
//! - `analyze` runs when a unit is compiled. It scans each function's CPS
//!   (before the top-level references are lowered) and records what does
//!   not depend on the callers or on the state of the program: its own
//!   effects, the objects it writes to and the calls it makes, both as
//!   abstract values (`Abs`): a parameter, a captured variable, a
//!   top-level binding, a closure made here, a fresh object, what another
//!   call returns. And, as such values, what it returns itself.
//! - `effect_of` runs when someone asks. It walks the calls from the
//!   procedure, with parameters, captured variables and top-level bindings
//!   standing for what they hold at that moment. Nothing is remembered
//!   between questions, so no redefinition can leave a stale answer.
//!
//! Whatever is not listed as harmless counts as an effect: an unknown
//! operation, a primitive without `PURE` or `ALLOCATES`, a value the
//! analysis cannot follow.
//!
//! The same walk tells whether a pure procedure's answer depends on its
//! arguments alone. What else it can see comes from its captured
//! variables, top-level bindings and primitives that read the state, so
//! each of them must hold, or be, something that never changes.

use crate::ir::cps::*;
use crate::ir::sexp::{NIL as EMPTY, Sexp};
use crate::object::{self as o, Value};
use crate::passes::captures::{self, Capture, Captures};
use crate::passes::toplevel::{box_key, key_text};
use crate::runtime::{self, goops};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use std::rc::Rc;

/// An abstract value of a function's CPS. `F` names a function: its CPS
/// label, or its code id once the unit is installed.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Abs {
    Unknown,
    /// Not found yet (while `Unit::solve` runs).
    Unset,
    /// Not a procedure, and not known to be this call's own object.
    Data,
    /// `#f`.
    False,
    Int(i32),
    Char(char),
    /// An object this call allocated.
    Fresh,
    /// A list whose every pair this call allocated.
    FreshList,
    Nil,
    /// The rest list, which is `Nil` or a `FreshList`: `Unit::clauses`
    /// says which.
    Rest,
    /// The variable of the top-level binding `Summary::tops[i]`.
    Box(u32),
    Prim(&'static str),
    /// The code pointer of a closure being made.
    Code(u32),
    /// The value of the top-level binding `Summary::tops[i]`.
    Top(u32),
    Param(u32),
    /// An optional parameter: the argument, or else its default.
    Optional(u32, Box<Abs>),
    /// The closure itself, or what a known function gets in its place: its
    /// one captured variable, or a pair or vector of them.
    Myself,
    /// Captured variable `i` of `Myself`.
    Slot(u32),
    /// A closure of a function (or the pair or vector of captured
    /// variables of a known one) with its captured variables.
    Made(Option<u32>, Vec<Abs>),
    /// One of several, on different paths.
    Either(Vec<Abs>),
    /// What a call returns.
    Returned(Box<Abs>, Vec<Abs>),
    /// What a call of a known function returns, with its `Myself`.
    ReturnedK(u32, Box<Abs>, Vec<Abs>),
    /// What a place in an object holds.
    Held(Box<Abs>, Place),
    /// It, or anything that it holds, at any depth: what a loop over it
    /// comes by.
    Within(Box<Abs>),
}

/// A place in an object.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Place {
    /// Of a pair.
    Car,
    Cdr,
    /// Of a variable box.
    Box,
    Vector(u32),
    Struct(u32),
    /// Any but the ones of a pair: an index that is not known, a key.
    Some,
}

/// How deep values nest; what is deeper in one is `Unknown`. (A function
/// that wraps its argument in a closure and calls itself makes ever deeper
/// ones.)
const MAX_DEPTH: usize = 4;
/// How many values one is made of; the deepest of more are `Unknown`.
const MAX_SIZE: usize = 24;
/// How many values one variable tells apart before it is `Unknown`.
const MAX_EITHER: usize = 3;
/// How many values a clause returns before they are `Unknown`.
const MAX_RETURNS: usize = 6;

impl Abs {
    /// The values it is made of.
    fn parts(&self) -> impl Iterator<Item = &Abs> {
        let (one, more): (Option<&Abs>, &[Abs]) = match self {
            Abs::Made(_, slots) | Abs::Either(slots) => (None, slots),
            Abs::Returned(p, args) | Abs::ReturnedK(_, p, args) => (Some(p), args),
            Abs::Held(x, _) | Abs::Optional(_, x) | Abs::Within(x) => (Some(x), &[]),
            _ => (None, &[]),
        };
        one.into_iter().chain(more)
    }

    /// Whether `f` holds for this value and everything in it.
    pub fn all(&self, f: &dyn Fn(&Abs) -> bool) -> bool {
        f(self) && self.parts().all(|x| x.all(f))
    }

    fn for_each_box(&self, f: &mut dyn FnMut(u32)) {
        match self {
            Abs::Box(i) => f(*i),
            Abs::Either(xs) => xs.iter().for_each(|x| x.for_each_box(f)),
            _ => {}
        }
    }

    /// (`Within` does not count: what is held too deep becomes one.)
    fn depth(&self) -> usize {
        match self {
            Abs::Within(x) => x.depth(),
            _ => self.parts().map(|x| 1 + x.depth()).max().unwrap_or(0),
        }
    }

    /// What it was found in.
    fn origin(&self) -> &Abs {
        match self {
            Abs::Held(x, _) | Abs::Within(x) => x.origin(),
            x => x,
        }
    }

    fn size(&self) -> usize {
        1 + self.parts().map(Abs::size).sum::<usize>()
    }

    /// It, but with `Unknown` for what is made of others below `depth`.
    fn cut(&mut self, depth: usize) {
        match self {
            Abs::Made(_, xs) | Abs::Either(xs) if depth > 0 => xs.iter_mut().for_each(|x| x.cut(depth - 1)),
            Abs::Returned(p, xs) | Abs::ReturnedK(_, p, xs) if depth > 0 => {
                p.cut(depth - 1);
                xs.iter_mut().for_each(|x| x.cut(depth - 1));
            }
            Abs::Held(x, _) | Abs::Optional(_, x) if depth > 0 => x.cut(depth - 1),
            Abs::Held(..) if self.origin().depth() == 0 => *self = Abs::Within(Box::new(self.origin().clone())),
            _ if self.depth() > 0 => *self = Abs::Unknown,
            _ => {}
        }
    }

    /// It, as far as the limits allow.
    fn limited(mut self) -> Abs {
        let mut depth = MAX_DEPTH;
        if self.depth() > depth {
            self.cut(depth);
        }
        while self.size() > MAX_SIZE {
            depth -= 1;
            self.cut(depth);
        }
        self
    }

    /// It may be a number that a question knows.
    fn is_number(&self) -> bool {
        matches!(self, Abs::Int(_) | Abs::Top(_) | Abs::Returned(..))
    }

    /// Every pair of it, if any, is this call's own.
    fn is_list(&self) -> bool {
        matches!(self, Abs::FreshList | Abs::Nil | Abs::Rest)
    }

    fn for_each(&mut self, f: &dyn Fn(&mut Abs)) {
        f(self);
        match self {
            Abs::Made(_, slots) | Abs::Either(slots) => slots.iter_mut().for_each(|x| x.for_each(f)),
            Abs::Returned(p, args) | Abs::ReturnedK(_, p, args) => {
                p.for_each(f);
                args.iter_mut().for_each(|x| x.for_each(f));
            }
            Abs::Held(x, _) | Abs::Optional(_, x) | Abs::Within(x) => x.for_each(f),
            _ => {}
        }
    }

    /// What place `p` of it holds.
    fn held(self, p: Place) -> Abs {
        match self {
            // Every pair of a list of this call's own is.
            Abs::FreshList | Abs::Nil | Abs::Rest if p == Place::Cdr => Abs::FreshList,
            Abs::Either(xs) => xs.into_iter().map(|x| x.held(p)).fold(None, |a, x| Some(join(a, x))).unwrap(),
            Abs::Held(ref x, _) if matches!(**x, Abs::Within(_)) => Abs::Held(x.clone(), p),
            Abs::Box(i) if p == Place::Box => Abs::Top(i),
            // (It raises.)
            Abs::False | Abs::Int(_) | Abs::Char(_) => Abs::Data,
            Abs::Made(None, _) | Abs::Param(_) | Abs::Optional(..) | Abs::Myself | Abs::Slot(_) | Abs::Top(_) | Abs::Returned(..)
            | Abs::ReturnedK(..) | Abs::Held(..) | Abs::Within(_) => Abs::Held(Box::new(self), p),
            _ => Abs::Unknown,
        }
    }

    /// What calling it with `args` returns.
    fn returned(self, args: Vec<Abs>) -> Abs {
        match self {
            Abs::Prim(n) if COMPUTED.contains(&n) || found_in(n).is_some() => Abs::Returned(Box::new(self), args),
            // (Some of these names are the kernel's Scheme procedures.)
            Abs::Prim(n) if runtime::registry().by_name.contains_key(n) => fresh_result(n),
            Abs::Unknown | Abs::Code(_) | Abs::Fresh => Abs::Unknown,
            _ => Abs::Returned(Box::new(self), args),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Act {
    /// A store into the object, by the named operation.
    Write(&'static str, Abs),
    /// `set-cdr!` of the object to the value.
    SetCdr(Abs, Abs),
    Call(Abs, Vec<Abs>),
    /// A call of a known function, with its `Myself`.
    CallK(u32, Abs, Vec<Abs>),
}

impl Act {
    /// Apply `f` to every value in it.
    fn for_each(&mut self, f: &dyn Fn(&mut Abs)) {
        match self {
            Act::Write(_, a) => a.for_each(f),
            Act::SetCdr(a, b) => {
                a.for_each(f);
                b.for_each(f);
            }
            Act::Call(p, args) | Act::CallK(_, p, args) => {
                p.for_each(f);
                args.iter_mut().for_each(|a| a.for_each(f));
            }
        }
    }

    /// Whether `f` holds for every value in it and all they are made of.
    pub fn all(&self, f: &dyn Fn(&Abs) -> bool) -> bool {
        match self {
            Act::Write(_, a) => a.all(f),
            Act::SetCdr(a, b) => a.all(f) && b.all(f),
            Act::Call(p, args) | Act::CallK(_, p, args) => p.all(f) && args.iter().all(|x| x.all(f)),
        }
    }
}

/// Arguments that decide tests on a parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `#f`.
    False,
    Procedure,
    /// An object of its own: no constant.
    Object,
    /// The empty list.
    Nil,
    /// Any argument (for an optional parameter).
    Given,
    Char,
}

/// The effects of one clause of a function. A clause with a rest list is
/// two: with an empty list, then with any. One that tests whether a
/// parameter is a constant, a string or a character has others before it,
/// for when it is of a `Kind`.
#[derive(Clone, Debug, Default)]
pub struct Clause {
    pub req: u32,
    pub opt: u32,
    pub rest: bool,
    pub kw: bool,
    /// It is only for calls where this parameter is such an argument.
    pub when: Option<(Kind, u32)>,
    /// An operation that is an effect wherever it runs.
    pub local: Option<&'static str>,
    /// Primitive generics it uses (bits of `goops::GENERIC_CAPABLE`).
    pub generics: u128,
    pub acts: Vec<Act>,
    /// Its (first) return value is one of these; none: it never returns.
    pub returns: Vec<Abs>,
}

impl Clause {
    fn for_each(&mut self, f: &dyn Fn(&mut Abs)) {
        self.acts.iter_mut().for_each(|a| a.for_each(f));
        self.returns.iter_mut().for_each(|a| a.for_each(f));
    }
}

/// Where the module of a top-level reference comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum Scope {
    /// The cache cell that holds it (its key, then the cell).
    Cell(String),
    /// A module by name, or its public interface.
    Named(Vec<String>, bool),
}

/// A top-level reference: the key of its cache cell, the module, the name.
#[derive(Clone, Debug, PartialEq)]
pub struct Top {
    pub key: String,
    pub scope: Scope,
    pub name: String,
}

#[derive(Clone, Debug, Default)]
pub struct Summary {
    pub clauses: Vec<Clause>,
    pub tops: Vec<Top>,
    /// What its closures' slots hold, where not a variable's value.
    pub captures: Vec<(u32, Capture)>,
}

impl Summary {
    /// A function nothing is known about.
    pub fn unknown() -> Summary {
        let clause = Clause { rest: true, local: Some(UNKNOWN), returns: vec![Abs::Unknown], ..Clause::default() };
        Summary { clauses: vec![clause], ..Summary::default() }
    }
    /// Rename the functions it mentions.
    pub fn map_functions(&mut self, f: &dyn Fn(u32) -> u32) {
        for c in &mut self.clauses {
            c.for_each(&|a| {
                if let Abs::Code(l) | Abs::Made(Some(l), _) | Abs::ReturnedK(l, ..) = a {
                    *l = f(*l);
                }
            });
            for act in &mut c.acts {
                if let Act::CallK(l, ..) = act {
                    *l = f(*l);
                }
            }
        }
    }
}

// ----------------------------------------------------- what operations do

/// Whether a primitive with these flags has an effect. No flag: it may
/// have any.
fn has_effect(flags: u8) -> bool {
    flags & (runtime::PURE | runtime::ALLOCATES) == 0 || flags & (runtime::BLOCKS | runtime::CONTROL) != 0
}

/// What stops a proof at a call of something the analysis cannot see.
const UNKNOWN: &str = "unknown procedure";
/// And at a call of what the caller gives.
const GIVEN: &str = "a procedure it is given";

/// Primitives that only write to one of their arguments: its index, and
/// whether they write to every pair of it (else to the object alone).
fn written_argument(name: &str) -> Option<(usize, bool)> {
    Some(match name {
        "vector-set!" | "vector-fill!" | "string-set!" | "string-fill!" | "set-car!" | "struct-set!" | "list->char-set!"
        | "bytevector-u8-set!" | "bytevector-s8-set!" | "bytevector-uint-set!" | "bytevector-sint-set!"
        | "bytevector-fill!" | "bitvector-set-bit!" | "bitvector-clear-bit!" | "bitvector-set-all-bits!"
        | "bitvector-clear-all-bits!" | "hashq-set!" | "hashv-set!" | "hash-set!" | "hashq-remove!" | "hashv-remove!"
        | "hash-remove!" | "hash-clear!" | "atomic-box-set!" | "atomic-box-swap!" | "vector-copy!" | "string-copy!" => (0, false),
        "bytevector-copy!" => (2, false),
        "vector-move-left!" | "vector-move-right!" => (3, false),
        // Output, which is a write to the port (one that is this call's
        // own keeps it in memory: `fresh_result`).
        "newline" | "put-char" | "put-string" | "close-port" | "close-output-port" | "set-port-encoding!"
        | "set-port-conversion-strategy!" => (0, false),
        "write-char" | "%print-simple" | "%print-simple-force" | "%put-string" => (1, false),
        "put-u8" | "put-bytevector" | "%bytevector-output-port-extract!" => (0, false),
        // Input moves the port on, in the same way.
        "read-char" | "peek-char" | "%rvm-read-line" | "get-u8" | "lookahead-u8" | "get-bytevector-n"
        | "get-bytevector-some" | "close-input-port" => (0, false),
        "unread-char" | "unread-string" => (1, false),
        "reverse!" => (0, true),
        _ => return None,
    })
}

/// What a primitive returns, where that is this call's own object.
fn fresh_result(name: &str) -> Abs {
    match name {
        "make-vector" | "vector" | "vector-copy" | "list->vector" | "make-string" | "string" | "string-copy" | "list->string"
        | "string-append" | "make-bytevector" | "bytevector-copy" | "make-hash-table" | "make-atomic-box" | "make-bitvector"
        | "open-output-string" | "open-input-string" | "open-bytevector-input-port" | "%open-bytevector-output-port" => Abs::Fresh,
        "make-prompt-tag" | "list" | "reverse" | "reverse!" | "list-copy" | "vector->list" | "string->list" | "make-list" => Abs::FreshList,
        _ => Abs::Unknown,
    }
}

/// Primitives whose result a question works out (`Walk::result`).
const COMPUTED: &[&str] = &["values", "apply", "throw", "struct-ref", "+", "%printer-of", "%port-or-current"];

/// Primitives that find something in an argument: its index, where in it or
/// in what it holds, and the argument they return if they find nothing.
fn found_in(name: &str) -> Option<(usize, Option<Place>, usize)> {
    const FALSE: usize = usize::MAX;
    Some(match name {
        "vector-ref" | "struct-ref" => (0, Some(Place::Some), FALSE),
        "hashq-ref" | "hashv-ref" | "hash-ref" => (0, Some(Place::Some), 2),
        "assq" | "assv" | "assoc" => (1, Some(Place::Car), FALSE),
        "assq-ref" | "assv-ref" | "assoc-ref" => (0, Some(Place::Cdr), FALSE),
        "list-ref" => (0, Some(Place::Car), FALSE),
        "list-tail" | "last-pair" => (0, None, FALSE),
        "memq" | "memv" | "member" => (1, None, FALSE),
        _ => return None,
    })
}

/// Primitives without effects whose answer is not made of their arguments
/// and what these hold: they read the state of the program, the thread or
/// the process, or where objects are in memory.
const STATEFUL: &[&str] = &[
    // The dynamic state.
    "fluid-ref", "fluid-bound?", "current-module", "current-dynamic-state", "current-input-port", "current-output-port",
    "current-error-port", "current-warning-port", "current-load-port", "%rvm-current-input-port",
    "%rvm-current-output-port", "%rvm-current-error-port", "%port-or-current",
    // The locale.
    "char-locale-ci<?", "char-locale-ci=?", "char-locale-ci>?", "char-locale-downcase", "char-locale-titlecase",
    "char-locale-upcase", "char-locale<?", "char-locale>?", "string-locale-ci<?", "string-locale-ci=?",
    "string-locale-ci>?", "string-locale-downcase", "string-locale-titlecase", "string-locale-upcase", "string-locale<?",
    "string-locale>?", "%locale-string->inexact", "%locale-string->integer", "%rvm-locale-encoding", "nl-langinfo",
    "strerror", "gai-strerror", "strftime", "strptime",
    // Where objects are (so also the order of a table's entries), and what
    // the collector clears.
    "hashq", "hashv", "%hash-handles", "scm->pointer", "make-weak-key-hash-table",
    "make-weak-value-hash-table", "make-doubly-weak-hash-table", "make-weak-vector", "weak-vector",
    "list->weak-vector", "weak-vector-ref",
    // The process.
    "getenv",
    // Memory outside the heap.
    "dereference-pointer", "pointer->string", "%pointer->bytevector",
    // What the runtime keeps about modules and itself.
    "source-properties", "source-property", "generic-capability?", "%primitive-generic-ref", "%extension-bindings",
    "%get-pre-modules-obarray", "%goops-class-names", "%module-system-booted?", "%stack-frames", "%frame-continuation",
    "%frame-data", "%frame-live-slots", "%rvm-live-file", "%task-workers", "current-processor-count", "%pure?",
    "%effect-of", "syntax-session-id",
];

/// `name` for good: a primitive's own, or one of the few others (what the
/// kernel's Scheme defines under a primitive's name).
pub fn static_name(name: &str) -> &'static str {
    static OTHERS: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    if let Some((n, _)) = runtime::registry().by_name.get_key_value(name) {
        return n;
    }
    let mut others = OTHERS.lock().unwrap();
    if let Some(n) = others.iter().find(|n| **n == name) {
        return n;
    }
    let n: &'static str = Box::leak(name.into());
    others.push(n);
    n
}

/// Primcalls that write to their first argument.
const STORES: &[&str] = &[
    "set-car!", "box-set!", "vector-set!", "vector-set!/immediate", "struct-set!", "struct-set!/immediate", "string-set!",
    "u8-set!", "s8-set!", "u16-set!", "s16-set!", "u32-set!", "s32-set!", "u64-set!", "s64-set!", "f32-set!", "f64-set!",
];

/// Primcalls with no effect: allocation, initialization, reads and
/// arithmetic. The others are primitives by name, or count as effects.
const HARMLESS: &[&str] = &[
    "make-closure", "closure-ref", "closure-set!", "vector-init!", "struct-init!", "cache-ref", "cache-set!",
    "cache-current-module!", "cached-toplevel-box", "cached-module-box", "lookup-bound-public", "lookup-bound-private",
    "current-module",
    "allocate-vector", "allocate-vector/immediate", "allocate-struct", "make-vector", "make-vector/immediate", "box",
    "cons", "car", "cdr", "box-ref", "vector-length", "vector-ref", "vector-ref/immediate", "string-length", "string-ref",
    "string-utf8-length", "struct-vtable", "struct-ref", "struct-ref/immediate", "fluid-ref", "symbol-hash",
    "bv-length", "bv-contents", "u8-ref", "s8-ref", "u16-ref", "s16-ref", "u32-ref", "s32-ref", "u64-ref", "s64-ref",
    "f32-ref", "f64-ref", "pointer-ref/immediate", "load-u64", "load-s64", "load-f64", "load-const/unlikely",
    "char->integer", "integer->char", "add", "sub", "neg", "add/immediate", "sub/immediate", "mul", "mul/immediate",
    "div", "quo", "rem", "mod", "sqrt", "abs", "inexact", "floor", "ceiling", "logand", "logand/immediate", "logior",
    "logxor", "logsub", "lognot", "logbit?", "logtest", "lsh", "rsh", "lsh/immediate", "rsh/immediate", "scm->f64",
    "f64->scm", "scm->u64", "scm->u64/truncate", "scm->s64", "u64->scm", "u64->scm/unlikely", "s64->scm",
    "s64->scm/unlikely", "untag-fixnum", "tag-fixnum", "tag-fixnum/unlikely", "untag-char", "tag-char", "u64->s64",
    "s64->u64", "assume-u64", "assume-s64", "s64->f64", "u64->f64", "fadd", "fsub", "fmul", "fdiv", "fadd/immediate",
    "fsub/immediate", "fmul/immediate", "slsh", "slsh/immediate", "fsqrt", "fabs", "fneg", "ffloor", "fceiling", "fsin",
    "fcos", "ftan", "fasin", "facos", "fatan", "fatan2", "uadd", "usub", "umul", "sadd", "ssub", "smul", "uadd/immediate",
    "usub/immediate", "umul/immediate", "sadd/immediate", "ssub/immediate", "smul/immediate", "ulogand",
    "ulogand/immediate", "ulogior", "ulogxor", "ulogsub", "ursh", "ulsh", "srsh", "ursh/immediate", "ulsh/immediate",
    "srsh/immediate", "wind", "unwind", "push-fluid", "pop-fluid",
];

/// Primcalls that change the dynamic state or capture control. (A prompt,
/// `wind`, `push-fluid` and what ends their extent do neither, once the call
/// is over: compiled code pairs them. The unwinders that a jump runs are
/// also called where nothing jumps, by `dynamic-wind`.)
const CONTROL_OPS: &[&str] =
    &["push-dynamic-state", "pop-dynamic-state", "fluid-set!", "call-with-current-continuation", "call/cc"];

/// The primitive generics behind an operation, a bit each: GOOPS methods
/// can extend them, and then it may run user code.
fn generic_bits(op: &str) -> u128 {
    let name = match op {
        // See `goops::order_generic`.
        "<" => return goops::generic_bit("<") | goops::generic_bit(">"),
        "<=" => return ["<", ">", "<=", ">="].into_iter().map(goops::generic_bit).sum(),
        "add" | "add/immediate" => "+",
        "sub" | "sub/immediate" | "neg" => "-",
        "mul" | "mul/immediate" => "*",
        "div" => "/",
        "quo" => "quotient",
        "rem" => "remainder",
        "mod" => "modulo",
        "inexact" | "scm->f64" => "exact->inexact",
        "heap-numbers-equal?" => "=",
        // These compare with `equal?`.
        "member"
        | "assoc"
        | "sloppy-assoc"
        | "assoc-ref"
        | "delete"
        | "hash-ref"
        | "hash-set!"
        | "hash-remove!"
        | "hash-get-handle"
        | "hash-create-handle!"
        | "array-equal?" => "equal?",
        n => n,
    };
    goops::generic_bit(name)
}

// ------------------------------------------------------- compile time half

/// Where a variable gets its value.
enum Def<'a> {
    /// An expression in this function.
    Exp(Label, &'a Exp),
    Var(Var),
    Is(Abs),
    /// The optional parameter if there is an argument, or else the other.
    Default(Var, Box<Def<'a>>),
}

struct Unit<'a> {
    prog: &'a Program,
    defs: HashMap<Var, Vec<Def<'a>>>,
    /// Values stored into the slots of a closure, pair or vector by name:
    /// (slot, value).
    stores: HashMap<Var, Vec<(u32, Var)>>,
    /// Variables used other than as a store's target or as the `Myself` of
    /// a known call. A pair or vector outside this set is closure
    /// conversion's, not the program's.
    escapes: HashSet<Var>,
    /// Each variable's abstract value; absent: none found yet.
    vals: HashMap<Var, Abs>,
    /// The top-level references of each function.
    tops: HashMap<Label, Vec<Top>>,
    captures: Captures<'a>,
}

/// The least value above both.
fn join(a: Option<Abs>, b: Abs) -> Abs {
    match (a, b) {
        (None | Some(Abs::Unset), b) => b,
        (Some(a), Abs::Unset) => a,
        (Some(a), b) if a == b => a,
        (Some(a), b) if a.is_list() && b.is_list() => Abs::FreshList,
        (Some(a), b) if (a == Abs::Fresh || a.is_list()) && (b == Abs::Fresh || b.is_list()) => Abs::Fresh,
        (Some(Abs::Made(f, xs)), Abs::Made(g, ys)) if f == g && xs.len() == ys.len() => Abs::Made(f, join_all(xs, ys)),
        (Some(Abs::Returned(p, xs)), Abs::Returned(q, ys)) if p == q && xs.len() == ys.len() => {
            Abs::Returned(p, join_all(xs, ys))
        }
        (Some(Abs::ReturnedK(f, p, xs)), Abs::ReturnedK(g, q, ys)) if f == g && xs.len() == ys.len() => {
            Abs::ReturnedK(f, Box::new(join(Some(*p), *q)), join_all(xs, ys))
        }
        (Some(Abs::Optional(i, x)), Abs::Optional(j, y)) if i == j => Abs::Optional(i, Box::new(join(Some(*x), *y))),
        (Some(Abs::Data | Abs::False | Abs::Int(_) | Abs::Char(_)), Abs::Data | Abs::False | Abs::Int(_) | Abs::Char(_)) => {
            Abs::Data
        }
        (Some(Abs::Unknown), _) | (_, Abs::Unknown) => Abs::Unknown,
        (Some(a), Abs::Either(bs)) => bs.into_iter().fold(a, |a, b| join(Some(a), b)),
        (Some(Abs::Either(mut all)), b) => {
            for x in &mut all {
                match join(Some(x.clone()), b.clone()) {
                    Abs::Either(_) => {}
                    Abs::Unknown => return Abs::Unknown,
                    joined => {
                        *x = joined;
                        return Abs::Either(all);
                    }
                }
            }
            all.push(b);
            if all.len() > MAX_EITHER {
                all = gathered(all);
            }
            match all.len() {
                1 => all.pop().unwrap(),
                n if n > MAX_EITHER => Abs::Unknown,
                _ => Abs::Either(all),
            }
        }
        (Some(Abs::Within(x)), b) if b.origin() == &*x => Abs::Within(x),
        (Some(a), Abs::Within(x)) if a.origin() == &*x => Abs::Within(x),
        (Some(a), b) => Abs::Either(vec![a, b]),
    }
}

/// Fewer values that stand for all of these: one for the ones that were
/// found in the same.
fn gathered(all: Vec<Abs>) -> Vec<Abs> {
    let mut some: Vec<Abs> = Vec::new();
    for x in all {
        match some.iter_mut().find(|y| y.origin() == x.origin()) {
            Some(y) => *y = Abs::Within(Box::new(x.origin().clone())),
            None => some.push(x),
        }
    }
    some
}

fn join_all(xs: Vec<Abs>, ys: Vec<Abs>) -> Vec<Abs> {
    xs.into_iter().zip(ys).map(|(x, y)| join(Some(x), y)).collect()
}

/// Slot and length of a `closure-ref` or `closure-set!`: (index . length).
fn slot_index(param: &Sexp) -> Option<u32> {
    param.pair().and_then(|(i, _)| i.int()).map(|i| i as u32)
}

impl<'a> Unit<'a> {
    fn new(prog: &'a Program) -> Unit<'a> {
        let mut u = Unit {
            prog,
            defs: HashMap::default(),
            stores: HashMap::default(),
            escapes: HashSet::default(),
            vals: HashMap::default(),
            tops: HashMap::default(),
            captures: Captures::new(prog),
        };
        let owners = prog.owners();
        for (l, c) in prog.conts.iter().enumerate() {
            match c {
                Cont::Kfun { self_var, kentry, .. } => {
                    if let Some(v) = self_var {
                        u.def(*v, Def::Is(Abs::Myself));
                    }
                    if let Some(k) = kentry {
                        u.params(*k, usize::MAX, false);
                    }
                }
                Cont::Kclause { req, opt, rest, kbody, .. } => u.params(*kbody, req + opt, *rest),
                Cont::Kargs { term, .. } => u.term(owners[l], term),
                Cont::Kreceive { .. } | Cont::Ktail => {}
            }
        }
        u.defaults();
        u
    }

    /// Find the variables that hold an optional parameter or its default:
    /// where the parameter is not undefined, they are bound to it.
    fn defaults(&mut self) {
        // The variable, its parameter, the binding's label.
        let mut found: Vec<(Var, Var, Label)> = Vec::new();
        for c in &self.prog.conts {
            let Cont::Kargs { term: Term::Branch { kf, op, args, .. }, .. } = c else { continue };
            if op != "undefined?" {
                continue;
            }
            if let Cont::Kargs { term: Term::Continue { k, exp: Exp::Values(vs) }, .. } = &self.prog.conts[*kf as usize]
                && let ([v], [x]) = (&vs[..], self.bound(*k))
                && *v == args[0]
            {
                found.push((*x, *v, *k));
            }
        }
        for (x, v, k) in found {
            // The other definition must not run after this one, as a
            // loop's would.
            let mut seen: HashSet<Label> = HashSet::default();
            let mut stack = vec![k];
            let mut again = false;
            while let Some(l) = stack.pop() {
                if seen.insert(l) {
                    let c = &self.prog.conts[l as usize];
                    let mut next = Vec::new();
                    c.succs(&mut next);
                    again |= next.iter().any(|&n| self.bound(n).contains(&x));
                    stack.extend(next);
                }
            }
            let defs = self.defs.get_mut(&x).unwrap();
            if !again && defs.len() == 2 {
                let given = defs.iter().position(|d| matches!(d, Def::Var(w) if *w == v)).unwrap();
                let default = Box::new(defs.remove(1 - given));
                *defs = vec![Def::Default(v, default)];
            }
        }
    }

    fn def(&mut self, v: Var, d: Def<'a>) {
        self.defs.entry(v).or_default().push(d);
    }

    /// The variables of `k` are parameters; from `n` on, the rest list and
    /// the keyword arguments.
    fn params(&mut self, k: Label, n: usize, rest: bool) {
        if let Cont::Kargs { vars, .. } = &self.prog.conts[k as usize] {
            for (i, &v) in vars.iter().enumerate() {
                self.def(
                    v,
                    Def::Is(match i {
                        _ if i < n => Abs::Param(i as u32),
                        _ if i == n && rest => Abs::Rest,
                        _ => Abs::Unknown,
                    }),
                );
            }
        }
    }

    /// The variables that continuation `k` binds.
    fn bound(&self, k: Label) -> &'a [Var] {
        match &self.prog.conts[k as usize] {
            Cont::Kargs { vars, .. } => vars,
            Cont::Kreceive { k, .. } => self.bound(*k),
            _ => &[],
        }
    }

    fn unknown_at(&mut self, k: Label) {
        for &v in self.bound(k) {
            self.def(v, Def::Is(Abs::Unknown));
        }
    }

    fn term(&mut self, owner: Label, term: &'a Term) {
        let mut uses = Vec::new();
        term.uses(&mut uses);
        match term {
            Term::Continue { k, exp } => {
                let vars = self.bound(*k);
                match exp {
                    Exp::Values(vs) => {
                        let direct = !matches!(self.prog.conts[*k as usize], Cont::Kreceive { rest: true, .. });
                        for (i, &v) in vars.iter().enumerate() {
                            self.def(
                                v,
                                match vs.get(i) {
                                    Some(&w) if direct || i + 1 < vars.len() => Def::Var(w),
                                    _ => Def::Is(Abs::Unknown),
                                },
                            );
                        }
                    }
                    _ => {
                        // (A rest list of values may come first.)
                        let one = !matches!(self.prog.conts[*k as usize], Cont::Kreceive { req: 0, .. });
                        for (i, &v) in vars.iter().enumerate() {
                            self.def(v, if i == 0 && one { Def::Exp(owner, exp) } else { Def::Is(Abs::Unknown) });
                        }
                    }
                }
                match exp {
                    Exp::CallK { proc: Some(p), .. } => {
                        let at = uses.iter().position(|v| v == p).unwrap();
                        uses.remove(at);
                    }
                    Exp::Primcall { name, param, args } => {
                        let slot = match name.as_str() {
                            "closure-set!" => slot_index(param),
                            "set-car!" => Some(0),
                            "set-cdr!" => Some(1),
                            "vector-init!" | "vector-set!/immediate" => param.int().map(|i| i as u32),
                            _ => None,
                        };
                        if let (Some(i), [target, value]) = (slot, &args[..]) {
                            self.stores.entry(*target).or_default().push((i, *value));
                            uses = vec![*value];
                        }
                    }
                    _ => {}
                }
            }
            Term::Branch { kf, kt, .. } => {
                self.unknown_at(*kf);
                self.unknown_at(*kt);
            }
            Term::Switch { kf, kts, .. } => {
                self.unknown_at(*kf);
                kts.iter().for_each(|&k| self.unknown_at(k));
            }
            Term::Prompt { k, kh, .. } => {
                self.unknown_at(*k);
                self.unknown_at(*kh);
            }
            Term::Throw { .. } => {}
        }
        self.escapes.extend(uses);
    }

    /// Give every variable its value: the least ones that agree with all
    /// the definitions.
    fn solve(&mut self) {
        let mut vars: Vec<Var> = self.defs.keys().copied().collect();
        vars.sort_unstable();
        loop {
            let mut changed = false;
            for &v in &vars {
                let old = self.vals.get(&v).cloned();
                if old == Some(Abs::Unknown) {
                    continue;
                }
                let mut new = old.clone();
                let defs = std::mem::take(self.defs.get_mut(&v).unwrap());
                for d in &defs {
                    if let Some(x) = self.defined(v, d) {
                        new = Some(join(new, x.limited()));
                    }
                }
                self.defs.insert(v, defs);
                if new != old {
                    self.vals.insert(v, new.unwrap());
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    fn defined(&mut self, v: Var, d: &Def) -> Option<Abs> {
        match d {
            Def::Is(a) => Some(a.clone()),
            Def::Var(w) => self.vals.get(w).cloned(),
            Def::Exp(owner, e) => self.exp(*owner, v, e),
            Def::Default(p, d) => {
                let default = self.defined(v, d)?;
                Some(match self.vals.get(p)? {
                    Abs::Param(i) => Abs::Optional(*i, Box::new(default)),
                    x => join(Some(x.clone()), default),
                })
            }
        }
    }

    /// The value of expression `e`, bound to `v`; None while it depends on
    /// values not found yet.
    fn exp(&mut self, owner: Label, v: Var, e: &Exp) -> Option<Abs> {
        Some(match e {
            Exp::Const(c) if *c == EMPTY => Abs::Nil,
            Exp::Const(c) if c.is_false() => Abs::False,
            Exp::Const(Sexp::Char(c)) => Abs::Char(*c),
            Exp::Const(c) => c.int().and_then(|i| i.try_into().ok()).map_or(Abs::Data, Abs::Int),
            Exp::Unspecified => Abs::Data,
            Exp::Prim(n) => Abs::Prim(static_name(n)),
            Exp::ConstFun(l) => Abs::Made(Some(*l), Vec::new()),
            Exp::Code(l) => Abs::Code(*l),
            Exp::Call { proc, args } => self.vals.get(proc)?.clone().returned(self.known(args)?),
            Exp::CallK { k, proc, args } => Abs::ReturnedK(*k, Box::new(self.myself(*proc)?), self.known(args)?),
            Exp::Values(_) => Abs::Unknown,
            Exp::Primcall { name, param, args } => return self.primcall(owner, v, name, param, args),
        })
    }

    fn known(&self, vs: &[Var]) -> Option<Vec<Abs>> {
        vs.iter().map(|v| self.vals.get(v).cloned()).collect()
    }

    /// The `Myself` that a known call passes.
    fn myself(&self, proc: Option<Var>) -> Option<Abs> {
        proc.map_or(Some(Abs::Data), |p| self.vals.get(&p).cloned())
    }

    fn primcall(&mut self, owner: Label, v: Var, name: &str, param: &Sexp, args: &[Var]) -> Option<Abs> {
        let own = !self.escapes.contains(&v);
        let int = |s: &Sexp| s.int().map_or(0, |i| i as usize);
        Some(match name {
            "make-closure" => match self.vals.get(&args[0])? {
                Abs::Code(l) => Abs::Made(Some(*l), self.slots(v, vec![None; int(param)])),
                _ => Abs::Unknown,
            },
            "cons" if own => Abs::Made(None, self.slots(v, vec![Some(args[0]), Some(args[1])])),
            "cons" => {
                let stored = self.stores.get(&v).into_iter().flatten().filter(|s| s.0 == 1).map(|s| s.1);
                let mut tail = Abs::FreshList;
                for x in std::iter::once(args[1]).chain(stored) {
                    if !self.vals.get(&x)?.is_list() {
                        tail = Abs::Fresh;
                    }
                }
                tail
            }
            "allocate-vector/immediate" if own => Abs::Made(None, self.slots(v, vec![None; int(param)])),
            "allocate-vector" if own && args.is_empty() => Abs::Made(None, self.slots(v, vec![None; int(param)])),
            "allocate-vector"
            | "allocate-vector/immediate"
            | "allocate-struct"
            | "make-vector"
            | "make-vector/immediate"
            | "box" => Abs::Fresh,
            "closure-ref" => self.slot(args[0], slot_index(param)?)?,
            "car" => self.held(args[0], Place::Car)?,
            "cdr" => self.held(args[0], Place::Cdr)?,
            "vector-ref/immediate" => self.held(args[0], Place::Vector(int(param) as u32))?,
            // The few operations that a question computes: record types keep
            // their constructors at offsets that are sums.
            "struct-ref" if self.vals.get(&args[1])?.is_number() => Abs::Prim("struct-ref").returned(self.known(args)?),
            "add/immediate" if self.vals.get(&args[0])?.is_number() => {
                let n = param.int().and_then(|i| i.try_into().ok()).map_or(Abs::Unknown, Abs::Int);
                Abs::Prim("+").returned(vec![self.vals.get(&args[0])?.clone(), n])
            }
            "vector-ref" | "struct-ref" => self.held(args[0], Place::Some)?,
            "struct-ref/immediate" => self.held(args[0], Place::Struct(int(param) as u32))?,
            "box-ref" => self.held(args[0], Place::Box)?,
            "cached-toplevel-box" | "cached-module-box" | "lookup-bound-public" | "lookup-bound-private" | "cache-ref" => {
                match top_of(name, param, owner) {
                    Some(top) => {
                        let tops = self.tops.entry(owner).or_default();
                        Abs::Box(tops.iter().position(|t| *t == top).unwrap_or_else(|| {
                            tops.push(top);
                            tops.len() - 1
                        }) as u32)
                    }
                    None => Abs::Unknown,
                }
            }
            n if HARMLESS.contains(&n) => Abs::Unknown,
            n => Abs::Prim(static_name(n)).returned(self.known(args)?),
        })
    }

    /// The slots of the closure, pair or vector `v`: what it is made with,
    /// joined with every store into it.
    fn slots(&self, v: Var, init: Vec<Option<Var>>) -> Vec<Abs> {
        let val = |x: &Var| self.vals.get(x).cloned().unwrap_or(Abs::Unset);
        let stores = self.stores.get(&v).map_or(&[][..], |s| s);
        let slot = |(i, init): (usize, &Option<Var>)| {
            let stored: Vec<Abs> = stores.iter().filter(|s| s.0 as usize == i).map(|s| val(&s.1)).collect();
            // The placeholder `#f` of closure conversion's pairs is no
            // procedure: calling it could only raise.
            let init = init.as_ref().map(val).filter(|x| *x != Abs::False || stored.is_empty());
            let all: Vec<Abs> = init.into_iter().chain(stored).collect();
            if all.contains(&Abs::Unset) {
                return Abs::Unset;
            }
            all.into_iter().fold(None, |a, x| Some(join(a, x))).unwrap_or(Abs::Data)
        };
        init.iter().enumerate().map(slot).collect()
    }

    fn slot(&self, v: Var, i: u32) -> Option<Abs> {
        Some(match self.vals.get(&v)? {
            Abs::Myself => Abs::Slot(i),
            Abs::Made(_, slots) => match slots.get(i as usize) {
                Some(Abs::Unset) => return None,
                s => s.cloned().unwrap_or(Abs::Unknown),
            },
            _ => Abs::Unknown,
        })
    }

    fn held(&self, v: Var, p: Place) -> Option<Abs> {
        match (self.vals.get(&v)?, p) {
            (Abs::Made(..), Place::Car) => self.slot(v, 0),
            (Abs::Made(..), Place::Cdr) => self.slot(v, 1),
            (Abs::Made(..), Place::Vector(i)) => self.slot(v, i),
            (x, _) => Some(x.clone().held(p)),
        }
    }

    /// The value that `solve` found.
    fn val(&self, v: Var) -> Abs {
        let mut a = self.vals.get(&v).cloned().unwrap_or(Abs::Unknown);
        a.for_each(&|a| {
            if *a == Abs::Unset {
                *a = Abs::Unknown;
            }
        });
        a
    }

    /// The way a branch goes when the rest list is empty (`no_rest`), or
    /// a parameter is as `when` says; None: any.
    fn decided(&self, t: &Term, no_rest: bool, when: Option<(Kind, u32)>) -> Option<Label> {
        let Term::Branch { op, param, args, kt, kf } = t else { return None };
        match (self.vals.get(args.first()?)?, op.as_str()) {
            (Abs::Rest, "null?") if no_rest => Some(*kt),
            (Abs::Rest, "pair?") if no_rest => Some(*kf),
            (Abs::Param(i), op) => match (when.filter(|w| w.1 == *i)?.0, op) {
                (_, "undefined?") => Some(*kf),
                (Kind::Given, _) => None,
                (Kind::Char, "char?") => Some(*kt),
                (Kind::Char, op) => Some(*kf).filter(|_| op == "string?"),
                (Kind::False, "false?") => Some(*kt),
                (Kind::False, "eq-constant?") if param.is_false() => Some(*kt),
                (Kind::Nil, "null?") => Some(*kt),
                (Kind::Nil, "eq-constant?") if *param == EMPTY => Some(*kt),
                (Kind::Nil | Kind::False, "pair?") => Some(*kf),
                // (`Object` may be a string.)
                (Kind::Object, "string?") => None,
                (_, "false?" | "string?" | "char?") => Some(*kf),
                (_, "eq-constant?") if param.is_false() || *param == EMPTY || *param == Sexp::Bool(true) => Some(*kf),
                _ => None,
            },
            _ => None,
        }
    }

    /// The arguments that would decide tests of the function.
    fn tested(&self, entry: Label) -> Vec<(Kind, u32)> {
        let mut found = Vec::new();
        self.reach(entry, false, None, |c| {
            if let Cont::Kargs { term: Term::Branch { op, args, .. }, .. } = c
                && let Some(Abs::Param(i)) = args.first().and_then(|a| self.vals.get(a))
            {
                let kinds: &[Kind] = match op.as_str() {
                    "false?" => &[Kind::False, Kind::Object],
                    "eq-constant?" => &[Kind::Object],
                    "null?" | "pair?" => &[Kind::Nil],
                    "string?" | "char?" => &[Kind::Procedure, Kind::Char],
                    "undefined?" => &[Kind::Given],
                    _ => &[],
                };
                for kind in kinds {
                    if !found.contains(&(*kind, *i)) {
                        found.push((*kind, *i));
                    }
                }
            }
        });
        // (A procedure is an object: what holds for it comes first.)
        found.sort_by_key(|w| (w.0 == Kind::Object, w.0 == Kind::Given));
        found
    }

    /// Run `f` on the continuations reached from `entry`.
    fn reach(&self, entry: Label, no_rest: bool, when: Option<(Kind, u32)>, mut f: impl FnMut(&Cont)) {
        let mut seen: HashSet<Label> = HashSet::default();
        let mut stack = vec![entry];
        while let Some(x) = stack.pop() {
            if !seen.insert(x) {
                continue;
            }
            let cont = &self.prog.conts[x as usize];
            match cont {
                Cont::Kargs { term, .. } if let Some(k) = self.decided(term, no_rest, when) => stack.push(k),
                _ => cont.succs(&mut stack),
            }
            f(cont);
        }
    }

    /// The effects of the continuations reached from `entry`, for a rest
    /// list that is empty, a parameter as `when` says, or any arguments.
    fn clause(&self, entry: Label, no_rest: bool, when: Option<(Kind, u32)>) -> Clause {
        let mut c = Clause { rest: true, when, ..Clause::default() };
        let mut returns: Vec<Abs> = Vec::new();
        let mut acts: HashSet<Act> = HashSet::default();
        self.reach(entry, no_rest, when, |cont| {
            let Cont::Kargs { term, .. } = cont else { return };
            let vals = |vs: &[Var]| vs.iter().map(|&v| self.val(v)).collect::<Vec<_>>();
            match term {
                Term::Branch { op, .. } => c.generics |= generic_bits(op),
                Term::Switch { .. } | Term::Throw { .. } | Term::Prompt { .. } => {}
                Term::Continue { k, exp } => {
                    if matches!(self.prog.conts[*k as usize], Cont::Ktail) {
                        let r = match exp {
                            Exp::Values(vs) => vs.first().map_or(Abs::Data, |&v| self.val(v)),
                            Exp::Call { proc, args } => self.val(*proc).returned(vals(args)),
                            Exp::CallK { k, proc, args } => {
                                Abs::ReturnedK(*k, Box::new(proc.map_or(Abs::Data, |p| self.val(p))), vals(args))
                            }
                            _ => Abs::Unknown,
                        };
                        let r = r.limited();
                        if !returns.contains(&r) {
                            returns.push(r);
                        }
                    }
                    match exp {
                        Exp::CallK { k, proc, args } => {
                            acts.insert(Act::CallK(*k, proc.map_or(Abs::Data, |p| self.val(p)), vals(args)));
                        }
                        Exp::Call { proc, args } => {
                            acts.insert(Act::Call(self.val(*proc), vals(args)));
                        }
                        Exp::Primcall { name, args, .. } => {
                            let n = name.as_str();
                            c.generics |= generic_bits(n);
                            if n == "set-cdr!" {
                                // A store that decided what the pair is
                                // (`primcall`, `slots`) leaves that true.
                                if !self.makes_pair(args[0]) {
                                    acts.insert(Act::SetCdr(self.val(args[0]), self.val(args[1])));
                                }
                            } else if STORES.contains(&n) {
                                if !(n == "set-car!" || n == "vector-set!/immediate") || !self.makes_env(args[0]) {
                                    acts.insert(Act::Write(static_name(n.trim_end_matches("/immediate")), self.val(args[0])));
                                }
                            } else if n == "abort-to-prompt" {
                                // The prompt of a tag made in the call is
                                // in it too.
                                acts.insert(Act::Write("abort-to-prompt", self.val(args[0])));
                            } else if CONTROL_OPS.contains(&n) {
                                c.local = Some(static_name(n));
                            } else if n == "call-thunk/no-inline" {
                                acts.insert(Act::Call(self.val(args[0]), Vec::new()));
                            } else if !HARMLESS.contains(&n) || STATEFUL.contains(&n) {
                                acts.insert(Act::Call(Abs::Prim(static_name(n)), vals(args)));
                            }
                        }
                        _ => {}
                    }
                }
            }
        });
        if returns.len() > MAX_RETURNS {
            returns = gathered(returns);
        }
        if returns.len() > MAX_RETURNS || returns.contains(&Abs::Unknown) {
            returns = vec![Abs::Unknown];
        }
        c.returns = returns;
        if c.local.is_none() {
            // The order must not depend on hashing: images are compared.
            c.acts = acts.into_iter().collect();
            c.acts.sort_by_cached_key(|a| format!("{:?}", a));
        }
        let rest = if no_rest { Abs::Nil } else { Abs::FreshList };
        c.for_each(&|a| {
            if *a == Abs::Rest {
                *a = rest.clone();
            }
        });
        c
    }

    /// `v` is one pair, made in this function.
    fn makes_pair(&self, v: Var) -> bool {
        matches!(self.defs.get(&v).map(|d| &d[..]), Some([Def::Exp(_, Exp::Primcall { name, .. })]) if name == "cons")
    }

    /// `v` is one pair or vector of captured variables, made here: the
    /// stores into it are in its slots.
    fn makes_env(&self, v: Var) -> bool {
        !self.escapes.contains(&v)
            && matches!(self.defs.get(&v).map(|d| &d[..]), Some([Def::Exp(_, Exp::Primcall { .. })]))
            && matches!(self.vals.get(&v), Some(Abs::Made(None, _)))
    }

    /// The clause from `entry` for the arguments that make a difference,
    /// then for any.
    fn variants(&self, entry: Label, no_rest: bool) -> Vec<Clause> {
        let any = self.clause(entry, no_rest, None);
        let mut all: Vec<Clause> = self.tested(entry).iter().map(|&w| self.clause(entry, no_rest, Some(w))).collect();
        all.retain(|c| c.local != any.local || c.acts != any.acts || c.returns != any.returns);
        all.push(any);
        all
    }

    /// The top-level bindings that some function of the program assigns.
    fn assigned(&self) -> Vec<Top> {
        let mut all: Vec<Top> = Vec::new();
        let mut add = |top: &Top| {
            if !all.contains(top) {
                all.push(top.clone());
            }
        };
        let mut defined: HashSet<Var> = HashSet::default();
        let owners = self.prog.owners();
        for (l, c) in self.prog.conts.iter().enumerate() {
            if let Cont::Kargs { term: Term::Continue { exp: Exp::Primcall { name, args, .. }, .. }, .. } = c
                && name == "box-set!"
            {
                self.val(args[0]).for_each_box(&mut |i| add(&self.tops[&owners[l]][i as usize]));
                // Code outside any function looks a variable up by name, in
                // the module that is current then: it stands for what the
                // functions here mean by that name.  A definition stores
                // into what `define!` returns; a second store is a `set!`.
                if let Some(Exp::Primcall { name, args: of, .. }) = self.expression(args[0])
                    && (name == "lookup" || name == "lookup-bound" || name == "define!" && !defined.insert(args[0]))
                    && let Some(Exp::Const(sym)) = self.expression(of[1])
                {
                    self.tops.values().flatten().filter(|t| sym.sym() == Some(&t.name)).for_each(&mut add);
                }
            }
        }
        all
    }

    /// The expression that `v` is bound to, if there is only one.
    fn expression(&self, v: Var) -> Option<&Exp> {
        match &self.defs.get(&v)?[..] {
            [Def::Exp(_, e)] => Some(e),
            _ => None,
        }
    }

    fn summary(&mut self, l: Label, kentry: Option<Label>) -> Summary {
        let mut clauses = Vec::new();
        let mut at = kentry;
        while let Some(k) = at {
            at = None;
            match &self.prog.conts[k as usize] {
                Cont::Kclause { req, opt, rest, kws, kbody, kalt, .. } => {
                    let kw = !kws.is_empty();
                    let shape = |rest, mut c: Clause| {
                        if kw {
                            // An argument in its place may be a keyword.
                            c.for_each(&|a| {
                                if matches!(a, Abs::Optional(..)) {
                                    *a = Abs::Unknown;
                                }
                            });
                        }
                        Clause { req: *req as u32, opt: *opt as u32, rest, kw, ..c }
                    };
                    if *rest && !kw {
                        clauses.extend(self.variants(*kbody, true).into_iter().map(|c| shape(false, c)));
                    }
                    // (A keyword is not given to an optional parameter.)
                    let sure = |c: &Clause| !kw || !matches!(c.when, Some((Kind::Given, _)));
                    clauses.extend(self.variants(*kbody, false).into_iter().filter(sure).map(|c| shape(*rest, c)));
                    at = *kalt;
                }
                _ => clauses.extend(self.variants(k, false)),
            }
        }
        Summary { clauses, tops: self.tops.remove(&l).unwrap_or_default(), captures: self.captures.of(l) }
    }
}

/// The top-level reference of a primcall in function `fun` that returns
/// the binding's variable: the ones `passes::toplevel` lowers, or what
/// Guile's compiler makes of `cached-module-box` (reify-primitives.scm).
fn top_of(op: &str, param: &Sexp, fun: Label) -> Option<Top> {
    let p = param.items()?;
    let name = p.get(1)?.sym()?.to_string();
    if op == "cached-toplevel-box" {
        return Some(Top { key: box_key(op, param, fun)?, scope: Scope::Cell(format!("M:{}", key_text(&p[0]))), name });
    }
    let (public, key) = match op {
        "cached-module-box" => (!p[2].is_false(), box_key(op, param, fun)?),
        "cache-ref" if p.len() >= 3 => (!p[2].is_false(), format!("C:{}", key_text(param))),
        "lookup-bound-public" | "lookup-bound-private" => {
            let public = op == "lookup-bound-public";
            let cached = Sexp::List(vec![p[0].clone(), p[1].clone(), Sexp::Bool(public), Sexp::Bool(true)].into(), None);
            (public, format!("C:{}", key_text(&cached)))
        }
        _ => return None,
    };
    let module = p[0].items()?.iter().map(|s| s.sym().map(str::to_string)).collect::<Option<Vec<_>>>()?;
    Some(Top { key, scope: Scope::Named(module, public), name })
}

/// The summary of every function of a program (before `passes::toplevel`),
/// and the top-level bindings that the program assigns (`set!`).
pub fn analyze(prog: &Program) -> (HashMap<Label, Summary>, Vec<Top>) {
    let mut u = Unit::new(prog);
    u.solve();
    let assigned = u.assigned();
    let summaries = prog
        .conts
        .iter()
        .enumerate()
        .filter_map(|(l, c)| match c {
            Cont::Kfun { kentry, .. } => Some((l as Label, u.summary(l as Label, *kentry))),
            _ => None,
        })
        .collect();
    (summaries, assigned)
}

// ------------------------------------------------------- question time half

/// What an abstract value stands for in one question. Heap values are
/// held without roots: a question is one primitive call, and collections
/// happen at polls.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Real {
    Unknown,
    /// Unknown, and an argument of the procedure asked about, or in one.
    Given,
    /// Something these objects hold now, at any depth, or one of them; if a
    /// place is named, something that is at such a place.
    Within(Rc<[u64]>, Option<Place>),
    Data,
    False,
    Fresh,
    FreshList,
    Nil,
    Val(u64),
    Code(u32),
    Made(Option<u32>, Rc<[Real]>),
    /// A procedure whose effects are looked at elsewhere.
    Checked,
    /// One of several. With none, there is no such value: the call that
    /// would return it never returns.
    OneOf(Rc<[Real]>),
}

impl Real {
    fn never() -> Real {
        Real::OneOf(Rc::new([]))
    }

    fn one_of(values: impl IntoIterator<Item = Real>) -> Real {
        let mut all: Vec<Real> = Vec::new();
        for v in values {
            let each = match &v {
                Real::Unknown => return Real::Unknown,
                Real::OneOf(vs) => &vs[..],
                _ => std::slice::from_ref(&v),
            };
            for v in each {
                if !all.contains(v) {
                    all.push(v.clone());
                }
            }
        }
        if all.len() == 1 { all.pop().unwrap() } else { Real::OneOf(all.into()) }
    }

    /// Whether `f` holds for it, or for each of the several it may be.
    fn all(&self, f: impl Fn(&Real) -> bool) -> bool {
        match self {
            Real::OneOf(vs) => vs.iter().all(f),
            v => f(v),
        }
    }

    fn is(&self, kind: Kind) -> bool {
        self.all(|v| match kind {
            Kind::False => *v == Real::False || *v == Real::Val(o::FALSE.0),
            Kind::Procedure => matches!(v, Real::Made(Some(_), _)) || matches!(v, Real::Val(p) if o::is_procedure(Value(*p))),
            Kind::Nil => *v == Real::Nil || *v == Real::Val(o::NIL.0),
            Kind::Object => matches!(v, Real::Fresh) || v.is(Kind::Procedure),
            Kind::Given => true,
            Kind::Char => matches!(v, Real::Val(c) if Value(*c).is_char()),
        })
    }

    fn fixnum(&self) -> Option<i64> {
        match self {
            Real::Val(v) if Value(*v).is_fix() => Some(Value(*v).fix_val()),
            _ => None,
        }
    }

    fn depth(&self) -> usize {
        match self {
            Real::Made(_, vs) | Real::OneOf(vs) => 1 + vs.iter().map(Real::depth).max().unwrap_or(0),
            _ => 0,
        }
    }

    /// It, but with `Unknown` for what is made of others below `depth`.
    fn cut(&self, depth: usize) -> Real {
        match self {
            Real::Made(..) | Real::OneOf(_) if depth == 0 => Real::Unknown,
            Real::Made(f, xs) => Real::Made(*f, xs.iter().map(|x| x.cut(depth - 1)).collect()),
            Real::OneOf(xs) => Real::one_of(xs.iter().map(|x| x.cut(depth - 1))),
            x => x.clone(),
        }
    }

    /// What place `p` of it holds now.
    fn held(&self, p: Place) -> Real {
        let index = match p {
            Place::Car | Place::Box => 0,
            Place::Cdr => 1,
            Place::Vector(i) | Place::Struct(i) => i as usize,
            Place::Some => return self.within(Some(p)),
        };
        match self {
            Real::Given => Real::Given,
            Real::Within(roots, _) => Real::Within(roots.clone(), Some(p)),
            Real::OneOf(vs) => Real::one_of(vs.iter().map(|v| v.held(p))),
            Real::FreshList | Real::Nil if p == Place::Cdr => Real::FreshList,
            Real::Made(None, slots) => slots.get(index).cloned().unwrap_or(Real::Unknown),
            // (To look for it raises.)
            Real::False => Real::never(),
            Real::Val(v) if !Value(*v).is_heap() => Real::never(),
            Real::Val(v) => {
                let v = Value(*v);
                let at = match p {
                    Place::Car | Place::Cdr => o::is_pair(v).then_some(index),
                    Place::Box => o::is_variable(v).then_some(0),
                    Place::Vector(_) => (o::is_vector(v) && index < o::len_of(v)).then_some(index),
                    Place::Struct(_) => {
                        let holds = o::is_struct(v) && index < runtime::structs::size(v);
                        (holds && !runtime::structs::field_unboxed(v, index)).then_some(1 + index)
                    }
                    Place::Some => None,
                };
                match at.map(|i| o::get(v, i)) {
                    Some(x) if x != o::UNDEFINED => Real::Val(x.0),
                    _ => Real::Unknown,
                }
            }
            _ => Real::Unknown,
        }
    }
}

impl Real {
    /// Something that it holds, or it; at a place like `p`, if any.
    fn within(&self, p: Option<Place>) -> Real {
        match self {
            Real::Val(v) if Value(*v).is_heap() => Real::Within(Rc::new([*v]), p),
            // (It holds nothing: whatever looks there finds nothing or raises.)
            Real::Val(_) | Real::False | Real::Nil if p.is_some() => Real::False,
            Real::Val(_) | Real::Data | Real::False | Real::Nil => Real::Data,
            Real::Within(roots, _) => Real::Within(roots.clone(), p),
            Real::Given => Real::Given,
            Real::OneOf(vs) => Real::one_of(vs.iter().map(|v| v.within(p))),
            _ => Real::Unknown,
        }
    }
}

/// What `v` holds, and where; None if it cannot be told.
fn contents(v: Value) -> Option<Vec<(Place, Value)>> {
    let mut all = Vec::new();
    if o::is_pair(v) {
        return Some(vec![(Place::Car, o::get(v, 0)), (Place::Cdr, o::get(v, 1))]);
    }
    if !v.is_heap() || o::is_closure(v) {
        // (Nothing reads what a closure captured.)
        return Some(all);
    }
    if o::is_variable(v) {
        all.push((Place::Box, o::get(v, 0)));
    } else if o::is_vector(v) {
        all.extend((0..o::len_of(v)).map(|i| (Place::Vector(i as u32), o::get(v, i))));
    } else if o::is_struct(v) {
        // (A class or record type leads to all there is.)
        if runtime::structs::is_vtable(v) {
            return None;
        }
        let boxed = (0..runtime::structs::size(v)).filter(|&i| !runtime::structs::field_unboxed(v, i));
        all.extend(boxed.map(|i| (Place::Struct(i as u32), runtime::structs::field(v, i))));
    } else if o::hashtab::is_table(v) {
        if o::hashtab::is_weak_table(v) {
            return None;
        }
        for h in o::hashtab::handles(v) {
            all.extend([(Place::Car, o::get(h, 0)), (Place::Some, o::get(h, 1)), (Place::Cdr, o::get(h, 1))]);
        }
    } else {
        o::scan_object(v, &mut |p| all.push((Place::Some, Value(unsafe { *p }))));
    }
    Some(all)
}

/// How many objects a question looks through for the procedures they hold.
const MAX_OBJECTS: usize = 4000;
/// How many procedures it may be that one place holds.
const MAX_PROCEDURES: usize = 100;

/// The procedures that `Within` stands for; None if they are too many, or
/// cannot be told.
fn procedures(roots: &[u64], place: Option<Place>) -> Option<Rc<[Real]>> {
    let mut found: Vec<Real> = Vec::new();
    let mut seen: HashSet<u64> = roots.iter().copied().collect();
    let mut todo = roots.to_vec();
    let mut add = |v: Value| {
        if (o::is_procedure(v) || o::is_struct(v) && o::header(v) & o::F_APPLICABLE != 0) && !found.contains(&Real::Val(v.0)) {
            found.push(Real::Val(v.0));
        }
        found.len() <= MAX_PROCEDURES
    };
    if place.is_none() {
        roots.iter().for_each(|&r| drop(add(Value(r))));
    }
    while let Some(v) = todo.pop() {
        for (at, x) in contents(Value(v))? {
            let there = match place {
                None => true,
                Some(Place::Some) => !matches!(at, Place::Car | Place::Cdr | Place::Box),
                Some(p) => p == at,
            };
            if !x.is_heap() {
                continue;
            }
            if there && !add(x) {
                return None;
            }
            if seen.insert(x.0) {
                todo.push(x.0);
            }
        }
        if seen.len() > MAX_OBJECTS {
            return None;
        }
    }
    Some(found.into())
}

/// Steps before a question is given up, unless the asker says fewer.
pub const MAX_STEPS: usize = 2000;
/// How deep calls whose results matter nest.
const MAX_CALLS: usize = 32;

/// A call: code id, argument count (None: any), `Myself`, arguments.
type Call = (u32, Option<usize>, Real, Vec<Real>);

/// A call the walk came by: what was called, and from which one.
struct Step {
    code: u32,
    proc: Real,
    args: Vec<Real>,
    from: usize,
}

#[derive(Default)]
struct Walk {
    /// Reading what can change counts as an effect.
    reads: bool,
    /// The variables that loaded code assigns, and the names of the ones
    /// it could not find yet, once asked for.
    assigned: Option<(HashSet<u64>, HashSet<String>)>,
    seen: HashSet<Call>,
    /// Calls to look at, with their steps.
    todo: Vec<(Call, usize)>,
    path: Vec<Step>,
    /// The step being looked at.
    at: usize,
    count: usize,
    limit: usize,
    /// The first effect found: the operation, or why the proof stopped.
    effect: Option<Effect>,
    /// What calls return, and the ones being worked out. Those before
    /// `base` are not where their caller returns.
    results: HashMap<Call, Real>,
    /// What `procedures` found.
    held: HashMap<(Rc<[u64]>, Option<Place>), Option<Rc<[Real]>>>,
    /// What `variables` found, by cache cell and name.
    variables: HashMap<(u64, &'static str), Rc<[Value]>>,
    /// The generic functions looked at for any arguments.
    generics: HashSet<u64>,
    /// What prints an object (`printers`), once asked for.
    printers: Option<Real>,
    active: Vec<Call>,
    base: usize,
    /// The first of `active` whose result was needed for itself.
    cycle: usize,
}

pub enum Effect {
    Operation(&'static str),
    /// In words.
    Because(String),
}

/// The effect of calling `proc` with any arguments, now: the first one
/// found, after the calls that lead to it (procedures, or names). Gives up
/// after `limit` steps. With `reads`, reading anything that can change,
/// other than the arguments and what they hold, is an effect too. The first
/// arguments come out of `data`: a list or vector each, or anything else if
/// nothing is known about one.
pub fn effect_of(proc: Value, limit: usize, reads: bool, data: &[Value]) -> Option<(Vec<Value>, Effect)> {
    let mut w = Walk { reads, limit, cycle: usize::MAX, ..Walk::default() };
    // (As many as its clauses name; the rest are in lists.)
    let named = |v: Value| crate::code::full(o::closure_code(v)).eff.clauses.iter().map(|c| c.req + c.opt).max();
    let named = Some(proc).filter(|&v| o::is_closure(v)).map(|v| named(looked_at(v)).unwrap_or(0));
    let mut args = vec![Real::Given; named.map_or(16, |n| n as usize).max(data.len())];
    for (arg, d) in args.iter_mut().zip(data) {
        if o::is_pair(*d) || o::is_vector(*d) {
            *arg = Real::Val(d.0).within(Some(if o::is_pair(*d) { Place::Car } else { Place::Some }));
        }
    }
    w.call(&Real::Val(proc.0), None, args);
    while w.effect.is_none()
        && let Some((f, at)) = w.todo.pop()
    {
        w.count += 1;
        w.at = at;
        if w.count > limit {
            w.stop(Effect::Because(format!("gave up after {limit} functions")));
        } else {
            w.function(&f);
        }
    }
    let effect = w.effect.take()?;
    let mut calls = Vec::new();
    let mut at = w.at;
    while let Some(s) = w.path.get(at) {
        calls.push(match s.proc {
            Real::Val(v) => Value(v),
            _ => crate::code::full(s.code).name,
        });
        at = s.from;
    }
    if calls.is_empty() {
        calls.push(proc);
    }
    calls.reverse();
    Some((calls, effect))
}

impl Walk {
    fn stop(&mut self, e: Effect) {
        self.effect.get_or_insert(e);
    }

    fn unknown(&mut self) {
        self.stop(Effect::Because(UNKNOWN.into()));
    }

    /// Arguments of a call of a function that is called again on the way,
    /// where they are something that the ones before hold: a loop over a
    /// list, say. One question is enough for all it comes by.
    fn widened(&mut self, before: &[Real], args: &mut [Real]) {
        for (old, new) in before.iter().zip(args) {
            if let (Real::Val(a), Real::Val(b)) = (old, &*new)
                && a != b
                && Value(*b).is_heap()
                && contents(Value(*a)).is_some_and(|held| held.iter().any(|x| x.1.0 == *b))
                && let Real::Within(roots, _) = old.within(None)
                && self.procedures(&roots, None).is_some()
            {
                *new = Real::Within(roots, None);
            }
        }
    }

    /// The arguments of the last call of function `id` that led here.
    fn earlier(&self, id: u32) -> Option<Vec<Real>> {
        let mut at = self.at;
        while let Some(s) = self.path.get(at) {
            if s.code == id {
                return Some(s.args.clone());
            }
            at = s.from;
        }
        None
    }

    fn visit(&mut self, id: u32, nargs: Option<usize>, me: Real, mut args: Vec<Real>, proc: Real) {
        if let Some(before) = self.earlier(id) {
            self.widened(&before, &mut args);
        }
        let f = (id, nargs, me, args);
        if !self.seen.contains(&f) {
            self.seen.insert(f.clone());
            // (The first step is its own caller.)
            let from = if self.path.is_empty() { usize::MAX } else { self.at };
            self.path.push(Step { code: id, proc, args: f.3.clone(), from });
            self.todo.push((f, self.path.len() - 1));
        }
    }

    /// The clauses that may run: with a known number of arguments, the
    /// first that takes them; if there is none, the call only raises.
    fn clauses(f: &Call) -> impl Iterator<Item = &'static Clause> + use<> {
        let (id, nargs, _, args) = f;
        let nargs = *nargs;
        let such = |kind: Kind| -> u64 { args.iter().take(64).enumerate().map(|(i, a)| (a.is(kind) as u64) << i).sum() };
        let known = [Kind::False, Kind::Procedure, Kind::Object, Kind::Nil, Kind::Given, Kind::Char].map(such);
        let limit = if nargs.is_some() { 1 } else { usize::MAX };
        crate::code::full(*id)
            .eff
            .clauses
            .iter()
            .filter(move |c| c.when.is_none_or(|(kind, i)| i < 64 && known[kind as usize] >> i & 1 != 0))
            .filter(move |c| match nargs {
                None => true,
                Some(n) => n >= c.req as usize && (c.rest || c.kw || n <= (c.req + c.opt) as usize),
            })
            // (One for known arguments does for the ones after it that take
            // the same number.)
            .scan(None, |before: &mut Option<&Clause>, c| {
                let again = before.is_some_and(|b| b.when.is_some() && (b.req, b.opt, b.rest) == (c.req, c.opt, c.rest));
                if !again {
                    *before = Some(c);
                }
                Some(Some(c).filter(|_| !again))
            })
            .flatten()
            .take(limit)
    }

    fn function(&mut self, f: &Call) {
        let s = &crate::code::full(f.0).eff;
        for c in Walk::clauses(f) {
            if let Some(op) = c.local {
                self.stop(if op == UNKNOWN { Effect::Because(op.into()) } else { Effect::Operation(op) });
            }
            goops::extensions(c.generics).for_each(|g| self.generic(g, None, &[]));
            for act in &c.acts {
                match act {
                    Act::Write(op, t) => {
                        let t = self.real(t, f);
                        self.write(op, &t);
                    }
                    Act::SetCdr(t, v) => {
                        let (t, v) = (self.real(t, f), self.real(v, f));
                        self.write("set-cdr!", &t);
                        // A pair of another list would join this one's.
                        if !v.all(|v| matches!(v, Real::FreshList | Real::Nil)) {
                            self.stop(Effect::Operation("set-cdr!"));
                        }
                    }
                    Act::Call(p, xs) => {
                        let proc = self.real(p, f);
                        let args = self.arguments(&proc, xs, f);
                        self.call(&proc, Some(xs.len()), args);
                        if let (Some(Effect::Because(why)), Abs::Top(i)) = (&mut self.effect, p)
                            && proc == Real::Unknown
                        {
                            *why = format!("{UNKNOWN} {}", s.tops[*i as usize].name);
                        }
                    }
                    Act::CallK(g, me, xs) => {
                        let (me, args) = (self.real(me, f), self.reals(xs, f));
                        self.visit(*g, Some(xs.len()), me, args, Real::Unknown);
                    }
                }
                if self.effect.is_some() {
                    return;
                }
            }
            // (Reading a binding for the first time may load a module.)
            if let Some(t) = s.tops.iter().find(|t| loaded(t).is_none() && self.variables(t).is_empty()) {
                self.stop(Effect::Because(format!("unknown variable {}", t.name)));
            }
        }
        if self.reads && self.effect.is_none() {
            self.sources(f);
        }
    }

    /// What the function sees besides its arguments must never change: the
    /// top-level bindings it reads and the variables it captured. (Those of
    /// a closure made during the call were looked at where they came from.)
    fn sources(&mut self, f: &Call) {
        for t in &crate::code::full(f.0).eff.tops {
            if self.assigned().1.contains(&*t.name) || !bound(t).iter().all(|&v| self.keeps(v)) {
                return self.stop(Effect::Because(format!("reads {}", t.name)));
            }
        }
        let Real::Val(me) = f.2 else { return };
        if o::is_closure(Value(me)) {
            for i in 0..o::len_of(Value(me)) - 1 {
                let v = o::get(Value(me), 1 + i);
                let slot = crate::code::full(o::closure_code(Value(me))).eff.captures.iter().find(|c| c.0 as usize == i);
                if !self.captured(v, slot.map_or(&Capture::Value, |c| &c.1)) {
                    return self.stop(Effect::Because(format!("reads a captured variable: {}", crate::printer::to_string(v, true))));
                }
            }
        }
    }

    /// Whether `v`, in a closure, is or holds only what never changes.
    fn captured(&mut self, v: Value, c: &Capture) -> bool {
        match c {
            // (A module's variable has a name. Without one it is a box, of a
            // local variable that is assigned.)
            Capture::Value => is_constant(v) || o::is_variable(v) && o::get(v, 1) != o::FALSE && self.keeps(v),
            // (Not filled in yet, it holds a constant that stands for that.)
            Capture::Box => {
                ![o::UNSPECIFIED, o::keyword(o::intern(captures::UNSET))].contains(&o::get(v, 0)) && self.keeps(v)
            }
            Capture::Parts(parts) => {
                parts.iter().enumerate().all(|(i, c)| o::get(v, i) != o::FALSE && self.captured(o::get(v, i), c))
            }
        }
    }

    fn assigned(&mut self) -> &(HashSet<u64>, HashSet<String>) {
        self.assigned.get_or_insert_with(assigned)
    }

    /// Whether the variable `v` holds what never changes and no loaded
    /// code assigns it.
    fn keeps(&mut self, v: Value) -> bool {
        o::get(v, 0) != o::UNDEFINED
            && is_constant(o::get(v, 0))
            && !self.assigned().0.contains(&v.0)
    }

    fn write(&mut self, op: &'static str, target: &Real) {
        if !target.all(|t| matches!(t, Real::Fresh | Real::FreshList | Real::Nil)) {
            self.stop(Effect::Operation(op));
        }
    }

    fn variables(&mut self, t: &'static crate::code::TopRef) -> Rc<[Value]> {
        self.variables.entry((t.cell.0, &t.name)).or_insert_with(|| variables(t).into()).clone()
    }

    fn procedures(&mut self, roots: &Rc<[u64]>, place: Option<Place>) -> Option<Rc<[Real]>> {
        self.held.entry((roots.clone(), place)).or_insert_with(|| procedures(roots, place)).clone()
    }

    fn call(&mut self, proc: &Real, nargs: Option<usize>, args: Vec<Real>) {
        match proc {
            Real::Given => self.stop(Effect::Because(GIVEN.into())),
            Real::Within(roots, place) => match self.procedures(roots, *place) {
                Some(ps) => ps.iter().for_each(|p| self.call(p, nargs, args.clone())),
                None => self.unknown(),
            },
            Real::Unknown | Real::Fresh | Real::Code(_) | Real::Made(None, _) => self.unknown(),
            // No procedure: the call raises.
            Real::Data | Real::False | Real::FreshList | Real::Nil | Real::Checked => {}
            Real::Made(Some(f), _) => self.visit(*f, nargs, proc.clone(), args, proc.clone()),
            Real::OneOf(ps) => ps.iter().for_each(|p| self.call(p, nargs, args.clone())),
            Real::Val(v) => {
                let v = Value(*v);
                if is_abort(v) {
                    self.write("abort-to-prompt", args.first().unwrap_or(&Real::Unknown));
                } else if o::is_closure(v) {
                    if nargs != Some(1) || !raises(v) {
                        let me = looked_at(v);
                        self.visit(o::closure_code(me), nargs, Real::Val(me.0), args, proc.clone());
                    }
                } else if o::is(v, o::T_PRIM) {
                    self.prim(o::prim_id(v), nargs, args);
                } else if let Some(p) = applied(v) {
                    self.call(&p, nargs, args);
                } else if o::is_struct(v) && o::header(v) & o::F_APPLICABLE != 0 {
                    self.generic(v, nargs, &args);
                } else if o::is_procedure(v) || o::is_struct(v) {
                    self.unknown();
                }
            }
        }
    }

    /// A call of a GOOPS generic function: any of its methods may run.
    /// Subclasses of the standard generics choose methods with code of
    /// their own.
    fn generic(&mut self, gf: Value, nargs: Option<usize>, args: &[Real]) {
        if nargs.is_none() && args.is_empty() && !self.generics.insert(gf.0) {
            return;
        }
        let class = |name: &str| {
            let m = named_module(&["oop".into(), "goops".into()], false)?;
            table_ref(o::get(m, 1), o::intern(name)).map(|v| o::get(v, 0))
        };
        // Where the `methods` and `extended-by` slots are.
        let (methods, extended_by) = match Some(o::get(gf, 0)).filter(|_| o::is_struct(gf)) {
            Some(c) if class("<generic>") == Some(c) => (1, 3),
            Some(c) if class("<accessor>") == Some(c) => (2, 4),
            _ => return self.unknown(),
        };
        const PROCEDURE: usize = 2;
        const MAKE_PROCEDURE: usize = 5;
        // With no method for the arguments, or no next one:
        let mut others = vec!["no-applicable-method"];
        let mut l = o::get(gf, 1 + methods);
        while o::is_pair(l) {
            let m = o::get(l, 0);
            let make = o::get(m, 1 + MAKE_PROCEDURE);
            let p = if make == o::FALSE {
                Real::Val(o::get(m, 1 + PROCEDURE).0)
            } else {
                // It calls `next-method`, which is another method of these.
                others.push("no-next-method");
                self.result(&Real::Val(make.0), Some(1), vec![Real::Checked])
            };
            self.call(&p, nargs, args.to_vec());
            l = o::get(l, 1);
        }
        if o::get(gf, 1 + extended_by) != o::NIL {
            self.unknown();
        }
        for name in others {
            match class(name) {
                Some(other) if other != gf => self.generic(other, None, &[]),
                Some(_) => {}
                None => self.unknown(),
            }
        }
    }

    fn prim(&mut self, id: u16, nargs: Option<usize>, args: Vec<Real>) {
        let p = &runtime::registry().prims[id as usize];
        goops::extensions(generic_bits(p.name)).for_each(|g| self.generic(g, None, &[]));
        match (p.name, nargs) {
            (name, _) if self.reads && STATEFUL.contains(&name) && !(name == "%port-or-current" && args == [Real::Fresh]) => {
                self.stop(Effect::Operation(name))
            }
            ("values", _) => {}
            ("apply", Some(n)) if n > 1 => {
                let (f, nargs, args) = spread(args);
                self.call(&f, nargs, args)
            }
            (name, Some(_)) if written_argument(name).is_some_and(|(i, _)| i < args.len()) => {
                let (i, list) = written_argument(name).unwrap();
                if list && !args[i].all(|t| *t != Real::Fresh) {
                    self.stop(Effect::Operation(name));
                }
                self.write(name, &args[i]);
            }
            _ if has_effect(p.flags) => self.stop(Effect::Operation(p.name)),
            _ => {}
        }
    }

    /// What a call returns.
    fn result(&mut self, proc: &Real, nargs: Option<usize>, mut args: Vec<Real>) -> Real {
        match proc {
            Real::Unknown | Real::Fresh | Real::Code(_) | Real::Made(None, _) | Real::Checked => Real::Unknown,
            Real::Given => Real::Given,
            Real::Within(roots, place) => match self.procedures(roots, *place) {
                Some(ps) => self.result(&Real::OneOf(ps), nargs, args),
                None => Real::Unknown,
            },
            Real::Data | Real::False | Real::FreshList | Real::Nil => Real::never(),
            Real::Made(Some(f), _) => self.returned((*f, nargs, proc.clone(), args)),
            Real::OneOf(ps) => Real::one_of(ps.iter().map(|p| self.result(p, nargs, args.clone())).collect::<Vec<_>>()),
            Real::Val(v) => {
                let v = Value(*v);
                if o::is_closure(v) {
                    if nargs == Some(1) && raises(v) || is_abort(v) {
                        return Real::never();
                    }
                    let me = looked_at(v);
                    self.returned((o::closure_code(me), nargs, Real::Val(me.0), args))
                } else if o::is(v, o::T_PRIM) {
                    match (runtime::registry().prims[o::prim_id(v) as usize].name, nargs) {
                        ("throw", _) => Real::never(),
                        ("values", Some(1)) => args.pop().unwrap(),
                        ("apply", Some(n)) if n > 1 => {
                            let (f, nargs, args) = spread(args);
                            self.result(&f, nargs, args)
                        }
                        ("%printer-of", Some(2)) => self.printers.get_or_insert_with(printers).clone(),
                        ("%port-or-current", Some(1)) if args[0] == Real::Fresh => Real::Fresh,
                        ("+", Some(2)) => match (args[0].fixnum(), args[1].fixnum()) {
                            (Some(a), Some(b)) => a
                                .checked_add(b)
                                .filter(|n| n.abs() < 1 << 32)
                                .map_or(Real::Unknown, |n| Real::Val(Value::fix(n).0)),
                            _ => Real::Unknown,
                        },
                        ("struct-ref", Some(2)) => match args[1].fixnum().and_then(|i| i.try_into().ok()) {
                            Some(i) => args[0].held(Place::Struct(i)),
                            None => args[0].held(Place::Some),
                        },
                        (name, Some(n)) if let Some((at, place, other)) = found_in(name).filter(|f| f.0 < n) => {
                            let nothing = args.get(other).cloned().unwrap_or(Real::False);
                            Real::one_of([args[at].within(place), nothing])
                        }
                        (name, _) => match fresh_result(name) {
                            Abs::Fresh => Real::Fresh,
                            Abs::FreshList => Real::FreshList,
                            _ => Real::Unknown,
                        },
                    }
                } else if let Some(p) = applied(v) {
                    self.result(&p, nargs, args)
                } else if o::is_procedure(v) || o::is_struct(v) {
                    Real::Unknown
                } else {
                    Real::never()
                }
            }
        }
    }

    /// What a call of a function returns: the least set of values that its
    /// clauses and, where it returns what a call of itself does, itself
    /// agree with.
    fn returned(&mut self, mut f: Call) -> Real {
        if let Some(before) = self.active.iter().rev().find(|g| g.0 == f.0).map(|g| g.3.clone()) {
            self.widened(&before, &mut f.3);
        }
        if let Some(r) = self.results.get(&f) {
            return r.clone();
        }
        if let Some(i) = self.active.iter().position(|g| *g == f) {
            self.cycle = self.cycle.min(i);
            // It adds no value to its own, but nothing can be said of what
            // is made of them.
            return if i >= self.base { Real::never() } else { Real::Unknown };
        }
        self.count += 1;
        if self.count > self.limit || self.active.len() == MAX_CALLS {
            return Real::Unknown;
        }
        let me = self.active.len();
        self.active.push(f.clone());
        let mut found = Vec::new();
        'all: for c in Walk::clauses(&f) {
            for r in &c.returns {
                let r = self.value(r, &f);
                let done = r == Real::Unknown;
                found.push(r);
                if done {
                    break 'all;
                }
            }
        }
        self.active.pop();
        let r = Real::one_of(found);
        // A result that left out one still being worked out is not whole.
        if self.cycle >= me {
            self.cycle = usize::MAX;
            self.results.insert(f, r.clone());
        }
        r
    }

    fn reals(&mut self, xs: &[Abs], f: &Call) -> Vec<Real> {
        xs.iter().map(|x| self.real(x, f)).collect()
    }

    /// The arguments of a call of `proc`; unknown ones where they make no
    /// difference.
    fn arguments(&mut self, proc: &Real, xs: &[Abs], f: &Call) -> Vec<Real> {
        if let Real::Val(v) = proc
            && o::is(Value(*v), o::T_PRIM)
        {
            let name = runtime::registry().prims[o::prim_id(Value(*v)) as usize].name;
            if !COMPUTED.contains(&name) && written_argument(name).is_none() && found_in(name).is_none() {
                return vec![Real::Unknown; xs.len()];
            }
        }
        self.reals(xs, f)
    }

    /// The value in call `f` of an abstract one.
    fn real(&mut self, a: &Abs, f: &Call) -> Real {
        let base = std::mem::replace(&mut self.base, self.active.len());
        let r = self.value(a, f);
        self.base = base;
        r
    }

    /// `real`, for a value that `f` itself returns.
    fn value(&mut self, a: &Abs, f: &Call) -> Real {
        let (id, nargs, me, args) = f;
        let r = match a {
            Abs::Unknown | Abs::Unset => Real::Unknown,
            Abs::Data => Real::Data,
            Abs::False => Real::False,
            Abs::Int(i) => Real::Val(Value::fix(*i as i64).0),
            Abs::Char(c) => Real::Val(Value::chr(*c).0),
            Abs::Fresh => Real::Fresh,
            Abs::FreshList | Abs::Rest => Real::FreshList,
            Abs::Nil => Real::Nil,
            Abs::Code(f) => Real::Code(*f),
            Abs::Prim(n) => builtin(n).map_or(Real::Unknown, |v| Real::Val(v.0)),
            Abs::Box(i) => match &self.variables(&crate::code::full(*id).eff.tops[*i as usize])[..] {
                [] => Real::Unknown,
                vs => Real::one_of(vs.iter().map(|v| Real::Val(v.0))),
            },
            Abs::Top(i) => match loaded(&crate::code::full(*id).eff.tops[*i as usize]) {
                Some(v) => Real::Val(o::get(v, 0).0),
                None => self.value(&Abs::Box(*i), f).held(Place::Box),
            },
            Abs::Either(xs) => Real::one_of(xs.iter().map(|x| self.value(x, f)).collect::<Vec<_>>()),
            Abs::Param(i) => args.get(*i as usize).cloned().unwrap_or(Real::Unknown),
            Abs::Optional(i, default) => match args.get(*i as usize) {
                Some(x) => x.clone(),
                None if nargs.is_some() => self.value(default, f),
                None => Real::Unknown,
            },
            Abs::Myself => me.clone(),
            Abs::Slot(i) => match me {
                Real::Val(v) if o::is_closure(Value(*v)) && (*i as usize) + 1 < o::len_of(Value(*v)) => {
                    Real::Val(o::get(Value(*v), 1 + *i as usize).0)
                }
                Real::Made(_, slots) => slots.get(*i as usize).cloned().unwrap_or(Real::Unknown),
                _ => Real::Unknown,
            },
            Abs::Made(g, slots) => Real::Made(*g, self.reals(slots, f).into()),
            Abs::Held(x, p) => self.real(x, f).held(*p),
            Abs::Within(x) => self.real(x, f).within(None),
            Abs::Returned(p, xs) => {
                let p = self.real(p, f);
                let args = self.arguments(&p, xs, f);
                self.result(&p, Some(xs.len()), args)
            }
            Abs::ReturnedK(g, me, xs) => {
                let (me, args) = (self.real(me, f), self.reals(xs, f));
                self.returned((*g, Some(xs.len()), me, args))
            }
        };
        if r.depth() > MAX_DEPTH { r.cut(MAX_DEPTH) } else { r }
    }
}

/// Whether `v` never changes, nor what it holds. (To change a literal is
/// an error, though pairs do not check it.) What a procedure reads matters
/// where it is called.
fn is_constant(v: Value) -> bool {
    !v.is_heap()
        || crate::heap::is_immortal(v) && !o::is_variable(v)
        || !o::is_pair(v) && o::header(v) & (o::F_DEEP | o::F_RO) != 0
        || o::is_procedure(v)
        || o::is_fluid(v)
        || runtime::regex::is_regexp(v)
        || runtime::structs::is_vtable(v)
}

/// The top-level bindings that loaded code assigns.
static ASSIGNED: std::sync::Mutex<Vec<crate::code::TopRef>> = std::sync::Mutex::new(Vec::new());

pub fn add_assigned(tops: Box<[crate::code::TopRef]>) {
    ASSIGNED.lock().unwrap().extend(tops);
}

fn assigned() -> (HashSet<u64>, HashSet<String>) {
    let (mut found, mut names) = (HashSet::default(), HashSet::default());
    for t in ASSIGNED.lock().unwrap().iter() {
        match &bound(t)[..] {
            [] => drop(names.insert(t.name.to_string())),
            vs => found.extend(vs.iter().map(|v| v.0)),
        }
    }
    (found, names)
}

/// The call that `apply` makes with these arguments.
fn spread(mut args: Vec<Real>) -> (Real, Option<usize>, Vec<Real>) {
    let last = args.pop().unwrap();
    let f = args.remove(0);
    (f, Some(args.len()).filter(|_| last == Real::Nil), args)
}

/// The procedure that an applicable struct other than a generic function
/// calls.
fn applied(v: Value) -> Option<Real> {
    let applicable = o::is_struct(v) && o::header(v) & o::F_APPLICABLE != 0;
    (applicable && !o::is(o::get(v, 1), o::T_STRUCT)).then(|| Real::Val(o::get(v, 1).0))
}

/// What `%printer-of` (kernel.scm) returns for some object.
fn printers() -> Real {
    if runtime::ports::custom_printers() {
        return Real::Unknown;
    }
    let printers = runtime::structs::printers().into_iter().chain(runtime::structs::print_generics());
    Real::one_of(printers.map(|p| Real::Val(p.0)).chain([Real::False]))
}

/// Procedures that are looked at in place of others, by the word of
/// whoever wrote them (`%stand-in!`): the others fill or relink objects of
/// their own in ways the analysis cannot follow.
static STAND_INS: std::sync::RwLock<Vec<(&'static o::Root, &'static o::Root)>> = std::sync::RwLock::new(Vec::new());

pub fn stand_in(proc: Value, model: Value) {
    STAND_INS.write().unwrap().push((o::root(proc), o::root(model)));
}

fn looked_at(proc: Value) -> Value {
    STAND_INS.read().unwrap().iter().find(|(p, _)| p.get() == proc).map_or(proc, |(_, m)| m.get())
}

/// What a call of `abort-to-prompt` calls.
fn is_abort(f: Value) -> bool {
    crate::interp::globals::globals().lookup("%rvm-abort-to-prompt") == Some(f)
}

/// `raise-exception` of one argument never returns: what the handler does
/// belongs to whoever installed it, as for an error in a primitive.
fn raises(f: Value) -> bool {
    let name = crate::code::full(o::closure_code(f)).name;
    o::is_symbol(name)
        && o::symbol_name(name) == Some("raise-exception")
        && crate::interp::globals::globals().lookup("raise-exception") == Some(f)
}

/// What a primitive's name means in compiled code (`CompileEnv::builtin`,
/// then the root module, where the kernel's Scheme defines the others).
fn builtin(name: &str) -> Option<Value> {
    let reg = runtime::registry();
    match reg.by_name.get(name) {
        Some(&i) => Some(reg.objects[i as usize]),
        None => crate::interp::globals::globals().lookup(crate::backend::prelude_name(name)),
    }
}

/// The variable of a top-level reference that ran, if it is bound.
fn loaded(t: &crate::code::TopRef) -> Option<Value> {
    Some(o::get(t.cell, 0)).filter(|&v| o::is_variable(v) && o::get(v, 0) != o::UNDEFINED)
}

/// `loaded` or `variables`.
fn bound(t: &crate::code::TopRef) -> Vec<Value> {
    loaded(t).map_or_else(|| variables(t), |v| vec![v])
}

/// The variable of a top-level reference: the one its cache cell holds,
/// or the one that the reference would find; one of several, if several
/// imported modules bind the name, and the module's duplicates handlers
/// decide. Empty if it is unbound, if there is no such module yet, or if
/// only running the program's code can tell (a module binder).
fn variables(t: &crate::code::TopRef) -> Vec<Value> {
    use crate::code::ScopeRef;
    let mut vars = Vec::new();
    let cached = o::get(t.cell, 0);
    if o::is_variable(cached) {
        vars.push(cached);
    } else {
        let module = match &t.scope {
            // (No module there: code of the root module, from before there
            // were modules.)
            ScopeRef::Cell(c) => {
                Some(o::get(*c, 0)).filter(|&m| o::is_struct(m)).or_else(|| named_module(&["guile".into()], false))
            }
            ScopeRef::Named(m, public) => named_module(m, *public),
        };
        if module.is_none_or(|m| module_variables(m, o::intern(&t.name), 0, &mut vars).is_err()) {
            return Vec::new();
        }
    }
    vars.retain(|&v| o::get(v, 0) != o::UNDEFINED);
    vars
}

/// Boot-9's directory of modules (`%set-module-root!`, kernel.scm).
pub static MODULE_ROOT: std::sync::OnceLock<&'static o::Root> = std::sync::OnceLock::new();

/// The loaded module `name`, or its public interface.
fn named_module(name: &[String], public: bool) -> Option<Value> {
    const SUBMODULES: usize = 12;
    const PUBLIC_INTERFACE: usize = 14;
    let mut m = MODULE_ROOT.get()?.get();
    for n in name {
        m = o::hashtab::lookup(o::get(m, 1 + SUBMODULES), o::intern(n)).ok().flatten().filter(|&x| o::is_struct(x))?;
    }
    if public { Some(o::get(m, 1 + PUBLIC_INTERFACE)).filter(|&x| o::is_struct(x)) } else { Some(m) }
}

fn table_ref(t: Value, name: Value) -> Option<Value> {
    o::hashtab::lookup(t, name).ok().flatten().filter(|&v| o::is_variable(v))
}

/// The variables that `module-variable` (kernel.scm) chooses from for
/// `name` in module `m`, without its effects: no binder runs, no import is
/// cached. An error if only a binder can tell.
fn module_variables(m: Value, name: Value, depth: usize, out: &mut Vec<Value>) -> Result<(), ()> {
    // Fields of boot-9's module record.
    const OBARRAY: usize = 0;
    const USES: usize = 1;
    const BINDER: usize = 2;
    const KIND: usize = 6;
    const IMPORTS: usize = 8;
    let field = |i: usize| o::get(m, 1 + i);
    if depth > 8 || !o::is_struct(m) {
        return Err(());
    }
    if let Some(v) = table_ref(field(OBARRAY), name).or_else(|| table_ref(field(IMPORTS), name)) {
        if !out.contains(&v) {
            out.push(v);
        }
        return Ok(());
    }
    let before = out.len();
    let mut uses = field(USES);
    while o::is_pair(uses) {
        module_variables(o::get(uses, 0), name, depth + 1, out)?;
        uses = o::get(uses, 1);
    }
    let binder = field(BINDER);
    if out.len() == before && binder != o::FALSE && !(field(KIND) == o::intern("autoload") && declines(binder, name)) {
        return Err(());
    }
    Ok(())
}

/// Whether the binder of an autoload interface (`make-autoload-interface`)
/// has nothing for `name`: it answers only for the names in a list it
/// captured.
fn declines(binder: Value, name: Value) -> bool {
    let mut lists = 0;
    for i in 1..if o::is_closure(binder) { o::len_of(binder) } else { 1 } {
        let mut l = o::get(binder, i);
        lists += o::is_pair(l) as usize;
        while o::is_pair(l) {
            if o::get(l, 0) == name {
                return false;
            }
            l = o::get(l, 1);
        }
    }
    // (That list, and the module's name.)
    lists == 2
}
