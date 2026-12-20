//! Effect summaries (section 10.6, G5).
//!
//! Before the top-level references are lowered, each function's CPS is
//! scanned for its own effects (writes, reads of mutable memory, I/O,
//! control capture) and for its callees: known functions (`callk`, constant
//! closures, itself), primitives, and procedures fetched from top-level
//! bindings. The whole-program top-level immutability pass runs alongside:
//! a binding is immutable when no `set!` targets it and it is defined at
//! most once, over every unit loaded so far. Since M6, `eval`'d
//! definitions and assignments are recorded too (`note_mutations`).
//!
//! A function's full summary is the union over its call graph, computed on
//! demand (`code::effects`): callees through immutable top-level bindings
//! are resolved to the value the binding holds at that time.
//!
//! Not tracked (documented gaps): divergence (by design); mutation through
//! the reflective module API (`variable-set!`, `module-define!` called on
//! a variable obtained at run time) outside `eval`.

use crate::ir::cps::*;
use crate::ir::sexp::Sexp;
use crate::passes::toplevel::key_text;
use crate::runtime;
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use std::sync::Mutex;

/// Writes to memory that existed before the function was entered.
pub const WRITE: u8 = 1;
/// Reads of mutable memory.
pub const READ: u8 = 2;
/// I/O or any primitive whose effects are not declared.
pub const IO: u8 = 4;
/// Control capture or dynamic-state changes (prompts, winders, fluids).
pub const CAPTURE: u8 = 8;
/// A call to a procedure the analysis cannot see.
pub const UNKNOWN: u8 = 16;

/// Effects that make a function impure (10.6). Reads are allowed.
pub const IMPURE: u8 = WRITE | IO | CAPTURE | UNKNOWN;

/// One function's own effects and its callees, by CPS label.
#[derive(Default, Debug, Clone)]
pub struct Summary {
    pub local: u8,
    pub callees: Vec<Label>,
    /// Callees fetched from top-level bindings: (cache key, binding name).
    pub tops: Vec<(String, String)>,
}

/// Names that are `set!` somewhere, and how often each name is defined.
struct TopFacts {
    assigned: HashSet<String>,
    defines: HashMap<String, u32>,
}

static FACTS: Mutex<Option<TopFacts>> = Mutex::new(None);

/// Whether the top-level binding `name` is immutable over the program so
/// far (any module: names are not split by module, which is conservative).
pub fn immutable(name: &str) -> bool {
    let g = FACTS.lock().unwrap();
    match &*g {
        None => true,
        Some(f) => !f.assigned.contains(name) && f.defines.get(name).copied().unwrap_or(0) <= 1,
    }
}

/// Primitive flags to effect bits.
pub fn prim_effects(flags: u8) -> u8 {
    if flags & runtime::CONTROL != 0 {
        CAPTURE
    } else if flags & (runtime::PURE | runtime::ALLOCATES) != 0 {
        0
    } else {
        WRITE | IO
    }
}

fn prim_named(name: &str) -> Option<u8> {
    let reg = runtime::registry();
    reg.by_name.get(name).map(|&i| prim_effects(reg.prims[i as usize].flags))
}

/// Primcalls that change the dynamic state or capture control.
const CONTROL_OPS: &[&str] = &[
    "wind", "unwind", "push-fluid", "pop-fluid", "push-dynamic-state", "pop-dynamic-state", "fluid-set!",
    "abort-to-prompt", "call-with-current-continuation", "call/cc",
];

/// Primcalls that only read or compute (not in the registry under these
/// names, or abstract forms of reads).
fn is_read(name: &str) -> bool {
    name.starts_with("scm-ref")
        || name.starts_with("word-ref")
        || name.starts_with("u64-ref")
        || name.starts_with("s64-ref")
        || name.starts_with("pointer-ref")
        || name.ends_with("-ref")
        || name.ends_with("-ref/immediate")
        || matches!(name, "car" | "cdr" | "fluid-ref" | "cache-ref" | "lookup" | "lookup-bound")
}

/// The cache cell and the name of a cached binding referenced in `fun`.
fn top_name(prim: &str, param: &Sexp, fun: Label) -> Option<(String, String)> {
    let key = super::toplevel::box_key(prim, param, fun)?;
    Some((key, key_text(&param.items()?[1])))
}

/// Analyze every function of a program (before `passes::toplevel`) and
/// record its top-level assignments and definitions.
pub fn analyze(prog: &Program) -> HashMap<Label, Summary> {
    // Definitions: var -> the expression bound to it (single-definition
    // variables only; others are unknown).
    let mut def: HashMap<Var, Option<&Exp>> = HashMap::default();
    for c in &prog.conts {
        if let Cont::Kargs { term: Term::Continue { k, exp }, .. } = c {
            if let Some(Cont::Kargs { vars, .. }) = prog.conts.get(*k as usize) {
                if vars.len() == 1 {
                    def.entry(vars[0]).and_modify(|d| *d = None).or_insert(Some(exp));
                }
            }
        }
    }
    let defn = |v: Var| def.get(&v).copied().flatten();
    // Closure conversion initializes closures, pairs and vectors it made.
    let alloc = |v: Var| matches!(defn(v), Some(Exp::Primcall { name, .. }) if name.starts_with("allocate") || name == "make-closure" || name == "cons");
    let box_of = |v: Var, fun: Label| match defn(v) {
        Some(Exp::Primcall { name, param, .. }) => top_name(name, param, fun),
        _ => None,
    };

    let mut assigned = Vec::new();
    let mut defined = Vec::new();
    let mut out = HashMap::default();
    for (l, c) in prog.conts.iter().enumerate() {
        let Cont::Kfun { self_var, .. } = c else { continue };
        let me = l as Label;
        let mut s = Summary::default();
        let mut seen: HashSet<Label> = HashSet::default();
        let mut stack = vec![me];
        let mut succ = Vec::new();
        while let Some(x) = stack.pop() {
            if !seen.insert(x) {
                continue;
            }
            let cont = &prog.conts[x as usize];
            succ.clear();
            cont.succs(&mut succ);
            stack.extend(succ.iter().copied().filter(|&y| y != me && !matches!(prog.conts[y as usize], Cont::Kfun { .. })));
            let Cont::Kargs { term, .. } = cont else { continue };
            match term {
                Term::Prompt { .. } => s.local |= CAPTURE,
                Term::Continue { exp, .. } => match exp {
                    Exp::CallK { k, .. } => s.callees.push(*k),
                    Exp::Call { proc, .. } => match defn(*proc) {
                        _ if Some(*proc) == *self_var => s.callees.push(me),
                        Some(Exp::Prim(name)) => s.local |= prim_named(name).unwrap_or(WRITE | IO),
                        Some(Exp::ConstFun(f)) => s.callees.push(*f),
                        Some(Exp::Primcall { name, param, args }) if is_box_ref(name, param) => {
                            match args.first().and_then(|&b| box_of(b, me)) {
                                Some(t) => s.tops.push(t),
                                None => s.local |= UNKNOWN,
                            }
                        }
                        _ => s.local |= UNKNOWN,
                    },
                    Exp::Primcall { name, param, args } => {
                        let n = name.as_str();
                        if n == "define!" {
                            s.local |= WRITE;
                            if let Some(Some(Exp::Const(sym))) = args.get(1).map(|&v| defn(v)) {
                                defined.push(key_text(sym));
                            }
                        } else if CONTROL_OPS.contains(&n) {
                            s.local |= CAPTURE;
                        } else if n.ends_with('!') || n.contains("-set!") {
                            // Initializing a fresh allocation is not an effect.
                            let fresh = args.first().is_some_and(|&o| alloc(o));
                            if is_box_set(n, param) {
                                if let Some((_, nm)) = args.first().and_then(|&b| box_of(b, me)) {
                                    assigned.push(nm);
                                }
                            }
                            if !fresh && !matches!(n, "cache-set!" | "cache-current-module!") {
                                s.local |= WRITE;
                            }
                        } else if is_read(n) {
                            s.local |= READ;
                        } else if let Some(e) = prim_named(n) {
                            s.local |= e;
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        s.callees.sort_unstable();
        s.callees.dedup();
        out.insert(me, s);
    }
    note_mutations(assigned, defined);
    out
}

/// Record top-level assignments and definitions (from a compiled unit, or
/// from `eval` and the module API at run time, M6). When a binding that
/// was immutable stops being so, every memoized summary that may depend
/// on it is dropped (10.6: a redefinition invalidates the facts of its
/// dependents). Summaries are asked for at run time (auto-parallelism),
/// never compiled into code, so nothing needs recompiling.
pub fn note_mutations(assigned: Vec<String>, defined: Vec<String>) {
    let mut changed = false;
    {
        let mut g = FACTS.lock().unwrap();
        let f = g.get_or_insert_with(|| TopFacts { assigned: HashSet::default(), defines: HashMap::default() });
        for a in assigned {
            let was = !f.assigned.contains(&a) && f.defines.get(&a).copied().unwrap_or(0) <= 1;
            changed |= was;
            f.assigned.insert(a);
        }
        for d in defined {
            let n = f.defines.entry(d).or_insert(0);
            *n += 1;
            changed |= *n == 2;
        }
    }
    if changed {
        crate::code::invalidate_effects();
    }
}

/// A read of a variable's value: `box-ref` (Guile 3.0.10 on), or
/// `scm-ref/immediate (box . 1)`, which `passes::toplevel` emits.
pub fn is_box_ref(name: &str, param: &Sexp) -> bool {
    matches!(name, "box-ref" | "%box-ref") || (name == "scm-ref/immediate" && is_box_field(param))
}

fn is_box_set(name: &str, param: &Sexp) -> bool {
    matches!(name, "box-set!" | "%box-set!") || (name == "scm-set!/immediate" && is_box_field(param))
}

/// `(box . 1)`: the value field of a variable.
fn is_box_field(param: &Sexp) -> bool {
    matches!(param, Sexp::List(items, Some(t)) if items.len() == 1 && matches!(&items[0], Sexp::Sym(s) if &**s == "box") && matches!(**t, Sexp::Int(1)))
}
