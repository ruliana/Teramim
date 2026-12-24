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
//!   top-level binding, a closure made here, a fresh object.
//! - `effects_of` runs when someone asks. It walks the calls from the
//!   procedure, with parameters, captured variables and top-level bindings
//!   standing for what they hold at that moment. Nothing is remembered
//!   between questions, so no redefinition can leave a stale answer.
//!
//! Whatever is not listed as harmless counts as an effect: an unknown
//! operation, a primitive without `PURE` or `ALLOCATES`, a value the
//! analysis cannot follow.

use crate::ir::cps::*;
use crate::ir::sexp::{NIL as EMPTY, Sexp};
use crate::object::{self as o, Value};
use crate::passes::toplevel::{box_key, key_text};
use crate::runtime::{self, goops};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use std::rc::Rc;

/// Writes to memory that existed before the call.
pub const WRITE: u8 = 1;
/// I/O, or an operation whose effects are not declared.
pub const IO: u8 = 2;
/// Control capture or dynamic-state changes (prompts, winders, fluids).
pub const CAPTURE: u8 = 4;
/// A call to a procedure the analysis cannot see.
pub const UNKNOWN: u8 = 8;

/// An abstract value of a function's CPS. `F` names a function: its CPS
/// label, or its code id once the unit is installed.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Abs {
    Unknown,
    /// Not found yet (while `Unit::solve` runs).
    Unset,
    /// Not a procedure, and not known to be this call's own object.
    Data,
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
    /// What a call of that binding returns.
    Result(u32),
    Param(u32),
    /// The closure itself, or what a known function gets in its place: its
    /// one captured variable, or a pair or vector of them.
    Myself,
    /// Captured variable `i` of `Myself`.
    Slot(u32),
    /// A closure of a function (or the pair or vector of captured
    /// variables of a known one) with its captured variables.
    Made(Option<u32>, Vec<Abs>),
}

/// How deep `Made` values nest before they are `Unknown`: a function that
/// wraps its argument in a closure and calls itself makes ever deeper ones.
const MAX_DEPTH: usize = 4;

impl Abs {
    /// Whether `f` holds for this value and everything in it.
    pub fn all(&self, f: &dyn Fn(&Abs) -> bool) -> bool {
        f(self) && match self {
            Abs::Made(_, slots) => slots.iter().all(|s| s.all(f)),
            _ => true,
        }
    }

    /// Every pair of it, if any, is this call's own.
    fn is_list(&self) -> bool {
        matches!(self, Abs::FreshList | Abs::Nil | Abs::Rest)
    }

    fn for_each(&mut self, f: &dyn Fn(&mut Abs)) {
        f(self);
        if let Abs::Made(_, slots) = self {
            slots.iter_mut().for_each(|s| s.for_each(f));
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Act {
    /// A store into the object.
    Write(Abs),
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
            Act::Write(a) => a.for_each(f),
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
}

/// The effects of one clause of a function. A clause with a rest list is
/// two: with an empty list, then with any.
#[derive(Clone, Debug, Default)]
pub struct Clause {
    pub req: u32,
    pub opt: u32,
    pub rest: bool,
    pub kw: bool,
    pub local: u8,
    /// Primitive generics it uses (bits of `goops::GENERIC_CAPABLE`).
    pub generics: u128,
    pub acts: Vec<Act>,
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
}

impl Summary {
    /// A function nothing is known about.
    pub fn unknown() -> Summary {
        Summary { clauses: vec![Clause { rest: true, local: UNKNOWN, ..Clause::default() }], tops: Vec::new() }
    }
    /// Rename the functions it mentions.
    pub fn map_functions(&mut self, f: &dyn Fn(u32) -> u32) {
        for act in self.clauses.iter_mut().flat_map(|c| c.acts.iter_mut()) {
            act.for_each(&|a| {
                if let Abs::Code(l) | Abs::Made(Some(l), _) = a {
                    *l = f(*l);
                }
            });
            if let Act::CallK(l, ..) = act {
                *l = f(*l);
            }
        }
    }
}

// ----------------------------------------------------- what operations do

/// Primitive flags to effect bits. No flag: any effect.
fn prim_effects(flags: u8) -> u8 {
    if flags & runtime::CONTROL != 0 {
        CAPTURE
    } else if flags & (runtime::PURE | runtime::ALLOCATES) != 0 && flags & runtime::BLOCKS == 0 {
        0
    } else {
        WRITE | IO
    }
}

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
        "reverse!" => (0, true),
        _ => return None,
    })
}

/// What a primitive returns, where that is this call's own object.
fn fresh_result(name: &str) -> Abs {
    match name {
        "make-vector" | "vector" | "vector-copy" | "list->vector" | "make-string" | "string" | "string-copy" | "list->string"
        | "string-append" | "make-bytevector" | "bytevector-copy" | "make-hash-table" | "make-atomic-box" | "make-bitvector" => {
            Abs::Fresh
        }
        "list" | "reverse" | "reverse!" | "list-copy" | "vector->list" | "string->list" | "make-list" => Abs::FreshList,
        _ => Abs::Unknown,
    }
}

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
    "srsh/immediate",
];

/// Primcalls that change the dynamic state or capture control.
const CONTROL_OPS: &[&str] = &[
    "wind", "unwind", "push-fluid", "pop-fluid", "push-dynamic-state", "pop-dynamic-state", "fluid-set!", "abort-to-prompt",
    "call-with-current-continuation", "call/cc",
];

/// The primitive generic behind an operation, as a bit: GOOPS methods can
/// extend it, and then it may run user code.
fn generic_bit(op: &str) -> u128 {
    let name = match op {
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
        "member" | "assoc" | "sloppy-assoc" | "assoc-ref" | "delete" | "hash-ref" | "hash-set!" | "hash-remove!"
        | "hash-get-handle" | "hash-create-handle!" | "array-equal?" => "equal?",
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
}

/// The least value above both.
fn join(a: Option<Abs>, b: Abs) -> Abs {
    match (a, b) {
        (None | Some(Abs::Unset), b) => b,
        (Some(a), Abs::Unset) => a,
        (Some(a), b) if a == b => a,
        (Some(a), b) if a.is_list() && b.is_list() => Abs::FreshList,
        (Some(a), b) if (a == Abs::Fresh || a.is_list()) && (b == Abs::Fresh || b.is_list()) => Abs::Fresh,
        (Some(Abs::Made(f, xs)), Abs::Made(g, ys)) if f == g && xs.len() == ys.len() => {
            Abs::Made(f, xs.into_iter().zip(ys).map(|(x, y)| join(Some(x), y)).collect())
        }
        _ => Abs::Unknown,
    }
}

fn depth(a: &Abs) -> usize {
    match a {
        Abs::Made(_, slots) => 1 + slots.iter().map(depth).max().unwrap_or(0),
        _ => 0,
    }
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
        u
    }

    fn def(&mut self, v: Var, d: Def<'a>) {
        self.defs.entry(v).or_default().push(d);
    }

    /// The variables of `k` are parameters; from `n` on, the rest list and
    /// the keyword arguments.
    fn params(&mut self, k: Label, n: usize, rest: bool) {
        if let Cont::Kargs { vars, .. } = &self.prog.conts[k as usize] {
            for (i, &v) in vars.iter().enumerate() {
                self.def(v, Def::Is(match i {
                    _ if i < n => Abs::Param(i as u32),
                    _ if i == n && rest => Abs::Rest,
                    _ => Abs::Unknown,
                }));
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
                            self.def(v, match vs.get(i) {
                                Some(&w) if direct || i + 1 < vars.len() => Def::Var(w),
                                _ => Def::Is(Abs::Unknown),
                            });
                        }
                    }
                    _ => {
                        for (i, &v) in vars.iter().enumerate() {
                            self.def(v, if i == 0 { Def::Exp(owner, exp) } else { Def::Is(Abs::Unknown) });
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
                    let x = match d {
                        Def::Is(a) => Some(a.clone()),
                        Def::Var(w) => self.vals.get(w).cloned(),
                        Def::Exp(owner, e) => self.exp(*owner, v, e),
                    };
                    if let Some(x) = x {
                        new = Some(join(new, if depth(&x) > MAX_DEPTH { Abs::Unknown } else { x }));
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

    /// The value of expression `e`, bound to `v`; None while it depends on
    /// values not found yet.
    fn exp(&mut self, owner: Label, v: Var, e: &Exp) -> Option<Abs> {
        Some(match e {
            Exp::Const(c) if *c == EMPTY => Abs::Nil,
            Exp::Const(_) | Exp::Unspecified => Abs::Data,
            Exp::Prim(n) => Abs::Prim(static_name(n)),
            Exp::ConstFun(l) => Abs::Made(Some(*l), Vec::new()),
            Exp::Code(l) => Abs::Code(*l),
            Exp::Call { proc, .. } => match self.vals.get(proc)? {
                Abs::Prim(n) => fresh_result(n),
                Abs::Top(i) => Abs::Result(*i),
                _ => Abs::Unknown,
            },
            Exp::CallK { .. } => Abs::Unknown,
            Exp::Values(_) => Abs::Unknown,
            Exp::Primcall { name, param, args } => return self.primcall(owner, v, name, param, args),
        })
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
            "allocate-vector" | "allocate-vector/immediate" | "allocate-struct" | "make-vector" | "make-vector/immediate"
            | "box" => Abs::Fresh,
            "closure-ref" => self.slot(args[0], slot_index(param)?)?,
            "car" => self.slot(args[0], 0)?,
            "cdr" => match self.vals.get(&args[0])? {
                a if a.is_list() => Abs::FreshList,
                _ => self.slot(args[0], 1)?,
            },
            "vector-ref/immediate" => self.slot(args[0], int(param) as u32)?,
            "box-ref" => match self.vals.get(&args[0])? {
                Abs::Box(i) => Abs::Top(*i),
                _ => Abs::Unknown,
            },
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
            n => fresh_result(n),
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
            let init = init.as_ref().map(val).filter(|x| *x != Abs::Data || stored.is_empty());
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

    /// The effects of the continuations reached from `entry`. With
    /// `no_rest`, for a rest list that is empty.
    fn clause(&self, entry: Label, no_rest: bool) -> Clause {
        let mut c = Clause { rest: true, ..Clause::default() };
        let mut acts: HashSet<Act> = HashSet::default();
        let mut seen: HashSet<Label> = HashSet::default();
        let mut stack = vec![entry];
        while let Some(x) = stack.pop() {
            if !seen.insert(x) {
                continue;
            }
            let cont = &self.prog.conts[x as usize];
            match cont {
                Cont::Kargs { term: Term::Branch { op, args, kt, .. }, .. }
                    if no_rest && op == "null?" && self.vals.get(&args[0]) == Some(&Abs::Rest) =>
                {
                    stack.push(*kt)
                }
                _ => cont.succs(&mut stack),
            }
            let Cont::Kargs { term, .. } = cont else { continue };
            let vals = |vs: &[Var]| vs.iter().map(|&v| self.val(v)).collect::<Vec<_>>();
            match term {
                Term::Prompt { .. } => c.local |= CAPTURE,
                Term::Branch { op, .. } => c.generics |= generic_bit(op),
                Term::Switch { .. } | Term::Throw { .. } => {}
                Term::Continue { exp, .. } => match exp {
                    Exp::CallK { k, proc, args } => {
                        acts.insert(Act::CallK(*k, proc.map_or(Abs::Data, |p| self.val(p)), vals(args)));
                    }
                    Exp::Call { proc, args } => {
                        acts.insert(Act::Call(self.val(*proc), vals(args)));
                    }
                    Exp::Primcall { name, args, .. } => {
                        let n = name.as_str();
                        c.generics |= generic_bit(n);
                        if n == "set-cdr!" {
                            // A store that decided what the pair is
                            // (`primcall`, `slots`) leaves that true.
                            if !self.makes_pair(args[0]) {
                                acts.insert(Act::SetCdr(self.val(args[0]), self.val(args[1])));
                            }
                        } else if STORES.contains(&n) {
                            if !(n == "set-car!" || n == "vector-set!/immediate") || !self.makes_env(args[0]) {
                                acts.insert(Act::Write(self.val(args[0])));
                            }
                        } else if CONTROL_OPS.contains(&n) {
                            c.local |= CAPTURE;
                        } else if n == "call-thunk/no-inline" {
                            acts.insert(Act::Call(self.val(args[0]), Vec::new()));
                        } else if !HARMLESS.contains(&n) {
                            acts.insert(Act::Call(Abs::Prim(static_name(n)), vals(args)));
                        }
                    }
                    _ => {}
                },
            }
        }
        if c.local == 0 {
            c.acts = acts.into_iter().collect();
            let rest = if no_rest { Abs::Nil } else { Abs::FreshList };
            for a in &mut c.acts {
                a.for_each(&|a| {
                    if *a == Abs::Rest {
                        *a = rest.clone();
                    }
                });
            }
            // The order must not depend on hashing: images are compared.
            c.acts.sort_by_cached_key(|a| format!("{:?}", a));
        }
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

    fn summary(&mut self, l: Label, kentry: Option<Label>) -> Summary {
        let mut clauses = Vec::new();
        let mut at = kentry;
        while let Some(k) = at {
            at = None;
            match &self.prog.conts[k as usize] {
                Cont::Kclause { req, opt, rest, kws, kbody, kalt, .. } => {
                    let kw = !kws.is_empty();
                    let shape = |rest, c| Clause { req: *req as u32, opt: *opt as u32, rest, kw, ..c };
                    if *rest && !kw {
                        clauses.push(shape(false, self.clause(*kbody, true)));
                    }
                    clauses.push(shape(*rest, self.clause(*kbody, false)));
                    at = *kalt;
                }
                _ => clauses.push(self.clause(k, false)),
            }
        }
        let hopeless = clauses.iter().all(|c| c.acts.is_empty());
        Summary { clauses, tops: if hopeless { Vec::new() } else { self.tops.remove(&l).unwrap_or_default() } }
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
        "cache-ref" if p.len() == 4 => (!p[2].is_false(), format!("C:{}", key_text(param))),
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

/// The summary of every function of a program (before `passes::toplevel`).
pub fn analyze(prog: &Program) -> HashMap<Label, Summary> {
    let mut u = Unit::new(prog);
    u.solve();
    prog.conts
        .iter()
        .enumerate()
        .filter_map(|(l, c)| match c {
            Cont::Kfun { kentry, .. } => Some((l as Label, u.summary(l as Label, *kentry))),
            _ => None,
        })
        .collect()
}

// ------------------------------------------------------- question time half

/// What an abstract value stands for in one question. Heap values are
/// held without roots: a question is one primitive call, and collections
/// happen at polls.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Real {
    Unknown,
    Data,
    Fresh,
    FreshList,
    Nil,
    Val(u64),
    Code(u32),
    Made(Option<u32>, Rc<[Real]>),
    /// The value of a name that several imported modules bind: which one
    /// it is, the module's duplicates handlers decide.
    OneOf(Rc<[Real]>),
}

/// Steps before a question is given up (as impure): the answer must cost
/// less than the loop it is asked for.
const MAX_STEPS: usize = 500;

struct Walk {
    seen: HashSet<(u32, Option<usize>, Real, Vec<Real>)>,
    /// Functions to look at: code id, argument count (None: any),
    /// `Myself`, arguments.
    todo: Vec<(u32, Option<usize>, Real, Vec<Real>)>,
    effects: u8,
}

/// The effects of calling `proc` with any arguments, now. Stops at the
/// first one found.
pub fn effects_of(proc: Value) -> u8 {
    let mut w = Walk { seen: HashSet::default(), todo: Vec::new(), effects: 0 };
    w.call(Real::Val(proc.0), None, Vec::new());
    let mut steps = 0;
    while let (0, Some(f)) = (w.effects, w.todo.pop()) {
        steps += 1;
        if steps > MAX_STEPS {
            return UNKNOWN;
        }
        w.function(f.0, f.1, &f.2, &f.3);
    }
    w.effects
}

impl Walk {
    fn visit(&mut self, id: u32, nargs: Option<usize>, me: Real, args: Vec<Real>) {
        let f = (id, nargs, me, args);
        if !self.seen.contains(&f) {
            self.seen.insert(f.clone());
            self.todo.push(f);
        }
    }

    fn function(&mut self, id: u32, nargs: Option<usize>, me: &Real, args: &[Real]) {
        let s = &crate::code::full(id).eff;
        let takes = |c: &&Clause| match nargs {
            None => true,
            Some(n) => n >= c.req as usize && (c.rest || c.kw || n <= (c.req + c.opt) as usize),
        };
        // With a known number of arguments the first clause that takes
        // them runs; with none, the call only raises.
        let limit = if nargs.is_some() { 1 } else { usize::MAX };
        for c in s.clauses.iter().filter(takes).take(limit) {
            self.effects |= c.local;
            goops::extensions(c.generics).for_each(|g| self.generic(g));
            let real = |a: &Abs| real(a, s, me, args);
            for act in &c.acts {
                match act {
                    Act::Write(t) => self.write(real(t)),
                    Act::SetCdr(t, v) => {
                        self.write(real(t));
                        // A pair of another list would join this one's.
                        if !matches!(real(v), Real::FreshList | Real::Nil) {
                            self.effects |= WRITE;
                        }
                    }
                    Act::Call(p, xs) => self.call(real(p), Some(xs.len()), xs.iter().map(real).collect()),
                    Act::CallK(f, m, xs) => self.visit(*f, Some(xs.len()), real(m), xs.iter().map(real).collect()),
                }
                if self.effects != 0 {
                    return;
                }
            }
            for t in &s.tops {
                // (Reading a binding for the first time may load a module.)
                if matches!(variable(t), Lookup::Unknown) {
                    self.effects |= UNKNOWN;
                }
            }
        }
    }

    fn write(&mut self, target: Real) {
        if !matches!(target, Real::Fresh | Real::FreshList | Real::Nil) {
            self.effects |= WRITE;
        }
    }

    fn call(&mut self, proc: Real, nargs: Option<usize>, args: Vec<Real>) {
        match proc {
            Real::Unknown | Real::Fresh | Real::Code(_) | Real::Made(None, _) => self.effects |= UNKNOWN,
            // No procedure: the call raises.
            Real::Data | Real::FreshList | Real::Nil => {}
            Real::Made(Some(f), _) => self.visit(f, nargs, proc, args),
            Real::OneOf(ps) => ps.iter().for_each(|p| self.call(p.clone(), nargs, args.clone())),
            Real::Val(v) => {
                let v = Value(v);
                if let Some(i) = declared(v) {
                    match args.get(i) {
                        Some(f) => self.call(f.clone(), None, Vec::new()),
                        None if nargs.is_some() => {}
                        None => self.effects |= UNKNOWN,
                    }
                } else if o::is_closure(v) {
                    if nargs != Some(1) || !raises(v) {
                        self.visit(o::closure_code(v), nargs, proc, args);
                    }
                } else if o::is(v, o::T_PRIM) {
                    self.prim(o::prim_id(v), nargs, args);
                } else if o::is_struct(v) && o::header(v) & o::F_APPLICABLE != 0 {
                    if !o::is(o::get(v, 1), o::T_STRUCT) {
                        self.call(Real::Val(o::get(v, 1).0), nargs, args);
                    } else {
                        self.generic(v);
                    }
                } else if o::is_procedure(v) || o::is_struct(v) {
                    self.effects |= UNKNOWN;
                }
            }
        }
    }

    /// A call of a GOOPS generic function: any of its methods may run.
    /// Subclasses of the standard generics choose methods with code of
    /// their own.
    fn generic(&mut self, gf: Value) {
        let class = |name: &str| {
            let m = named_module(&["oop".into(), "goops".into()], false)?;
            table_ref(o::get(m, 1), o::intern(name)).map(|v| o::get(v, 0))
        };
        // Where the `methods` and `extended-by` slots are.
        let (methods, extended_by) = match Some(o::get(gf, 0)).filter(|_| o::is_struct(gf)) {
            Some(c) if class("<generic>") == Some(c) => (1, 3),
            Some(c) if class("<accessor>") == Some(c) => (2, 4),
            _ => {
                self.effects |= UNKNOWN;
                return;
            }
        };
        const PROCEDURE: usize = 2;
        const MAKE_PROCEDURE: usize = 5;
        let mut l = o::get(gf, 1 + methods);
        while o::is_pair(l) {
            let m = o::get(l, 0);
            // (A method that has this one calls `next-method`.)
            if o::get(m, 1 + MAKE_PROCEDURE) != o::FALSE {
                self.effects |= UNKNOWN;
            }
            self.call(Real::Val(o::get(m, 1 + PROCEDURE).0), None, Vec::new());
            l = o::get(l, 1);
        }
        if o::get(gf, 1 + extended_by) != o::NIL {
            self.effects |= UNKNOWN;
        }
        // With no method for the arguments:
        match class("no-applicable-method") {
            Some(other) if other != gf => self.generic(other),
            Some(_) => {}
            None => self.effects |= UNKNOWN,
        }
    }

    fn prim(&mut self, id: u16, nargs: Option<usize>, args: Vec<Real>) {
        let p = &runtime::registry().prims[id as usize];
        goops::extensions(generic_bit(p.name)).for_each(|g| self.generic(g));
        match (p.name, nargs) {
            ("values", _) => {}
            ("apply", Some(n)) if n > 1 => {
                let given = args[1..n - 1].to_vec();
                self.call(args[0].clone(), Some(given.len()).filter(|_| args[n - 1] == Real::Nil), given)
            }
            (name, Some(_)) if written_argument(name).is_some_and(|(i, _)| i < args.len()) => {
                let (i, list) = written_argument(name).unwrap();
                match args[i] {
                    Real::Fresh if list => self.effects |= WRITE,
                    _ => self.write(args[i].clone()),
                }
            }
            _ => self.effects |= prim_effects(p.flags),
        }
    }
}

/// Procedures whose only effects are those of calling one argument (its
/// index), by the word of whoever wrote them (`%calls-only!`): they fill
/// or relink objects of their own in ways the analysis cannot follow.
static DECLARED: std::sync::RwLock<Vec<(&'static o::Root, usize)>> = std::sync::RwLock::new(Vec::new());

pub fn declare(proc: Value, argument: usize) {
    DECLARED.write().unwrap().push((o::root(proc), argument));
}

fn declared(proc: Value) -> Option<usize> {
    DECLARED.read().unwrap().iter().find(|(p, _)| p.get() == proc).map(|d| d.1)
}

/// `raise-exception` of one argument never returns: what the handler does
/// belongs to whoever installed it, as for an error in a primitive.
fn raises(f: Value) -> bool {
    let name = crate::code::full(o::closure_code(f)).name;
    o::is_symbol(name)
        && o::symbol_name(name) == Some("raise-exception")
        && crate::interp::globals::globals().lookup("raise-exception") == Some(f)
}

fn real(a: &Abs, s: &crate::code::EffInfo, me: &Real, args: &[Real]) -> Real {
    let r = match a {
        Abs::Unknown | Abs::Unset => Real::Unknown,
        Abs::Data => Real::Data,
        Abs::Fresh => Real::Fresh,
        Abs::FreshList | Abs::Rest => Real::FreshList,
        Abs::Nil => Real::Nil,
        Abs::Box(_) => Real::Data,
        Abs::Code(f) => Real::Code(*f),
        Abs::Prim(n) => builtin(n).map_or(Real::Unknown, |v| Real::Val(v.0)),
        Abs::Top(i) => match variable(&s.tops[*i as usize]) {
            Lookup::Found(v) => Real::Val(v.0),
            Lookup::OneOf(vs) => Real::OneOf(vs.iter().map(|v| Real::Val(v.0)).collect()),
            Lookup::Unknown => Real::Unknown,
        },
        Abs::Result(i) => match variable(&s.tops[*i as usize]) {
            Lookup::Found(v) if o::is(v, o::T_PRIM) => {
                match fresh_result(runtime::registry().prims[o::prim_id(v) as usize].name) {
                    Abs::Fresh => Real::Fresh,
                    Abs::FreshList => Real::FreshList,
                    _ => Real::Unknown,
                }
            }
            _ => Real::Unknown,
        },
        Abs::Param(i) => args.get(*i as usize).cloned().unwrap_or(Real::Unknown),
        Abs::Myself => me.clone(),
        Abs::Slot(i) => match me {
            Real::Val(v) if o::is_closure(Value(*v)) && (*i as usize) + 1 < o::len_of(Value(*v)) => {
                Real::Val(o::get(Value(*v), 1 + *i as usize).0)
            }
            Real::Made(_, slots) => slots.get(*i as usize).cloned().unwrap_or(Real::Unknown),
            _ => Real::Unknown,
        },
        Abs::Made(f, slots) => Real::Made(*f, slots.iter().map(|x| real(x, s, me, args)).collect()),
    };
    if real_depth(&r) > MAX_DEPTH { Real::Unknown } else { r }
}

fn real_depth(r: &Real) -> usize {
    match r {
        Real::Made(_, slots) => 1 + slots.iter().map(real_depth).max().unwrap_or(0),
        _ => 0,
    }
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

enum Lookup {
    Found(Value),
    OneOf(Vec<Value>),
    /// Unbound, or only running the program's code can tell (a module binder), or there
    /// is no such module yet.
    Unknown,
}

/// The value of a top-level reference now: of the variable its cache cell
/// holds, or of the one the reference would find.
fn variable(t: &crate::code::TopRef) -> Lookup {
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
            return Lookup::Unknown;
        }
    }
    let mut values: Vec<Value> = vars.iter().map(|&v| o::get(v, 0)).filter(|&v| v != o::UNDEFINED).collect();
    match values.len() {
        0 => Lookup::Unknown,
        1 => Lookup::Found(values.pop().unwrap()),
        _ => Lookup::OneOf(values),
    }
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
