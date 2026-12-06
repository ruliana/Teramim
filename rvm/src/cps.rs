//! CPS as exported by `export/export.scm` (Guile's `unparse-cps` format).

use crate::value::*;

pub type Label = u32;
pub type Var = u32;

#[derive(Debug)]
pub enum Cont {
    Kfun {
        name: Value,
        self_var: Option<Var>,
        ktail: Label,
        kentry: Option<Label>,
    },
    Kclause {
        req: usize,
        opt: usize,
        rest: bool,
        kw: bool,
        kbody: Label,
        kalt: Option<Label>,
    },
    Kargs {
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
        param: Value,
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
        param: Value,
        args: Vec<Var>,
    },
}

#[derive(Debug)]
pub enum Exp {
    Const(Value),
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
        param: Value,
        args: Vec<Var>,
    },
    Values(Vec<Var>),
}

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", crate::printer::to_string(*self, true))
    }
}

/// One exported program: a dense label -> continuation table. Label 0 is
/// the entry function (a thunk).
pub struct Program {
    pub conts: Vec<Cont>,
}

type R<T> = Result<T, String>;

fn items(v: Value) -> R<Vec<Value>> {
    list_to_vec(v).ok_or_else(|| format!("expected list, got {:?}", v))
}
fn int(v: Value) -> R<u32> {
    if v.is_fix() && v.fix_val() >= 0 {
        Ok(v.fix_val() as u32)
    } else {
        Err(format!("expected index, got {:?}", v))
    }
}
fn opt_int(v: Value) -> R<Option<u32>> {
    if v == FALSE {
        Ok(None)
    } else {
        int(v).map(Some)
    }
}
fn sym(v: Value) -> R<String> {
    symbol_name(v)
        .map(|s| s.to_string())
        .ok_or_else(|| format!("expected symbol, got {:?}", v))
}
fn vars(vs: &[Value]) -> R<Vec<Var>> {
    vs.iter().map(|&v| int(v)).collect()
}

/// Parse `(program (label . cont) ...)`.
pub fn parse_program(form: Value) -> R<Program> {
    let parts = items(form)?;
    if parts.first().and_then(|&h| symbol_name(h)) != Some("program") {
        return Err("expected (program ...)".into());
    }
    let mut conts: Vec<Option<Cont>> = Vec::new();
    for &entry in &parts[1..] {
        let label = int(car(entry).ok_or("bad entry")?)? as usize;
        let cont = parse_cont(cdr(entry).unwrap())?;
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
    Ok(Program { conts })
}

fn parse_cont(v: Value) -> R<Cont> {
    let p = items(v)?;
    let head = sym(p[0])?;
    Ok(match head.as_str() {
        "kfun" => {
            // (kfun meta self ktail kentry)
            let meta = p[1];
            let mut name = FALSE;
            for m in list_to_vec(meta).unwrap_or_default() {
                if car(m).and_then(symbol_name) == Some("name") {
                    name = cdr(m).unwrap();
                }
            }
            Cont::Kfun {
                name,
                self_var: opt_int(p[2])?,
                ktail: int(p[3])?,
                kentry: opt_int(p[4])?,
            }
        }
        "kclause" => {
            // (kclause (req opt rest kw allow-other-keys?) kbody [kalt])
            let a = items(p[1])?;
            Cont::Kclause {
                req: items(a[0])?.len(),
                opt: items(a[1])?.len(),
                rest: a[2] != FALSE,
                kw: a[3] != NIL,
                kbody: int(p[2])?,
                kalt: if p.len() > 3 { Some(int(p[3])?) } else { None },
            }
        }
        "kargs" => {
            // (kargs names syms term)
            Cont::Kargs {
                vars: vars(&items(p[2])?)?,
                term: parse_term(p[3])?,
            }
        }
        "kreceive" => Cont::Kreceive {
            req: items(p[1])?.len(),
            rest: p[2] != FALSE,
            k: int(p[3])?,
        },
        "ktail" => Cont::Ktail,
        _ => return Err(format!("unknown continuation {}", head)),
    })
}

fn parse_term(v: Value) -> R<Term> {
    let p = items(v)?;
    let head = sym(p[0])?;
    Ok(match head.as_str() {
        "continue" => Term::Continue {
            k: int(p[1])?,
            exp: parse_exp(p[2])?,
        },
        "branch" => Term::Branch {
            kf: int(p[1])?,
            kt: int(p[2])?,
            op: sym(p[3])?,
            param: p[4],
            args: vars(&p[5..])?,
        },
        "switch" => Term::Switch {
            kf: int(p[1])?,
            kts: vars(&items(p[2])?)?,
            arg: int(p[3])?,
        },
        "prompt" => Term::Prompt {
            k: int(p[1])?,
            kh: int(p[2])?,
            escape: p[3] != FALSE,
            tag: int(p[4])?,
        },
        "throw" => Term::Throw {
            op: sym(p[1])?,
            param: p[2],
            args: vars(&p[3..])?,
        },
        _ => return Err(format!("unknown term {}", head)),
    })
}

fn parse_exp(v: Value) -> R<Exp> {
    let p = items(v)?;
    let head = sym(p[0])?;
    Ok(match head.as_str() {
        "const" => Exp::Const(p[1]),
        "unspecified" => Exp::Unspecified,
        "prim" => Exp::Prim(sym(p[1])?),
        "const-fun" => Exp::ConstFun(int(p[1])?),
        "code" => Exp::Code(int(p[1])?),
        "call" => Exp::Call {
            proc: int(p[1])?,
            args: vars(&p[2..])?,
        },
        "callk" => Exp::CallK {
            k: int(p[1])?,
            proc: opt_int(p[2])?,
            args: vars(&p[3..])?,
        },
        "primcall" => Exp::Primcall {
            name: sym(p[1])?,
            param: p[2],
            args: vars(&p[3..])?,
        },
        "values" => Exp::Values(vars(&p[1..])?),
        "fun" | "rec" => return Err(format!("unexpected higher-order CPS: {}", head)),
        _ => return Err(format!("unknown expression {}", head)),
    })
}
