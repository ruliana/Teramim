//! CPS -> register bytecode.
//!
//! Slot assignment (milestone 1, no reuse yet): slot 0 = closure, slots
//! 1..=n = the arguments bound by the entry clause(s), then one slot per
//! remaining CPS variable, then one scratch slot used by parallel moves.

use crate::bytecode::*;
use crate::cps::*;
use crate::value::*;
use std::collections::HashMap;
use std::sync::atomic::AtomicU32;

type R<T> = Result<T, String>;

/// What the compiler needs from the VM.
pub trait Env {
    fn builtin(&self, name: &str) -> Option<Value>;
    fn toplevel_var(&mut self, name: Value) -> Value;
}

/// Compile a program; returns its functions (indices starting at `base`)
/// and the function index of its entry thunk.
pub fn compile_program(prog: &Program, base: u32, env: &mut dyn Env) -> R<(Vec<Func>, u32)> {
    // Number all functions.
    let mut fun_labels: Vec<Label> = prog
        .conts
        .iter()
        .enumerate()
        .filter(|(_, c)| matches!(c, Cont::Kfun { .. }))
        .map(|(l, _)| l as Label)
        .collect();
    fun_labels.sort();
    let fid: HashMap<Label, u32> = fun_labels
        .iter()
        .enumerate()
        .map(|(i, &l)| (l, base + i as u32))
        .collect();
    let mut const_funs: HashMap<Label, Value> = HashMap::new();
    let mut funcs = Vec::new();
    for &l in &fun_labels {
        let mut fc = FnC::new(prog, l, &fid, &mut const_funs, env);
        funcs.push(
            fc.compile()
                .map_err(|e| format!("in function at label {}: {}", l, e))?,
        );
    }
    let entry = *fid.get(&0).ok_or("program has no entry function")?;
    Ok((funcs, entry))
}

struct FnC<'a> {
    prog: &'a Program,
    kfun: Label,
    fid: &'a HashMap<Label, u32>,
    const_funs: &'a mut HashMap<Label, Value>,
    env: &'a mut dyn Env,
    labels: Vec<Label>,
    slot: HashMap<Var, S>,
    nslots: u32,
    scratch: S,
    max_out: u32,
    code: Vec<I>,
    label_pc: HashMap<Label, u32>,
    next_label: Option<Label>,
}

fn succs(c: &Cont, out: &mut Vec<Label>) {
    match c {
        Cont::Kfun { ktail, kentry, .. } => {
            out.push(*ktail);
            out.extend(kentry.iter());
        }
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

impl<'a> FnC<'a> {
    fn new(
        prog: &'a Program,
        kfun: Label,
        fid: &'a HashMap<Label, u32>,
        const_funs: &'a mut HashMap<Label, Value>,
        env: &'a mut dyn Env,
    ) -> Self {
        FnC {
            prog,
            kfun,
            fid,
            const_funs,
            env,
            labels: vec![],
            slot: HashMap::new(),
            nslots: 0,
            scratch: 0,
            max_out: 0,
            code: vec![],
            label_pc: HashMap::new(),
            next_label: None,
        }
    }

    fn cont(&self, l: Label) -> &'a Cont {
        &self.prog.conts[l as usize]
    }

    fn compile(&mut self) -> R<Func> {
        // Reachable labels of this function.
        let mut seen = std::collections::HashSet::new();
        let mut stack = vec![self.kfun];
        while let Some(l) = stack.pop() {
            if !seen.insert(l) {
                continue;
            }
            let mut s = vec![];
            succs(self.cont(l), &mut s);
            stack.extend(s);
        }
        let mut labels: Vec<Label> = seen.into_iter().collect();
        labels.sort();
        self.labels = labels;

        // Slot assignment.
        let Cont::Kfun {
            name,
            self_var,
            kentry,
            ..
        } = self.cont(self.kfun)
        else {
            unreachable!()
        };
        let name = *name;
        if let Some(v) = self_var {
            self.slot.insert(*v, 0);
        }
        let mut max_params = 0u32;
        let mut bind_params = |vars: &Vec<Var>, slot: &mut HashMap<Var, S>| {
            for (i, v) in vars.iter().enumerate() {
                slot.insert(*v, 1 + i as u32);
            }
            max_params = max_params.max(vars.len() as u32);
        };
        if let Some(ke) = kentry {
            match self.cont(*ke) {
                Cont::Kargs { vars, .. } => bind_params(vars, &mut self.slot),
                Cont::Kclause { .. } => {
                    let mut c = Some(*ke);
                    while let Some(cl) = c {
                        let Cont::Kclause {
                            kbody, kalt, kw, ..
                        } = self.cont(cl)
                        else {
                            return Err("bad clause chain".into());
                        };
                        if *kw {
                            return Err("keyword arguments are not supported yet".into());
                        }
                        let Cont::Kargs { vars, .. } = self.cont(*kbody) else {
                            return Err("clause body is not kargs".into());
                        };
                        bind_params(vars, &mut self.slot);
                        c = *kalt;
                    }
                }
                _ => return Err("unexpected function entry".into()),
            }
        }
        let mut next = 1 + max_params;
        for &l in &self.labels {
            if let Cont::Kargs { vars, .. } = self.cont(l) {
                for v in vars {
                    if !self.slot.contains_key(v) {
                        self.slot.insert(*v, next);
                        next += 1;
                    }
                }
            }
        }
        self.scratch = next;
        self.nslots = next + 1;

        // Emit.
        let labels = self.labels.clone();
        for (i, &l) in labels.iter().enumerate() {
            self.label_pc.insert(l, self.code.len() as u32);
            self.next_label = labels.get(i + 1).copied();
            self.emit_cont(l)?;
        }
        // Patch label targets to pcs.
        let lp = &self.label_pc;
        let pc = |l: u32| -> R<u32> {
            lp.get(&l)
                .copied()
                .ok_or_else(|| format!("unknown label {}", l))
        };
        let mut code = std::mem::take(&mut self.code);
        for ins in code.iter_mut() {
            match ins {
                I::Jmp(t)
                | I::Br1 { t, .. }
                | I::Br2 { t, .. }
                | I::BrConst { t, .. }
                | I::BrImm { t, .. }
                | I::BrLt { t, .. }
                | I::BrNumEq { t, .. } => *t = pc(*t)?,
                I::Switch { ts, default, .. } => {
                    for t in ts.iter_mut() {
                        *t = pc(*t)?;
                    }
                    *default = pc(*default)?;
                }
                I::Arity { alt, .. } if *alt != NO_ALT => *alt = pc(*alt)?,
                _ => {}
            }
        }
        Ok(Func {
            name,
            code,
            nslots: self.nslots,
            frame_len: self.nslots + self.max_out,
        })
    }

    fn s(&self, v: Var) -> R<S> {
        self.slot
            .get(&v)
            .copied()
            .ok_or_else(|| format!("unbound var {}", v))
    }
    fn ss(&self, vs: &[Var]) -> R<Vec<S>> {
        vs.iter().map(|&v| self.s(v)).collect()
    }
    fn emit(&mut self, i: I) {
        self.code.push(i);
    }
    fn goto(&mut self, k: Label) {
        if self.next_label != Some(k) {
            self.emit(I::Jmp(k));
        }
    }

    fn emit_cont(&mut self, l: Label) -> R<()> {
        match self.cont(l) {
            Cont::Kfun { kentry, .. } => {
                if let Some(k) = kentry {
                    self.goto(*k);
                }
            }
            Cont::Kclause {
                req,
                opt,
                rest,
                kbody,
                kalt,
                ..
            } => {
                self.emit(I::Arity {
                    req: *req as u32,
                    opt: *opt as u32,
                    rest: *rest,
                    alt: kalt.unwrap_or(NO_ALT),
                });
                self.goto(*kbody);
            }
            Cont::Ktail | Cont::Kreceive { .. } => {}
            Cont::Kargs { term, .. } => self.emit_term(term)?,
        }
        Ok(())
    }

    fn emit_term(&mut self, t: &Term) -> R<()> {
        match t {
            Term::Continue { k, exp } => match self.cont(*k) {
                Cont::Ktail => self.emit_tail(exp),
                Cont::Kargs { vars, .. } => {
                    let vars = vars.clone();
                    self.emit_to_vars(exp, &vars)?;
                    self.goto(*k);
                    Ok(())
                }
                Cont::Kreceive { req, rest, k: k2 } => {
                    let Cont::Kargs { vars, .. } = self.cont(*k2) else {
                        return Err("kreceive target".into());
                    };
                    let ds = self.ss(&vars[..*req])?;
                    let rest = if *rest {
                        Some(self.s(vars[*req])?)
                    } else {
                        None
                    };
                    let f = self.nslots;
                    match exp {
                        Exp::Call { proc, args } => {
                            self.outgoing(Some(*proc), args)?;
                            self.emit(I::Call {
                                f,
                                nargs: args.len() as u32,
                            });
                        }
                        Exp::CallK { k: kf, proc, args } => {
                            self.outgoing(*proc, args)?;
                            let func = self.fid[kf];
                            self.emit(I::CallK {
                                f,
                                func,
                                nargs: args.len() as u32,
                            });
                        }
                        Exp::Values(vs) => {
                            // Values straight into a receive: copy to the outgoing
                            // area and receive from there.
                            for (i, v) in vs.iter().enumerate() {
                                let s = self.s(*v)?;
                                self.emit(I::Mov(f + i as u32, s));
                            }
                            self.max_out = self.max_out.max(vs.len() as u32);
                            return Err("values into kreceive is not supported yet".into());
                        }
                        _ => return Err("non-call into kreceive".into()),
                    }
                    self.emit(I::Recv {
                        f,
                        ds: ds.into(),
                        rest,
                    });
                    self.goto(*k2);
                    Ok(())
                }
                _ => Err("continue to unexpected continuation".into()),
            },
            Term::Branch {
                kf,
                kt,
                op,
                param,
                args,
            } => {
                self.emit_branch(op, *param, args, *kt)?;
                self.goto(*kf);
                Ok(())
            }
            Term::Switch { kf, kts, arg } => {
                let a = self.s(*arg)?;
                self.emit(I::Switch {
                    a,
                    ts: kts.clone().into(),
                    default: *kf,
                });
                Ok(())
            }
            Term::Throw { op, param, args } => {
                let args = self.ss(args)?;
                self.emit(I::Throw {
                    op: intern(op),
                    param: *param,
                    args: args.into(),
                });
                Ok(())
            }
            Term::Prompt { .. } => Err("prompts are not supported yet (milestone 2)".into()),
        }
    }

    /// Write proc and args into the outgoing area.
    fn outgoing(&mut self, proc: Option<Var>, args: &[Var]) -> R<()> {
        let f = self.nslots;
        match proc {
            Some(p) => {
                let s = self.s(p)?;
                self.emit(I::Mov(f, s));
            }
            None => self.emit(I::Const(f, FALSE)),
        }
        for (i, a) in args.iter().enumerate() {
            let s = self.s(*a)?;
            self.emit(I::Mov(f + 1 + i as u32, s));
        }
        self.max_out = self.max_out.max(1 + args.len() as u32);
        Ok(())
    }

    fn emit_tail(&mut self, exp: &Exp) -> R<()> {
        let f = self.nslots;
        match exp {
            Exp::Call { proc, args } => {
                self.outgoing(Some(*proc), args)?;
                self.emit(I::TailCall {
                    f,
                    nargs: args.len() as u32,
                });
            }
            Exp::CallK { k, proc, args } => {
                self.outgoing(*proc, args)?;
                let func = self.fid[k];
                self.emit(I::TailCallK {
                    f,
                    func,
                    nargs: args.len() as u32,
                });
            }
            Exp::Values(vs) if vs.len() == 1 => {
                let s = self.s(vs[0])?;
                self.emit(I::Ret1(s));
            }
            Exp::Values(vs) => {
                let ss = self.ss(vs)?;
                self.emit(I::Ret(ss.into()));
            }
            _ => {
                let d = self.scratch;
                if self.emit_value(exp, Some(d))? {
                    self.emit(I::Ret1(d));
                } else {
                    self.emit(I::Ret(Box::new([])));
                }
            }
        }
        Ok(())
    }

    fn emit_to_vars(&mut self, exp: &Exp, vars: &[Var]) -> R<()> {
        let f = self.nslots;
        let ds = self.ss(vars)?;
        match exp {
            Exp::Call { proc, args } => {
                self.outgoing(Some(*proc), args)?;
                self.emit(I::Call {
                    f,
                    nargs: args.len() as u32,
                });
                self.recv_exact(f, ds);
            }
            Exp::CallK { k, proc, args } => {
                self.outgoing(*proc, args)?;
                let func = self.fid[k];
                self.emit(I::CallK {
                    f,
                    func,
                    nargs: args.len() as u32,
                });
                self.recv_exact(f, ds);
            }
            Exp::Values(vs) => {
                if vs.len() != ds.len() {
                    return Err("values arity mismatch".into());
                }
                let srcs = self.ss(vs)?;
                self.parallel_move(&ds, &srcs);
            }
            _ => {
                let d = ds.first().copied();
                let produced = self.emit_value(exp, d.or(Some(self.scratch)))?;
                if !produced && d.is_some() {
                    // primcall with no result feeding a variable: give it unspecified
                    self.emit(I::Const(d.unwrap(), UNSPECIFIED));
                }
            }
        }
        Ok(())
    }

    fn recv_exact(&mut self, f: S, ds: Vec<S>) {
        if ds.len() == 1 {
            self.emit(I::Recv1 { f, d: ds[0] });
        } else {
            self.emit(I::Recv {
                f,
                ds: ds.into(),
                rest: None,
            });
        }
    }

    fn parallel_move(&mut self, dsts: &[S], srcs: &[S]) {
        let mut moves: Vec<(S, S)> = dsts
            .iter()
            .zip(srcs)
            .filter(|(d, s)| d != s)
            .map(|(&d, &s)| (d, s))
            .collect();
        while !moves.is_empty() {
            // A move is safe if no other pending move reads its destination.
            if let Some(i) =
                (0..moves.len()).find(|&i| !moves.iter().any(|&(_, s)| s == moves[i].0))
            {
                let (d, s) = moves.remove(i);
                self.emit(I::Mov(d, s));
            } else {
                // Cycle: save one source in scratch.
                let (_, s) = moves[0];
                let t = self.scratch;
                self.emit(I::Mov(t, s));
                for m in moves.iter_mut() {
                    if m.1 == s {
                        m.1 = t;
                    }
                }
            }
        }
    }

    fn const_fun(&mut self, l: Label) -> Value {
        let id = self.fid[&l];
        *self.const_funs.entry(l).or_insert_with(|| {
            alloc(Obj::Closure {
                code: AtomicU32::new(id),
                free: Box::new([]),
            })
        })
    }

    /// Emit an expression whose result (if any) goes to `d`.
    /// Returns whether a value was produced.
    fn emit_value(&mut self, exp: &Exp, d: Option<S>) -> R<bool> {
        let d = d.unwrap_or(self.scratch);
        match exp {
            Exp::Const(v) => self.emit(I::Const(d, *v)),
            Exp::Unspecified => self.emit(I::Const(d, UNSPECIFIED)),
            Exp::Prim(name) => {
                let v = self
                    .env
                    .builtin(name)
                    .ok_or_else(|| format!("unknown primitive procedure {}", name))?;
                self.emit(I::Const(d, v));
            }
            Exp::ConstFun(l) => {
                let v = self.const_fun(*l);
                self.emit(I::Const(d, v));
            }
            Exp::Code(l) => {
                let id = self.fid[l];
                self.emit(I::Raw(d, id as u64));
            }
            Exp::Primcall { name, param, args } => {
                return self.emit_primcall(name, *param, args, d);
            }
            Exp::Values(_) | Exp::Call { .. } | Exp::CallK { .. } => {
                return Err("unexpected call/values".into());
            }
        }
        Ok(true)
    }

    fn emit_primcall(&mut self, name: &str, param: Value, args: &[Var], d: S) -> R<bool> {
        let a = self.ss(args)?;
        let arg = |i: usize| -> R<S> {
            a.get(i)
                .copied()
                .ok_or_else(|| format!("{}: missing argument {}", name, i))
        };
        let imm = || -> R<i64> {
            if param.is_fix() {
                Ok(param.fix_val())
            } else {
                Err(format!("{}: expected integer param", name))
            }
        };
        // (kind . index) annotation used by Guile's low-level memory ops.
        let ann = || -> R<(String, i64)> {
            let k = car(param).and_then(symbol_name).ok_or("bad annotation")?;
            let i = cdr(param)
                .filter(|v| v.is_fix())
                .ok_or("bad annotation")?
                .fix_val();
            Ok((k.to_string(), i))
        };
        macro_rules! op1 {
            ($op:ident) => {{
                self.emit(I::Op1 {
                    op: O1::$op,
                    d,
                    a: arg(0)?,
                });
            }};
        }
        macro_rules! op2 {
            ($op:ident) => {{
                self.emit(I::Op2 {
                    op: O2::$op,
                    d,
                    a: arg(0)?,
                    b: arg(1)?,
                });
            }};
        }
        macro_rules! opi {
            ($op:ident) => {{
                self.emit(I::OpI {
                    op: OI::$op,
                    d,
                    a: arg(0)?,
                    imm: imm()?,
                });
            }};
        }
        match name {
            // --- top level ---
            "current-module" => self.emit(I::Const(d, intern("%current-module"))),
            "cache-current-module!" => return Ok(false),
            "define!" => self.emit(I::Op1 {
                op: O1::Define,
                d,
                a: arg(1)?,
            }),
            "lookup" | "module-variable" => self.emit(I::Op1 {
                op: O1::Lookup,
                d,
                a: arg(1)?,
            }),
            "lookup-bound" => self.emit(I::Op1 {
                op: O1::LookupBound,
                d,
                a: arg(1)?,
            }),
            "cached-toplevel-box" | "cached-module-box" => {
                // (scope name bound?) or (module public? name bound?) -- name is the
                // symbol before the trailing bound? flag.
                let parts = list_to_vec(param).ok_or("bad param")?;
                let name = parts[parts.len() - 2];
                let var = self.env.toplevel_var(name);
                self.emit(I::Const(d, var));
            }
            "cache-ref" => {
                // Module-scoped reference caches: resolve at load time.
                let key = list_to_vec(param).unwrap_or_default();
                if key.len() == 3 && key[1].is_symbol() {
                    let var = self.env.toplevel_var(key[1]);
                    self.emit(I::Const(d, var));
                } else if let Some(name) = cdr(param).filter(|v| v.is_symbol()) {
                    let var = self.env.toplevel_var(name);
                    self.emit(I::Const(d, var));
                } else {
                    self.emit(I::Const(d, FALSE));
                }
            }
            "cache-set!" => return Ok(false),
            "lookup-bound-public" | "lookup-bound-private" => {
                let parts = list_to_vec(param).ok_or("bad param")?;
                let var = self.env.toplevel_var(parts[parts.len() - 1]);
                self.emit(I::Const(d, var));
            }

            // --- memory ops on Guile-annotated objects ---
            "allocate-words/immediate" => {
                let (k, n) = ann()?;
                match k.as_str() {
                    "closure" => self.emit(I::MakeClosure {
                        d,
                        nfree: (n - 2) as u32,
                    }),
                    "pair" => self.emit(I::MakePairEnv { d }),
                    "vector" => {
                        let t = self.scratch;
                        self.emit(I::Const(t, FALSE));
                        self.emit(I::OpI {
                            op: OI::MakeVectorImm,
                            d,
                            a: t,
                            imm: n - 1,
                        });
                    }
                    _ => return Err(format!("allocate-words/immediate {}", k)),
                }
            }
            "word-set!/immediate" => {
                let (k, i) = ann()?;
                match (k.as_str(), i) {
                    ("closure", 0) | ("vector", 0) => {}
                    ("closure", 1) => self.emit(I::SetCode {
                        c: arg(0)?,
                        code: arg(1)?,
                    }),
                    _ => return Err(format!("word-set!/immediate {} {}", k, i)),
                }
                return Ok(false);
            }
            "scm-set!/immediate" => {
                let (k, i) = ann()?;
                let (o, b) = (arg(0)?, arg(1)?);
                match k.as_str() {
                    "closure" => self.emit(I::SetI {
                        op: OISet::FreeSet,
                        a: o,
                        imm: i - 2,
                        b,
                    }),
                    "pair" => self.emit(I::SetI {
                        op: OISet::PairSet,
                        a: o,
                        imm: i,
                        b,
                    }),
                    "vector" => self.emit(I::SetI {
                        op: OISet::VectorSetImm,
                        a: o,
                        imm: i - 1,
                        b,
                    }),
                    "box" => self.emit(I::Set2 {
                        op: O2Set::VarSet,
                        a: o,
                        b,
                    }),
                    _ => return Err(format!("scm-set!/immediate {}", k)),
                }
                return Ok(false);
            }
            "scm-ref/immediate" => {
                let (k, i) = ann()?;
                let o = arg(0)?;
                match k.as_str() {
                    "closure" => self.emit(I::OpI {
                        op: OI::FreeRef,
                        d,
                        a: o,
                        imm: i - 2,
                    }),
                    "pair" => self.emit(I::OpI {
                        op: OI::PairRef,
                        d,
                        a: o,
                        imm: i,
                    }),
                    "vector" => self.emit(I::OpI {
                        op: OI::VectorRefImm,
                        d,
                        a: o,
                        imm: i - 1,
                    }),
                    "box" => self.emit(I::Op1 {
                        op: O1::VarRefChecked,
                        d,
                        a: o,
                    }),
                    _ => return Err(format!("scm-ref/immediate {}", k)),
                }
            }
            "load-u64" | "load-s64" => self.emit(I::Raw(d, imm()? as u64)),
            "load-f64" => {
                let f = if param.is_fix() {
                    param.fix_val() as f64
                } else {
                    match param.heap() {
                        Some(Obj::Flonum(f)) => *f,
                        _ => return Err("load-f64 param".into()),
                    }
                };
                self.emit(I::Raw(d, f.to_bits()));
            }
            "load-const/unlikely" => self.emit(I::Const(d, param)),

            // --- pairs, boxes, vectors, strings ---
            "cons" => op2!(Cons),
            "car" => op1!(Car),
            "cdr" => op1!(Cdr),
            "set-car!" | "set-cdr!" => {
                let op = if name == "set-car!" {
                    O2Set::SetCar
                } else {
                    O2Set::SetCdr
                };
                self.emit(I::Set2 {
                    op,
                    a: arg(0)?,
                    b: arg(1)?,
                });
                return Ok(false);
            }
            "box" => op1!(BoxNew),
            "%box-ref" => op1!(VarRef),
            "box-ref" => op1!(VarRefChecked),
            "%box-set!" | "box-set!" => {
                self.emit(I::Set2 {
                    op: O2Set::VarSet,
                    a: arg(0)?,
                    b: arg(1)?,
                });
                return Ok(false);
            }
            "vector-length" => op1!(VectorLength),
            "vector-ref" => op2!(VectorRef),
            "vector-ref/immediate" => opi!(VectorRefImm),
            "vector-set!" => {
                self.emit(I::Set3 {
                    op: O3Set::VectorSet,
                    a: arg(0)?,
                    b: arg(1)?,
                    c: arg(2)?,
                });
                return Ok(false);
            }
            "vector-set!/immediate" | "vector-init!" => {
                self.emit(I::SetI {
                    op: OISet::VectorSetImm,
                    a: arg(0)?,
                    imm: imm()?,
                    b: arg(1)?,
                });
                return Ok(false);
            }
            "make-vector" => op2!(MakeVector),
            "make-vector/immediate" => opi!(MakeVectorImm),
            "allocate-vector" => {
                if param.is_fix() {
                    let t = self.scratch;
                    self.emit(I::Const(t, FALSE));
                    self.emit(I::OpI {
                        op: OI::MakeVectorImm,
                        d,
                        a: t,
                        imm: imm()?,
                    });
                } else {
                    op1!(AllocVector)
                }
            }
            "string-length" => op1!(StringLength),
            "string-ref" => op2!(StringRef),
            "string-set!" => {
                self.emit(I::Set3 {
                    op: O3Set::StringSet,
                    a: arg(0)?,
                    b: arg(1)?,
                    c: arg(2)?,
                });
                return Ok(false);
            }
            "char->integer" => op1!(CharToInteger),
            "integer->char" => op1!(IntegerToChar),

            // --- generic arithmetic ---
            "add" => self.emit(I::Add {
                d,
                a: arg(0)?,
                b: arg(1)?,
            }),
            "sub" => self.emit(I::Sub {
                d,
                a: arg(0)?,
                b: arg(1)?,
            }),
            "add/immediate" | "sub/immediate" | "mul/immediate" if !param.is_fix() => {
                let t = self.scratch;
                self.emit(I::Const(t, param));
                let op = match name {
                    "add/immediate" => O2::Add,
                    "sub/immediate" => O2::Sub,
                    _ => O2::Mul,
                };
                self.emit(I::Op2 {
                    op,
                    d,
                    a: arg(0)?,
                    b: t,
                });
            }
            "add/immediate" => self.emit(I::AddImm {
                d,
                a: arg(0)?,
                imm: imm()?,
            }),
            "sub/immediate" => self.emit(I::SubImm {
                d,
                a: arg(0)?,
                imm: imm()?,
            }),
            "mul/immediate" => opi!(MulImm),
            "mul" => op2!(Mul),
            "div" => op2!(Div),
            "quo" => op2!(Quo),
            "rem" => op2!(Rem),
            "mod" => op2!(Mod),
            "sqrt" => op1!(Sqrt),
            "abs" => op1!(Abs),
            "inexact" => op1!(Inexact),
            "logand" => op2!(Logand),
            "logior" => op2!(Logior),
            "logxor" => op2!(Logxor),
            "logsub" => op2!(Logsub),
            "lognot" => op1!(Lognot),
            "lsh" => op2!(Lsh),
            "rsh" => op2!(Rsh),
            "lsh/immediate" => opi!(LshImm),
            "rsh/immediate" => opi!(RshImm),

            // --- unboxed ---
            "scm->f64" => op1!(ScmToF64),
            "f64->scm" => op1!(F64ToScm),
            "scm->u64" | "scm->u64/truncate" => op1!(ScmToU64),
            "scm->s64" => op1!(ScmToS64),
            "u64->scm" | "u64->scm/unlikely" => op1!(U64ToScm),
            "s64->scm" | "s64->scm/unlikely" => op1!(S64ToScm),
            "untag-fixnum" => op1!(UntagFixnum),
            "tag-fixnum" | "tag-fixnum/unlikely" => op1!(TagFixnum),
            "untag-char" => op1!(UntagChar),
            "tag-char" => op1!(TagChar),
            "u64->s64" | "s64->u64" | "assume-u64" | "assume-s64" => op1!(Identity),
            "s64->f64" => op1!(S64ToF64),
            "fadd/immediate" | "fmul/immediate" => {
                // param is the constant operand (a real number)
                let f = if param.is_fix() {
                    param.fix_val() as f64
                } else {
                    match param.heap() {
                        Some(Obj::Flonum(f)) => *f,
                        _ => return Err(format!("{}: bad param", name)),
                    }
                };
                let t = self.scratch;
                self.emit(I::Raw(t, f.to_bits()));
                let op = if name == "fadd/immediate" { O2::FAdd } else { O2::FMul };
                self.emit(I::Op2 { op, d, a: arg(0)?, b: t });
            }
            "slsh" => op2!(ULsh),
            "slsh/immediate" => opi!(ULshImm),
            "fadd" => op2!(FAdd),
            "fsub" => op2!(FSub),
            "fmul" => op2!(FMul),
            "fdiv" => op2!(FDiv),
            "fsqrt" => op1!(FSqrt),
            "fabs" => op1!(FAbs),
            "ffloor" => op1!(FFloor),
            "fceiling" => op1!(FCeiling),
            "uadd" => op2!(UAdd),
            "usub" => op2!(USub),
            "umul" => op2!(UMul),
            "sadd" => op2!(SAdd),
            "ssub" => op2!(SSub),
            "smul" => op2!(SMul),
            "uadd/immediate" => opi!(UAddImm),
            "usub/immediate" => opi!(USubImm),
            "umul/immediate" => opi!(UMulImm),
            "sadd/immediate" => opi!(SAddImm),
            "ssub/immediate" => opi!(SSubImm),
            "smul/immediate" => opi!(SMulImm),
            "ulogand" => op2!(ULogand),
            "ulogior" => op2!(ULogior),
            "ulogxor" => op2!(ULogxor),
            "ulogsub" => op2!(ULogsub),
            "ursh" => op2!(URsh),
            "ulsh" => op2!(ULsh),
            "srsh" => op2!(SRsh),
            "ursh/immediate" => opi!(URshImm),
            "ulsh/immediate" => opi!(ULshImm),
            "srsh/immediate" => opi!(SRshImm),
            _ => return Err(format!("unsupported primcall {}", name)),
        }
        Ok(true)
    }

    fn emit_branch(&mut self, op: &str, param: Value, args: &[Var], t: Label) -> R<()> {
        let a = self.ss(args)?;
        let imm = || -> R<i64> {
            if param.is_fix() {
                Ok(param.fix_val())
            } else {
                Err(format!("{}: expected integer param", op))
            }
        };
        let b1 = match op {
            "null?" => Some(B1::Null),
            "pair?" => Some(B1::Pair),
            "false?" => Some(B1::False),
            "nil?" => Some(B1::Nil),
            "heap-object?" => Some(B1::HeapObject),
            "fixnum?" => Some(B1::Fixnum),
            "flonum?" => Some(B1::Flonum),
            "heap-number?" => Some(B1::HeapNumber),
            "number?" | "real?" | "rational?" | "complex?" => Some(B1::Number),
            "integer?" | "exact-integer?" => Some(B1::Integer),
            "vector?" | "mutable-vector?" => Some(B1::Vector),
            "string?" => Some(B1::String),
            "symbol?" => Some(B1::Symbol),
            "keyword?" => Some(B1::Keyword),
            "char?" => Some(B1::Char),
            "procedure?" | "program?" => Some(B1::Procedure),
            "variable?" => Some(B1::Variable),
            "undefined?" => Some(B1::Undefined),
            "zero?" => Some(B1::Zero),
            "bignum?" => Some(B1::Bignum),
            "struct?" | "bytevector?" | "bitvector?" | "compnum?" | "fracnum?" | "atomic-box?"
            | "hash-table?" | "fluid?" | "dynamic-state?" | "frame?" | "syntax?"
            | "weak-table?" | "weak-vector?" | "pointer?" | "array?" | "port?" | "smob?"
            | "stringbuf?" => Some(B1::Never),
            _ => None,
        };
        if let Some(op) = b1 {
            self.emit(I::Br1 { op, a: a[0], t });
            return Ok(());
        }
        let b2 = match op {
            "eq?" => Some(B2::Eq),
            "eqv?" | "heap-numbers-equal?" => Some(B2::Eqv),
            "equal?" => Some(B2::Equal),
            "<" => {
                self.emit(I::BrLt {
                    a: a[0],
                    b: a[1],
                    t,
                });
                return Ok(());
            }
            "=" => {
                self.emit(I::BrNumEq {
                    a: a[0],
                    b: a[1],
                    t,
                });
                return Ok(());
            }
            "<=" => Some(B2::Le),
            "u64-<" => Some(B2::U64Lt),
            "u64-=" => Some(B2::U64Eq),
            "s64-<" => Some(B2::S64Lt),
            "s64-=" => Some(B2::S64Eq),
            "f64-<" => Some(B2::F64Lt),
            "f64-<=" => Some(B2::F64Le),
            "f64-=" => Some(B2::F64Eq),
            "logtest" => Some(B2::Logtest),
            _ => None,
        };
        if let Some(op) = b2 {
            self.emit(I::Br2 {
                op,
                a: a[0],
                b: a[1],
                t,
            });
            return Ok(());
        }
        let bi = match op {
            "u64-imm-<" => Some(BImm::U64Lt),
            "imm-u64-<" => Some(BImm::ImmU64Lt),
            "u64-imm-=" => Some(BImm::U64Eq),
            "s64-imm-<" => Some(BImm::S64Lt),
            "imm-s64-<" => Some(BImm::ImmS64Lt),
            "s64-imm-=" => Some(BImm::S64Eq),
            _ => None,
        };
        if let Some(op) = bi {
            self.emit(I::BrImm {
                op,
                a: a[0],
                imm: imm()?,
                t,
            });
            return Ok(());
        }
        if op == "eq-constant?" {
            self.emit(I::BrConst {
                a: a[0],
                c: param,
                t,
            });
            return Ok(());
        }
        Err(format!("unsupported branch op {}", op))
    }
}
