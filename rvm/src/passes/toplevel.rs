//! Lower Guile's top-level and module-reference primcalls into calls to
//! the kernel's Scheme procedures (`runtime/kernel.scm`), behind
//! per-site caches.
//!
//! Resolving a name goes through the module system, which is Scheme code
//! (boot-9.scm) and may call module binders, so it cannot be a Rust
//! primitive (section 3: natives never call back into Scheme). Each
//! resolution happens once per name and function: the result is kept in
//! a cache cell (`cache-ref` / `cache-set!`, which the backend implements
//! as cells private to the compilation unit). Guile's compiler shares
//! one cell per name in the unit; its evaluator resolves each reference
//! when it first runs. A cell per function keeps what both agree on (a
//! reference that ran keeps its variable) and gives the evaluator's
//! answer where they differ: a procedure first entered after the module
//! gained an import (`use-modules` in the middle of a file) sees the new
//! binding (tests/diff/imports-late.scm).
//!
//!   (cached-toplevel-box (scope name bound?))
//!     => cache hit: the cached variable
//!        miss: (%rvm-toplevel-box <module of scope> 'name bound?), cached
//!   (cached-module-box (module name public? bound?))
//!     => same, with (%rvm-module-box 'module 'name public? bound?)
//!   (define! mod sym)          => (%rvm-define! mod sym)
//!   (lookup mod sym)           => (%rvm-lookup mod sym #f)
//!   (lookup-bound mod sym)     => (%rvm-lookup mod sym #t)
//!   (lookup-bound-public (module name))  => (%rvm-module-box 'module 'name #t #t)
//!   (lookup-bound-private (module name)) => (%rvm-module-box 'module 'name #f #t)
//!   (cache-current-module! (scope) mod)  => (cache-set! "M:scope" mod)

use crate::ir::cps::*;
use crate::ir::sexp::Sexp;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Set while compiling runtime/kernel.scm, which defines the kernel
/// procedures this pass targets: its own top-level references go straight
/// to the root module's variables (Rust primitives) instead.
pub static KERNEL_MODE: AtomicBool = AtomicBool::new(false);

fn target(name: &'static str) -> &'static str {
    if !KERNEL_MODE.load(Relaxed) {
        return name;
    }
    match name {
        "%rvm-toplevel-box" | "%rvm-lookup" | "%rvm-define!" => "%rvm-root-variable",
        "%rvm-module-box" => "%rvm-root-module-variable",
        n => n,
    }
}

/// Key text of a cache, for the backend's per-unit cache cells.
pub fn key_text(s: &Sexp) -> String {
    let mut out = String::new();
    fn go(s: &Sexp, out: &mut String) {
        match s {
            Sexp::Int(i) => out.push_str(&i.to_string()),
            Sexp::Sym(x) => out.push_str(x),
            Sexp::Bool(b) => out.push_str(if *b { "#t" } else { "#f" }),
            Sexp::List(items, tail) => {
                out.push('(');
                for (i, x) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(' ');
                    }
                    go(x, out);
                }
                if let Some(t) = tail {
                    out.push_str(" . ");
                    go(t, out);
                }
                out.push(')');
            }
            other => out.push_str(&format!("{:?}", other)),
        }
    }
    go(s, &mut out);
    out
}

/// Cache key of a `cached-toplevel-box` / `cached-module-box` primcall
/// in function `fun`.
pub fn box_key(name: &str, param: &Sexp, fun: Label) -> Option<String> {
    let p = param.items()?;
    match name {
        "cached-toplevel-box" if p.len() >= 2 => Some(format!("T:{}:{}@{}", key_text(&p[0]), key_text(&p[1]), fun)),
        "cached-module-box" => Some(format!("B:{}@{}", key_text(param), fun)),
        _ => None,
    }
}

/// A read of a variable's value: `box-ref`, or `scm-ref/immediate (box . 1)`,
/// which `module_prim` emits.
fn is_box_ref(name: &str, param: &Sexp) -> bool {
    let value_field = || param.pair().is_some_and(|(b, i)| b.sym() == Some("box") && i.int() == Some(1));
    name == "box-ref" || (name == "scm-ref/immediate" && value_field())
}

/// Record which variables hold the value of a cached binding (the box,
/// then `box-ref` of it).
fn find_top_procs(prog: &mut Program) {
    let mut boxes: rustc_hash::FxHashMap<Var, String> = Default::default();
    let first_var = |prog: &Program, k: Label| match prog.conts.get(k as usize) {
        Some(Cont::Kargs { vars, .. }) if vars.len() == 1 => Some(vars[0]),
        _ => None,
    };
    let owners = prog.owners();
    for (l, c) in prog.conts.iter().enumerate() {
        if let Cont::Kargs { term: Term::Continue { k, exp: Exp::Primcall { name, param, .. } }, .. } = c {
            if let (Some(key), Some(v)) = (box_key(name, param, owners[l]), first_var(prog, *k)) {
                boxes.insert(v, key);
            }
        }
    }
    let mut procs: rustc_hash::FxHashMap<Var, String> = Default::default();
    for c in &prog.conts {
        if let Cont::Kargs { term: Term::Continue { k, exp: Exp::Primcall { name, param, args } }, .. } = c {
            if args.len() == 1 && is_box_ref(name, param) {
                if let (Some(key), Some(v)) = (boxes.get(&args[0]), first_var(prog, *k)) {
                    procs.insert(v, key.clone());
                }
            }
        }
    }
    prog.top_procs = procs;
}

pub fn run(prog: &mut Program) {
    find_top_procs(prog);
    let mut max_var: Var = 0;
    for c in &prog.conts {
        if let Cont::Kargs { vars, term, .. } = c {
            for &v in vars {
                max_var = max_var.max(v);
            }
            let mut uses = Vec::new();
            term.uses(&mut uses);
            for v in uses {
                max_var = max_var.max(v);
            }
        }
        if let Cont::Kfun { self_var: Some(v), .. } = c {
            max_var = max_var.max(*v);
        }
    }
    let n = prog.conts.len();
    let owners = prog.owners();
    let mut b = Lower { conts: Vec::new(), base: n as Label, next_var: max_var + 1, fun: 0 };
    for l in 0..n {
        b.fun = owners[l];
        let rewrite = match &prog.conts[l] {
            Cont::Kargs {
                term:
                    Term::Continue {
                        k,
                        exp: Exp::Primcall { name, param, args },
                    },
                ..
            } => b.lower(name, param, args, *k),
            // A primitive outside (guile) (reify-primitives'
            // primitive-module): a private module box, then its value.
            Cont::Kargs {
                term: Term::Continue { k, exp: Exp::Prim(name) },
                ..
            } => primitive_module(name).map(|m| b.module_prim(m, name, *k)),
            _ => None,
        };
        if let Some(term) = rewrite {
            if let Cont::Kargs { term: t, .. } = &mut prog.conts[l] {
                *t = term;
            }
        }
    }
    prog.conts.extend(b.conts);
}

struct Lower {
    conts: Vec<Cont>,
    base: Label,
    next_var: Var,
    /// The function of the continuation being lowered.
    fun: Label,
}

enum Arg {
    Var(Var),
    Const(Sexp),
}

impl Lower {
    /// A primitive outside (guile): a private module box, then its value.
    fn module_prim(&mut self, m: &[&str], name: &str, k: Label) -> Term {
        let bx = self.var();
        let kref = self.add(Cont::Kargs {
            names: Default::default(),
            vars: vec![bx],
            term: Term::Continue {
                k,
                exp: Exp::Primcall {
                    name: "scm-ref/immediate".into(),
                    param: Sexp::List(vec![Sexp::Sym("box".into())], Some(Box::new(Sexp::Int(1)))),
                    args: vec![bx],
                },
            },
        });
        let modname = Sexp::List(m.iter().map(|s| Sexp::Sym((*s).into())).collect(), None);
        let param = Sexp::List(vec![modname, Sexp::Sym(name.into()), Sexp::Bool(false), Sexp::Bool(true)], None);
        self.lower("cached-module-box", &param, &[], kref).unwrap()
    }

    fn var(&mut self) -> Var {
        self.next_var += 1;
        self.next_var - 1
    }
    fn add(&mut self, c: Cont) -> Label {
        self.conts.push(c);
        self.base + self.conts.len() as Label - 1
    }

    /// Build: evaluate `args` (constants bound first), call the kernel
    /// procedure `proc_`, receive one value, then run `after(result)`.
    /// Returns the term that starts it.
    fn call(&mut self, proc_: &'static str, args: Vec<Arg>, after: impl FnOnce(&mut Self, Var) -> Term) -> Term {
        // Continuations are built back to front.
        let r = self.var();
        let after_term = after(self, r);
        let krecv_body = self.add(Cont::Kargs { names: Default::default(), vars: vec![r], term: after_term });
        let krecv = self.add(Cont::Kreceive { req: 1, rest: false, k: krecv_body });
        let mut argv = Vec::new();
        let mut consts = Vec::new();
        for a in args {
            match a {
                Arg::Var(v) => argv.push(v),
                Arg::Const(s) => {
                    let v = self.var();
                    argv.push(v);
                    consts.push((v, Exp::Const(s)));
                }
            }
        }
        let p = self.var();
        consts.push((p, Exp::Prim(target(proc_).to_string())));
        // The last binding performs the call.
        let mut term = Term::Continue {
            k: krecv,
            exp: Exp::Call { proc: p, args: argv },
        };
        for (v, exp) in consts.into_iter().rev() {
            let l = self.add(Cont::Kargs { names: Default::default(), vars: vec![v], term });
            term = Term::Continue { k: l, exp };
        }
        term
    }

    /// `cache-ref key`, and if it holds a heap object continue to `k`
    /// with it; else run `miss` (which must end by continuing to `k` with
    /// the value it computed and caching it).
    fn cached(&mut self, key: &str, k: Label, miss: impl FnOnce(&mut Self, Box<dyn Fn(&mut Self, Var) -> Term>) -> Term) -> Term {
        let c = self.var();
        let hit = self.add(Cont::Kargs {
            names: Default::default(),
            vars: vec![],
            term: Term::Continue { k, exp: Exp::Values(vec![c]) },
        });
        let key_s = key.to_string();
        let finish: Box<dyn Fn(&mut Self, Var) -> Term> = Box::new(move |me: &mut Self, v: Var| {
            let done = me.add(Cont::Kargs {
            names: Default::default(),
                vars: vec![],
                term: Term::Continue { k, exp: Exp::Values(vec![v]) },
            });
            Term::Continue {
                k: done,
                exp: Exp::Primcall {
                    name: "cache-set!".into(),
                    param: Sexp::Str(key_s.clone().into()),
                    args: vec![v],
                },
            }
        });
        let miss_term = miss(self, finish);
        let miss_l = self.add(Cont::Kargs { names: Default::default(), vars: vec![], term: miss_term });
        let test = self.add(Cont::Kargs {
            names: Default::default(),
            vars: vec![c],
            term: Term::Branch {
                kf: miss_l,
                kt: hit,
                op: "heap-object?".into(),
                param: Sexp::Bool(false),
                args: vec![c],
            },
        });
        Term::Continue {
            k: test,
            exp: Exp::Primcall {
                name: "cache-ref".into(),
                param: Sexp::Str(key.to_string().into()),
                args: vec![],
            },
        }
    }

    fn lower(&mut self, name: &str, param: &Sexp, args: &[Var], k: Label) -> Option<Term> {
        let items = |p: &Sexp| p.items().map(|x| x.to_vec()).unwrap_or_default();
        let kont = |_: &mut Self, v: Var| Term::Continue { k, exp: Exp::Values(vec![v]) };
        Some(match name {
            // GOOPS's `class-of`: `%class-of` answers from Rust; for a
            // class Scheme makes on demand it gives #f, and the primitive
            // is called, which redirects to its slow path.
            "class-of" if args.len() == 1 => {
                let (c, p, r) = (self.var(), self.var(), self.var());
                let after = kont(self, r);
                let body = self.add(Cont::Kargs { names: Default::default(), vars: vec![r], term: after });
                let krecv = self.add(Cont::Kreceive { req: 1, rest: false, k: body });
                let kcall = self.add(Cont::Kargs {
            names: Default::default(),
                    vars: vec![p],
                    term: Term::Continue { k: krecv, exp: Exp::Call { proc: p, args: vec![args[0]] } },
                });
                let slow_term = self.module_prim(&["oop", "goops"], "class-of", kcall);
                let slow = self.add(Cont::Kargs { names: Default::default(), vars: vec![], term: slow_term });
                let fast_term = kont(self, c);
                let fast = self.add(Cont::Kargs { names: Default::default(), vars: vec![], term: fast_term });
                let test = self.add(Cont::Kargs {
            names: Default::default(),
                    vars: vec![c],
                    term: Term::Branch { kf: slow, kt: fast, op: "heap-object?".into(), param: Sexp::Bool(false), args: vec![c] },
                });
                Term::Continue {
                    k: test,
                    exp: Exp::Primcall { name: "%class-of".into(), param: Sexp::Bool(false), args: vec![args[0]] },
                }
            }
            "cached-toplevel-box" => {
                let p = items(param);
                let (scope, sym, bound) = (p[0].clone(), p[1].clone(), p[2].clone());
                let scope_key = format!("M:{}", key_text(&scope));
                let key = box_key(name, param, self.fun).unwrap();
                self.cached(&key, k, move |me, finish| {
                    // Module of the scope, then the call.
                    let m = me.var();
                    let call = me.call(
                        "%rvm-toplevel-box",
                        vec![Arg::Var(m), Arg::Const(sym), Arg::Const(bound)],
                        |me, r| finish(me, r),
                    );
                    let lm = me.add(Cont::Kargs { names: Default::default(), vars: vec![m], term: call });
                    Term::Continue {
                        k: lm,
                        exp: Exp::Primcall {
                            name: "cache-ref".into(),
                            param: Sexp::Str(scope_key.into()),
                            args: vec![],
                        },
                    }
                })
            }
            "cached-module-box" => {
                let p = items(param);
                let (module, sym, public, bound) = (p[0].clone(), p[1].clone(), p[2].clone(), p[3].clone());
                let key = box_key(name, param, self.fun).unwrap();
                self.cached(&key, k, move |me, finish| {
                    me.call(
                        "%rvm-module-box",
                        vec![Arg::Const(module), Arg::Const(sym), Arg::Const(public), Arg::Const(bound)],
                        |me, r| finish(me, r),
                    )
                })
            }
            "lookup-bound-public" | "lookup-bound-private" => {
                let p = items(param);
                let public = Sexp::Bool(name == "lookup-bound-public");
                self.call(
                    "%rvm-module-box",
                    vec![Arg::Const(p[0].clone()), Arg::Const(p[1].clone()), Arg::Const(public), Arg::Const(Sexp::Bool(true))],
                    kont,
                )
            }
            "define!" => self.call("%rvm-define!", vec![Arg::Var(args[0]), Arg::Var(args[1])], kont),
            "lookup" | "lookup-bound" => self.call(
                "%rvm-lookup",
                vec![Arg::Var(args[0]), Arg::Var(args[1]), Arg::Const(Sexp::Bool(name == "lookup-bound"))],
                kont,
            ),
            "cache-current-module!" => {
                let p = items(param);
                Term::Continue {
                    k,
                    exp: Exp::Primcall {
                        name: "cache-set!".into(),
                        param: Sexp::Str(format!("M:{}", key_text(&p[0])).into()),
                        args: args.to_vec(),
                    },
                }
            }
            "cache-ref" | "cache-set!" if !matches!(param, Sexp::Str(_)) => Term::Continue {
                k,
                exp: Exp::Primcall {
                    name: name.into(),
                    param: Sexp::Str(format!("C:{}", key_text(param)).into()),
                    args: args.to_vec(),
                },
            },
            _ => return None,
        })
    }
}

/// The module of a Guile primitive that is not in (guile), as in
/// language/cps/reify-primitives.scm.
fn primitive_module(name: &str) -> Option<&'static [&'static str]> {
    const BV: &[&str] = &["rnrs", "bytevectors"];
    Some(match name {
        "bytevector?" | "bytevector-length" | "bytevector-u8-ref" | "bytevector-u8-set!" | "bytevector-s8-ref"
        | "bytevector-s8-set!" => BV,
        n if n.starts_with("bytevector-")
            && (n.contains("16") || n.contains("32") || n.contains("64") || n.contains("ieee")) =>
        {
            BV
        }
        "atomic-box?" | "make-atomic-box" | "atomic-box-ref" | "atomic-box-set!" | "atomic-box-swap!"
        | "atomic-box-compare-and-swap!" => &["ice-9", "atomic"],
        "current-thread" => &["ice-9", "threads"],
        "class-of" => &["oop", "goops"],
        n if n.ends_with("vector-ref") || n.ends_with("vector-set!") => {
            let p = &n[..n.find("vector").unwrap()];
            if matches!(p, "u8" | "s8" | "u16" | "s16" | "u32" | "s32" | "u64" | "s64" | "f32" | "f64") {
                &["srfi", "srfi-4"]
            } else {
                return None;
            }
        }
        _ => return None,
    })
}
