//! CPS as exported by `export/export.scm` (Guile's `unparse-cps` format).

use super::sexp::Sexp;

pub type Label = u32;
pub type Var = u32;

#[derive(Debug)]
pub enum Cont {
    Kfun {
        name: Sexp,
        /// The whole metadata alist (name, documentation, properties).
        props: Sexp,
        self_var: Option<Var>,
        kentry: Option<Label>,
    },
    Kclause {
        req: usize,
        opt: usize,
        rest: bool,
        /// Keyword parameters: (keyword name, body variable), and whether
        /// unknown keywords are allowed.
        kws: Vec<(String, Var)>,
        allow_other_keys: bool,
        /// Parameter names (`Program::strs`): required, optional, then
        /// the rest parameter if there is one.
        names: Box<[u32]>,
        kbody: Label,
        kalt: Option<Label>,
    },
    Kargs {
        /// Source names of `vars` (`Program::strs`).
        names: Box<[u32]>,
        vars: Vec<Var>,
        term: Term,
    },
    Kreceive {
        req: usize,
        rest: bool,
        k: Label,
    },
    Ktail,
}

#[derive(Debug)]
pub enum Term {
    Continue {
        k: Label,
        exp: Exp,
    },
    Branch {
        kf: Label,
        kt: Label,
        op: String,
        param: Sexp,
        args: Vec<Var>,
    },
    Switch {
        kf: Label,
        kts: Vec<Label>,
        arg: Var,
    },
    Prompt {
        k: Label,
        kh: Label,
        escape: bool,
        tag: Var,
    },
    Throw {
        op: String,
        param: Sexp,
        args: Vec<Var>,
    },
}

#[derive(Debug)]
pub enum Exp {
    Const(Sexp),
    Unspecified,
    Prim(String),
    ConstFun(Label),
    Code(Label),
    Call {
        proc: Var,
        args: Vec<Var>,
    },
    CallK {
        k: Label,
        proc: Option<Var>,
        args: Vec<Var>,
    },
    Primcall {
        name: String,
        param: Sexp,
        args: Vec<Var>,
    },
    Values(Vec<Var>),
}

/// One exported program: a dense label -> continuation table. Label 0 is
/// the entry function (a thunk).
#[derive(Debug)]
pub struct Program {
    pub conts: Vec<Cont>,
    /// Variables holding the value of a cached top-level or module
    /// binding, with the binding's cache key (`passes::toplevel`): call
    /// hints for the JIT.
    pub top_procs: rustc_hash::FxHashMap<Var, String>,
    /// Names and file names the debug tables refer to.
    pub strs: Vec<std::sync::Arc<str>>,
    /// Source location of a label's term (or of a `kfun`): (label, file
    /// in `strs`, line, column), sorted by label. Lines count from 0.
    pub srcs: Vec<(Label, u32, u32, u32)>,
}

impl Program {
    pub fn src(&self, l: Label) -> Option<(u32, u32, u32)> {
        let i = self.srcs.binary_search_by_key(&l, |s| s.0).ok()?;
        let s = self.srcs[i];
        Some((s.1, s.2, s.3))
    }
}

/// Interner for `Program::strs` while parsing.
#[derive(Default)]
struct Strs {
    list: Vec<std::sync::Arc<str>>,
    index: rustc_hash::FxHashMap<std::sync::Arc<str>, u32>,
}
impl Strs {
    fn id(&mut self, s: &str) -> u32 {
        if let Some(&i) = self.index.get(s) {
            return i;
        }
        let a: std::sync::Arc<str> = s.into();
        self.list.push(a.clone());
        self.index.insert(a, self.list.len() as u32 - 1);
        self.list.len() as u32 - 1
    }
    /// Names of a parameter list; `#f` and other non-symbols are "_".
    fn names(&mut self, vs: &[Sexp]) -> Box<[u32]> {
        vs.iter().map(|v| self.id(v.sym().unwrap_or("_"))).collect()
    }
}

type R<T> = Result<T, String>;

fn items(v: &Sexp) -> R<&[Sexp]> {
    v.items().ok_or_else(|| format!("expected list, got {:?}", v))
}
fn int(v: &Sexp) -> R<u32> {
    match v {
        Sexp::Int(i) if *i >= 0 => Ok(*i as u32),
        _ => Err(format!("expected index, got {:?}", v)),
    }
}
fn opt_int(v: &Sexp) -> R<Option<u32>> {
    if v.is_false() { Ok(None) } else { int(v).map(Some) }
}
fn sym(v: &Sexp) -> R<String> {
    v.sym()
        .map(|s| s.to_string())
        .ok_or_else(|| format!("expected symbol, got {:?}", v))
}
fn vars(vs: &[Sexp]) -> R<Vec<Var>> {
    vs.iter().map(int).collect()
}

/// Parse `(program (label . cont) ...)`.
pub fn parse_program(form: &Sexp) -> R<Program> {
    let parts = items(form)?;
    if parts.first().and_then(|h| h.sym()) != Some("program") {
        return Err("expected (program ...)".into());
    }
    let mut conts: Vec<Option<Cont>> = Vec::new();
    let mut strs = Strs::default();
    let mut srcs = Vec::new();
    for entry in &parts[1..] {
        let e = items(entry)?;
        if e[0].sym() == Some("sources") {
            // (sources "file" (label line column) ... "file" ...)
            let mut file = 0;
            for x in &e[1..] {
                match x {
                    Sexp::Str(f) => file = strs.id(f),
                    _ => {
                        let x = items(x)?;
                        srcs.push((int(&x[0])?, file, int(&x[1])?, int(&x[2])?));
                    }
                }
            }
            continue;
        }
        let label = int(&e[0])? as usize;
        let cont = parse_cont(&e[1..], &mut strs)?;
        if conts.len() <= label {
            conts.resize_with(label + 1, || None);
        }
        conts[label] = Some(cont);
    }
    let conts = conts
        .into_iter()
        .enumerate()
        .map(|(i, c)| c.ok_or_else(|| format!("missing label {}", i)))
        .collect::<R<Vec<_>>>()?;
    srcs.sort();
    Ok(Program { conts, top_procs: Default::default(), strs: strs.list, srcs })
}

fn parse_cont(p: &[Sexp], strs: &mut Strs) -> R<Cont> {
    let head = sym(&p[0])?;
    Ok(match head.as_str() {
        "kfun" => {
            // (kfun meta self ktail kentry)
            let mut name = Sexp::Bool(false);
            if let Some(meta) = p[1].items() {
                for m in meta {
                    if let Some((k, v)) = m.pair() {
                        if k.sym() == Some("name") {
                            name = v;
                        }
                    }
                }
            }
            Cont::Kfun {
                name,
                props: p[1].clone(),
                self_var: opt_int(&p[2])?,
                kentry: opt_int(&p[4])?,
            }
        }
        "kclause" => {
            // (kclause (req opt rest kw allow-other-keys?) kbody [kalt])
            let a = items(&p[1])?;
            Cont::Kclause {
                req: items(&a[0])?.len(),
                opt: items(&a[1])?.len(),
                rest: !a[2].is_false(),
                kws: items(&a[3])?
                    .iter()
                    .map(|k| {
                        let k = items(k)?;
                        let name = match &k[0] {
                            Sexp::Keyword(n) => n.to_string(),
                            other => return Err(format!("expected keyword, got {:?}", other)),
                        };
                        Ok((name, int(&k[2])?))
                    })
                    .collect::<R<Vec<_>>>()?,
                allow_other_keys: !a[4].is_false(),
                names: {
                    let mut n = items(&a[0])?.to_vec();
                    n.extend_from_slice(items(&a[1])?);
                    if !a[2].is_false() {
                        n.push(a[2].clone());
                    }
                    strs.names(&n)
                },
                kbody: int(&p[2])?,
                kalt: if p.len() > 3 { Some(int(&p[3])?) } else { None },
            }
        }
        "kargs" => Cont::Kargs {
            names: strs.names(items(&p[1])?),
            vars: vars(items(&p[2])?)?,
            term: parse_term(&p[3])?,
        },
        "kreceive" => Cont::Kreceive {
            req: items(&p[1])?.len(),
            rest: !p[2].is_false(),
            k: int(&p[3])?,
        },
        "ktail" => Cont::Ktail,
        _ => return Err(format!("unknown continuation {}", head)),
    })
}

fn parse_term(v: &Sexp) -> R<Term> {
    let p = items(v)?;
    let head = sym(&p[0])?;
    Ok(match head.as_str() {
        "continue" => Term::Continue {
            k: int(&p[1])?,
            exp: parse_exp(&p[2])?,
        },
        "branch" => Term::Branch {
            kf: int(&p[1])?,
            kt: int(&p[2])?,
            op: sym(&p[3])?,
            param: p[4].clone(),
            args: vars(&p[5..])?,
        },
        "switch" => Term::Switch {
            kf: int(&p[1])?,
            kts: vars(items(&p[2])?)?,
            arg: int(&p[3])?,
        },
        "prompt" => Term::Prompt {
            k: int(&p[1])?,
            kh: int(&p[2])?,
            escape: !p[3].is_false(),
            tag: int(&p[4])?,
        },
        "throw" => Term::Throw {
            op: sym(&p[1])?,
            param: p[2].clone(),
            args: vars(&p[3..])?,
        },
        _ => return Err(format!("unknown term {}", head)),
    })
}

fn parse_exp(v: &Sexp) -> R<Exp> {
    let p = items(v)?;
    let head = sym(&p[0])?;
    Ok(match head.as_str() {
        "const" => Exp::Const(p[1].clone()),
        "unspecified" => Exp::Unspecified,
        "prim" => Exp::Prim(sym(&p[1])?),
        "const-fun" => Exp::ConstFun(int(&p[1])?),
        "code" => Exp::Code(int(&p[1])?),
        "call" => Exp::Call {
            proc: int(&p[1])?,
            args: vars(&p[2..])?,
        },
        "callk" => Exp::CallK {
            k: int(&p[1])?,
            proc: opt_int(&p[2])?,
            args: vars(&p[3..])?,
        },
        "primcall" => Exp::Primcall {
            name: sym(&p[1])?,
            param: p[2].clone(),
            args: vars(&p[3..])?,
        },
        "values" => Exp::Values(vars(&p[1..])?),
        "fun" | "rec" => return Err(format!("unexpected higher-order CPS: {}", head)),
        _ => return Err(format!("unknown expression {}", head)),
    })
}

impl Cont {
    /// Successor labels within the function.
    pub fn succs(&self, out: &mut Vec<Label>) {
        match self {
            Cont::Kfun { kentry, .. } => out.extend(kentry.iter()),
            Cont::Kclause { kbody, kalt, .. } => {
                out.push(*kbody);
                out.extend(kalt.iter());
            }
            Cont::Kreceive { k, .. } => out.push(*k),
            Cont::Ktail => {}
            Cont::Kargs { term, .. } => match term {
                Term::Continue { k, .. } => out.push(*k),
                Term::Branch { kf, kt, .. } => out.extend([*kf, *kt]),
                Term::Switch { kf, kts, .. } => {
                    out.push(*kf);
                    out.extend(kts.iter())
                }
                Term::Prompt { k, kh, .. } => out.extend([*k, *kh]),
                Term::Throw { .. } => {}
            },
        }
    }
}

impl Term {
    /// Variables the term reads.
    pub fn uses(&self, out: &mut Vec<Var>) {
        match self {
            Term::Continue { exp, .. } => match exp {
                Exp::Call { proc, args } => {
                    out.push(*proc);
                    out.extend(args)
                }
                Exp::CallK { proc, args, .. } => {
                    out.extend(proc.iter());
                    out.extend(args)
                }
                Exp::Primcall { args, .. } => out.extend(args),
                Exp::Values(vs) => out.extend(vs),
                _ => {}
            },
            Term::Branch { args, .. } => out.extend(args),
            Term::Switch { arg, .. } => out.push(*arg),
            Term::Prompt { tag, .. } => out.push(*tag),
            Term::Throw { args, .. } => out.extend(args),
        }
    }
}

impl Program {
    /// For each continuation, the function (its `Kfun` label) it belongs to.
    pub fn owners(&self) -> Vec<Label> {
        let mut owner = vec![Label::MAX; self.conts.len()];
        let mut succ = Vec::new();
        for (l, c) in self.conts.iter().enumerate() {
            if !matches!(c, Cont::Kfun { .. }) {
                continue;
            }
            let me = l as Label;
            let mut stack = vec![me];
            while let Some(x) = stack.pop() {
                if owner[x as usize] != Label::MAX {
                    continue;
                }
                owner[x as usize] = me;
                succ.clear();
                self.conts[x as usize].succs(&mut succ);
                stack.extend(succ.iter().copied().filter(|&y| !matches!(self.conts[y as usize], Cont::Kfun { .. })));
            }
        }
        owner
    }
}
