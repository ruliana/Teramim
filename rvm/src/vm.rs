//! The interpreter.

use crate::bytecode::*;
use crate::compile::{self, Env};
use crate::cps::Program;
use crate::num;
use crate::prims::{self, PrimDef};
use crate::printer;
use crate::value::*;
use std::collections::HashMap;
use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

pub type R<T> = Result<T, String>;

#[derive(Clone, Copy)]
struct Frame {
    func: u32,
    pc: u32,
    fp: u32,
}

/// Process-wide state shared by all threads (one module for now).
pub struct Globals {
    pub vars: Mutex<HashMap<u64, Value>>,
    pub prims: Vec<PrimDef>,
    pub prim_values: HashMap<&'static str, Value>,
}

impl Globals {
    pub fn new() -> Globals {
        let prims = prims::table();
        let mut prim_values = HashMap::new();
        let mut vars = HashMap::new();
        for (i, p) in prims.iter().enumerate() {
            let v = alloc(Obj::Prim(i as u16));
            prim_values.insert(p.name, v);
            let sym = intern(p.name);
            vars.insert(
                sym.0,
                alloc(Obj::Variable {
                    val: Field::new(v),
                    name: sym,
                }),
            );
        }
        Globals {
            vars: Mutex::new(vars),
            prims,
            prim_values,
        }
    }

    pub fn variable(&self, name: Value) -> Value {
        let mut t = self.vars.lock().unwrap();
        *t.entry(name.0).or_insert_with(|| {
            alloc(Obj::Variable {
                val: Field::new(UNDEFINED),
                name,
            })
        })
    }
}

/// Per-thread interpreter state.
pub struct Vm {
    pub g: Globals,
    pub funcs: Vec<Func>,
    stack: Vec<u64>,
    frames: Vec<Frame>,
    pub out: String,
}

struct CompileEnv<'a> {
    g: &'a Globals,
}
impl<'a> Env for CompileEnv<'a> {
    fn builtin(&self, name: &str) -> Option<Value> {
        self.g.prim_values.get(name).copied()
    }
    fn toplevel_var(&mut self, name: Value) -> Value {
        self.g.variable(name)
    }
}

fn not_a_procedure(v: Value) -> String {
    format!("Wrong type to apply: {}", printer::to_string(v, true))
}

fn bad_type(who: &str, what: &str, v: Value) -> String {
    format!(
        "In procedure {}: Wrong type argument in position 1 (expecting {}): {}",
        who,
        what,
        printer::to_string(v, true)
    )
}

impl Vm {
    pub fn new() -> Vm {
        Vm {
            g: Globals::new(),
            funcs: Vec::new(),
            stack: vec![0; 1 << 16],
            frames: Vec::new(),
            out: String::new(),
        }
    }

    pub fn flush(&mut self) {
        let mut so = std::io::stdout().lock();
        let _ = so.write_all(self.out.as_bytes());
        let _ = so.flush();
        self.out.clear();
    }

    /// Compile a program and return its entry thunk as a closure.
    pub fn load(&mut self, prog: &Program) -> R<Value> {
        let base = self.funcs.len() as u32;
        let mut env = CompileEnv { g: &self.g };
        let (funcs, entry) = compile::compile_program(prog, base, &mut env)?;
        self.funcs.extend(funcs);
        Ok(alloc(Obj::Closure {
            code: AtomicU32::new(entry),
            free: Box::new([]),
        }))
    }

    /// Call a thunk and return its values.
    pub fn run_thunk(&mut self, thunk: Value) -> R<Vec<Value>> {
        self.frames.clear();
        self.stack[0] = thunk.0;
        let r = self.run(0);
        if self.out.len() > 1 << 16 {
            self.flush();
        }
        r
    }

    fn ensure_stack(&mut self, n: usize) {
        if self.stack.len() < n {
            let new = (n * 2).max(self.stack.len() * 2);
            if new > (1 << 28) {
                return; // caught by the explicit check in the caller
            }
            self.stack.resize(new, 0);
        }
    }

    /// Run with the procedure and its arguments at stack[fp..=fp+nargs].
    fn run(&mut self, nargs0: usize) -> R<Vec<Value>> {
        const MAX_STACK: usize = 1 << 27;
        let mut fp: usize = 0;
        let mut nargs: usize = nargs0;
        let mut nret: usize = 0;
        let mut func: u32;
        let mut pc: usize;
        let funcs: *const Vec<Func> = &self.funcs;
        let funcs = unsafe { &*funcs };
        let mut code: &[I];
        let mut nfp: usize; // frame being called

        // Frame slot access. Unchecked: every function's frame (slots plus
        // outgoing call area) is reserved on entry, and the compiler only
        // emits slot indices below the frame length.
        macro_rules! raw {
            ($s:expr) => {{
                let i = fp + $s as usize;
                debug_assert!(i < self.stack.len());
                unsafe { *self.stack.get_unchecked(i) }
            }};
        }
        macro_rules! setraw {
            ($s:expr, $v:expr) => {{
                let v: u64 = $v;
                let i = fp + $s as usize;
                debug_assert!(i < self.stack.len());
                unsafe { *self.stack.get_unchecked_mut(i) = v };
            }};
        }
        macro_rules! get {
            ($s:expr) => {
                Value(raw!($s))
            };
        }
        macro_rules! set {
            ($s:expr, $v:expr) => {{
                let v: Value = $v;
                setraw!($s, v.0);
            }};
        }
        macro_rules! fix_or {
            ($v:expr, $who:expr, $what:expr) => {{
                let v: Value = $v;
                if !v.is_fix() {
                    return Err(bad_type($who, $what, v));
                }
                v.fix_val()
            }};
        }

        // Dispatch a call of the procedure at stack[nfp] with `nargs` args.
        // `tail` = reuse the current frame (no frame push).
        // Evaluates to true if a Scheme function was entered, false if a
        // primitive produced values at stack[nfp..].
        macro_rules! dispatch {
            ($tail:expr) => {{
                loop {
                    let proc = Value(self.stack[nfp]);
                    match proc.heap() {
                        Some(Obj::Closure { code: c, .. }) => {
                            if !$tail {
                                self.frames.push(Frame {
                                    func,
                                    pc: pc as u32,
                                    fp: fp as u32,
                                });
                            }
                            func = c.load(Relaxed);
                            let f = &funcs[func as usize];
                            fp = nfp;
                            let need = fp + f.frame_len as usize + 1;
                            if need > self.stack.len() {
                                if need > MAX_STACK {
                                    return Err("Stack overflow".into());
                                }
                                self.ensure_stack(need);
                            }
                            code = &f.code;
                            pc = 0;
                            break true;
                        }
                        Some(Obj::Prim(id)) => {
                            let id = *id;
                            if id == prims::APPLY {
                                if nargs == 0 {
                                    return Err("Wrong number of arguments to apply".into());
                                }
                                // stack[nfp+1] = proc, then args, last is a list
                                let lst = Value(self.stack[nfp + nargs]);
                                let items = list_to_vec(lst)
                                    .ok_or_else(|| bad_type("apply", "list", lst))?;
                                for i in 0..nargs - 1 {
                                    self.stack[nfp + i] = self.stack[nfp + i + 1];
                                }
                                let base = nfp + nargs - 1;
                                self.ensure_stack(base + items.len() + 1);
                                for (i, x) in items.iter().enumerate() {
                                    self.stack[base + i] = x.0;
                                }
                                nargs = nargs - 2 + items.len();
                                continue;
                            }
                            if id == prims::VALUES {
                                for i in 0..nargs {
                                    self.stack[nfp + i] = self.stack[nfp + i + 1];
                                }
                                nret = nargs;
                                break false;
                            }
                            let p = &self.g.prims[id as usize];
                            if nargs < p.min || nargs > p.max {
                                return Err(format!("Wrong number of arguments to {}", p.name));
                            }
                            let args: &[Value] = unsafe {
                                std::slice::from_raw_parts(
                                    self.stack.as_ptr().add(nfp + 1) as *const Value,
                                    nargs,
                                )
                            };
                            let r = (p.f)(&mut self.out, args)?;
                            self.stack[nfp] = r.0;
                            nret = 1;
                            break false;
                        }
                        _ => return Err(not_a_procedure(proc)),
                    }
                }
            }};
        }

        // Return: values are at stack[fp..fp+nret].
        macro_rules! do_return {
            () => {{
                match self.frames.pop() {
                    None => {
                        let vals = (0..nret).map(|i| Value(self.stack[fp + i])).collect();
                        return Ok(vals);
                    }
                    Some(fr) => {
                        func = fr.func;
                        pc = fr.pc as usize;
                        fp = fr.fp as usize;
                        code = &funcs[func as usize].code;
                    }
                }
            }};
        }

        // Enter the initial procedure.
        nfp = 0;
        func = 0;
        pc = 0;
        code = &[];
        nret = 0;
        {
            // synthetic outer frame: none; a primitive at top level returns directly
            let entered = dispatch!(true);
            if !entered {
                return Ok((0..nret).map(|i| Value(self.stack[i])).collect());
            }
        }

        loop {
            let ins = unsafe { code.get_unchecked(pc) };
            pc += 1;
            match ins {
                I::Mov(d, s) => setraw!(*d, raw!(*s)),
                I::Const(d, v) => set!(*d, *v),
                I::Raw(d, v) => setraw!(*d, *v),
                I::Jmp(t) => pc = *t as usize,
                I::Br1 { op, a, t } => {
                    let v = get!(*a);
                    let c = match op {
                        B1::Null => v == NIL,
                        B1::Pair => v.is_pair(),
                        B1::False => v == FALSE,
                        B1::Nil => v == FALSE || v == NIL || v == ELISP_NIL,
                        B1::HeapObject => v.is_heap(),
                        B1::Fixnum => v.is_fix(),
                        B1::Flonum => v.is_flonum(),
                        B1::HeapNumber => v.is_flonum(),
                        B1::Number => v.is_number(),
                        B1::Integer => num::is_integer(v),
                        B1::Vector => matches!(v.heap(), Some(Obj::Vector(_))),
                        B1::String => matches!(v.heap(), Some(Obj::Str(_))),
                        B1::Symbol => v.is_symbol(),
                        B1::Keyword => matches!(v.heap(), Some(Obj::Keyword(_))),
                        B1::Char => v.is_char(),
                        B1::Procedure => v.is_procedure(),
                        B1::Variable => matches!(v.heap(), Some(Obj::Variable { .. })),
                        B1::Undefined => v == UNDEFINED,
                        B1::Zero => num::num_eq(v, Value::fix(0))?,
                        B1::Bignum | B1::Never => false,
                    };
                    if c {
                        pc = *t as usize;
                    }
                }
                I::Br2 { op, a, b, t } => {
                    let (x, y) = (get!(*a), get!(*b));
                    let (rx, ry) = (x.0, y.0);
                    let c = match op {
                        B2::Eq => x == y,
                        B2::Eqv => eqv(x, y),
                        B2::Equal => equal(x, y),
                        B2::Lt => num::lt(x, y)?,
                        B2::Le => num::le(x, y)?,
                        B2::NumEq => num::num_eq(x, y)?,
                        B2::U64Lt => rx < ry,
                        B2::U64Eq => rx == ry,
                        B2::S64Lt => (rx as i64) < (ry as i64),
                        B2::S64Eq => rx == ry,
                        B2::F64Lt => f64::from_bits(rx) < f64::from_bits(ry),
                        B2::F64Le => f64::from_bits(rx) <= f64::from_bits(ry),
                        B2::F64Eq => f64::from_bits(rx) == f64::from_bits(ry),
                        B2::Logtest => {
                            let i = fix_or!(x, "logtest", "integer");
                            let j = fix_or!(y, "logtest", "integer");
                            i & j != 0
                        }
                    };
                    if c {
                        pc = *t as usize;
                    }
                }
                I::BrLt { a, b, t } => {
                    let (x, y) = (get!(*a), get!(*b));
                    let c = if x.is_fix() && y.is_fix() {
                        (x.0 as i64) < (y.0 as i64)
                    } else {
                        num::lt(x, y)?
                    };
                    if c {
                        pc = *t as usize;
                    }
                }
                I::BrNumEq { a, b, t } => {
                    let (x, y) = (get!(*a), get!(*b));
                    let c = if x.is_fix() && y.is_fix() {
                        x == y
                    } else {
                        num::num_eq(x, y)?
                    };
                    if c {
                        pc = *t as usize;
                    }
                }
                I::BrConst { a, c, t } => {
                    if get!(*a) == *c {
                        pc = *t as usize;
                    }
                }
                I::BrImm { op, a, imm, t } => {
                    let r = raw!(*a);
                    let c = match op {
                        BImm::U64Lt => r < *imm as u64,
                        BImm::ImmU64Lt => (*imm as u64) < r,
                        BImm::U64Eq => r == *imm as u64,
                        BImm::S64Lt => (r as i64) < *imm,
                        BImm::ImmS64Lt => *imm < (r as i64),
                        BImm::S64Eq => r as i64 == *imm,
                    };
                    if c {
                        pc = *t as usize;
                    }
                }
                I::Switch { a, ts, default } => {
                    let i = raw!(*a) as usize;
                    pc = if i < ts.len() {
                        ts[i] as usize
                    } else {
                        *default as usize
                    };
                }

                I::Arity {
                    req,
                    opt,
                    rest,
                    alt,
                } => {
                    let (req, opt) = (*req as usize, *opt as usize);
                    let ok = nargs >= req && (*rest || nargs <= req + opt);
                    if !ok {
                        if *alt == NO_ALT {
                            return Err(format!(
                                "Wrong number of arguments to {}",
                                printer::to_string(funcs[func as usize].name, false)
                            ));
                        }
                        pc = *alt as usize;
                        continue;
                    }
                    for i in nargs..req + opt {
                        self.stack[fp + 1 + i] = UNDEFINED.0;
                    }
                    if *rest {
                        let mut l = NIL;
                        let start = req + opt;
                        if nargs > start {
                            for i in (start..nargs).rev() {
                                l = cons(Value(self.stack[fp + 1 + i]), l);
                            }
                        }
                        self.stack[fp + 1 + start] = l.0;
                    }
                }
                I::Call { f, nargs: n } => {
                    nfp = fp + *f as usize;
                    nargs = *n as usize;
                    dispatch!(false);
                }
                I::CallK {
                    f,
                    func: target,
                    nargs: n,
                } => {
                    nfp = fp + *f as usize;
                    nargs = *n as usize;
                    self.frames.push(Frame {
                        func,
                        pc: pc as u32,
                        fp: fp as u32,
                    });
                    func = *target;
                    let fun = &funcs[func as usize];
                    fp = nfp;
                    let need = fp + fun.frame_len as usize + 1;
                    if need > self.stack.len() {
                        if need > MAX_STACK {
                            return Err("Stack overflow".into());
                        }
                        self.ensure_stack(need);
                    }
                    code = &fun.code;
                    pc = 0;
                }
                I::TailCall { f, nargs: n } => {
                    let src = fp + *f as usize;
                    let n = *n as usize;
                    self.stack.copy_within(src..src + n + 1, fp);
                    nfp = fp;
                    nargs = n;
                    if !dispatch!(true) {
                        do_return!();
                    }
                }
                I::TailCallK {
                    f,
                    func: target,
                    nargs: n,
                } => {
                    let src = fp + *f as usize;
                    let n = *n as usize;
                    self.stack.copy_within(src..src + n + 1, fp);
                    nargs = n;
                    func = *target;
                    let fun = &funcs[func as usize];
                    let need = fp + fun.frame_len as usize + 1;
                    if need > self.stack.len() {
                        self.ensure_stack(need);
                    }
                    code = &fun.code;
                    pc = 0;
                }
                I::Recv1 { f, d } => {
                    if nret != 1 {
                        return Err(format!(
                            "Wrong number of values returned to continuation (expected 1, got {})",
                            nret
                        ));
                    }
                    setraw!(*d, raw!(*f));
                }
                I::Recv { f, ds, rest } => {
                    let n = ds.len();
                    if nret < n || (rest.is_none() && nret != n) {
                        return Err(format!(
                            "Wrong number of values returned to continuation (expected {}, got {})",
                            n, nret
                        ));
                    }
                    let base = fp + *f as usize;
                    for (i, d) in ds.iter().enumerate() {
                        self.stack[fp + *d as usize] = self.stack[base + i];
                    }
                    if let Some(r) = rest {
                        let mut l = NIL;
                        for i in (n..nret).rev() {
                            l = cons(Value(self.stack[base + i]), l);
                        }
                        set!(*r, l);
                    }
                }
                I::Ret1(s) => {
                    self.stack[fp] = raw!(*s);
                    nret = 1;
                    do_return!();
                }
                I::Ret(ss) => {
                    let vals: Vec<u64> = ss.iter().map(|s| raw!(*s)).collect();
                    for (i, v) in vals.iter().enumerate() {
                        self.stack[fp + i] = *v;
                    }
                    nret = vals.len();
                    do_return!();
                }

                I::Add { d, a, b } => {
                    let (x, y) = (get!(*a), get!(*b));
                    if x.is_fix() && y.is_fix() {
                        let r = x.fix_val() + y.fix_val();
                        if (FIX_MIN..=FIX_MAX).contains(&r) {
                            set!(*d, Value::fix(r));
                            continue;
                        }
                    }
                    set!(*d, num::arith(num::Op::Add, x, y)?);
                }
                I::Sub { d, a, b } => {
                    let (x, y) = (get!(*a), get!(*b));
                    if x.is_fix() && y.is_fix() {
                        let r = x.fix_val() - y.fix_val();
                        if (FIX_MIN..=FIX_MAX).contains(&r) {
                            set!(*d, Value::fix(r));
                            continue;
                        }
                    }
                    set!(*d, num::arith(num::Op::Sub, x, y)?);
                }
                I::AddImm { d, a, imm } => {
                    let x = get!(*a);
                    if x.is_fix() {
                        let r = x.fix_val() + imm;
                        if (FIX_MIN..=FIX_MAX).contains(&r) {
                            set!(*d, Value::fix(r));
                            continue;
                        }
                    }
                    set!(*d, num::arith(num::Op::Add, x, Value::fix(*imm))?);
                }
                I::SubImm { d, a, imm } => {
                    let x = get!(*a);
                    if x.is_fix() {
                        let r = x.fix_val() - imm;
                        if (FIX_MIN..=FIX_MAX).contains(&r) {
                            set!(*d, Value::fix(r));
                            continue;
                        }
                    }
                    set!(*d, num::arith(num::Op::Sub, x, Value::fix(*imm))?);
                }

                I::Op1 { op, d, a } => {
                    let x = get!(*a);
                    let rx = x.0;
                    match op {
                        O1::Car => match x.heap() {
                            Some(Obj::Pair(c, _)) => set!(*d, c.get()),
                            _ => return Err(bad_type("car", "pair", x)),
                        },
                        O1::Cdr => match x.heap() {
                            Some(Obj::Pair(_, c)) => set!(*d, c.get()),
                            _ => return Err(bad_type("cdr", "pair", x)),
                        },
                        O1::VectorLength => match x.heap() {
                            Some(Obj::Vector(v)) => set!(*d, Value::fix(v.len() as i64)),
                            _ => return Err(bad_type("vector-length", "vector", x)),
                        },
                        O1::StringLength => match x.heap() {
                            Some(Obj::Str(s)) => {
                                set!(*d, Value::fix(s.lock().unwrap().len() as i64))
                            }
                            _ => return Err(bad_type("string-length", "string", x)),
                        },
                        O1::BoxNew => set!(
                            *d,
                            alloc(Obj::Variable {
                                val: Field::new(x),
                                name: FALSE
                            })
                        ),
                        O1::VarRef | O1::VarRefChecked => match x.heap() {
                            Some(Obj::Variable { val, name }) => {
                                let v = val.get();
                                if v == UNDEFINED && matches!(op, O1::VarRefChecked) {
                                    return Err(format!(
                                        "Unbound variable: {}",
                                        printer::to_string(*name, false)
                                    ));
                                }
                                set!(*d, v)
                            }
                            _ => return Err(bad_type("variable-ref", "variable", x)),
                        },
                        O1::Sqrt => set!(*d, prims::sqrt(x)?),
                        O1::Abs => {
                            let r = match num::num(x, "abs")? {
                                num::N::I(i) => num::from_i128((i as i128).abs())?,
                                num::N::F(f) => flonum(f.abs()),
                            };
                            set!(*d, r)
                        }
                        O1::Inexact => set!(*d, flonum(num::to_f64(x, "exact->inexact")?)),
                        O1::ScmToF64 => setraw!(*d, num::to_f64(x, "scm->f64")?.to_bits()),
                        O1::F64ToScm => set!(*d, flonum(f64::from_bits(rx))),
                        O1::ScmToU64 | O1::ScmToS64 => {
                            setraw!(*d, fix_or!(x, "scm->u64", "exact integer") as u64)
                        }
                        O1::U64ToScm => set!(*d, num::from_i128(rx as i128)?),
                        O1::S64ToScm => set!(*d, num::from_i128(rx as i64 as i128)?),
                        O1::UntagFixnum => setraw!(*d, x.fix_val() as u64),
                        O1::TagFixnum => set!(*d, Value::fix(rx as i64)),
                        O1::UntagChar => setraw!(*d, rx >> 3),
                        O1::TagChar => set!(*d, Value((rx << 3) | 4)),
                        O1::CharToInteger => {
                            if !x.is_char() {
                                return Err(bad_type("char->integer", "character", x));
                            }
                            set!(*d, Value::fix(x.char_val() as i64))
                        }
                        O1::IntegerToChar => {
                            let i = fix_or!(x, "integer->char", "exact integer");
                            let c =
                                char::from_u32(i as u32).ok_or("integer->char: out of range")?;
                            set!(*d, Value::chr(c))
                        }
                        O1::FSqrt => setraw!(*d, f64::from_bits(rx).sqrt().to_bits()),
                        O1::FAbs => setraw!(*d, f64::from_bits(rx).abs().to_bits()),
                        O1::FFloor => setraw!(*d, f64::from_bits(rx).floor().to_bits()),
                        O1::FCeiling => setraw!(*d, f64::from_bits(rx).ceil().to_bits()),
                        O1::S64ToF64 => setraw!(*d, (rx as i64 as f64).to_bits()),
                        O1::Lognot => set!(*d, Value::fix(!fix_or!(x, "lognot", "integer"))),
                        O1::Identity => setraw!(*d, rx),
                        O1::AllocVector => set!(*d, vector(vec![FALSE; rx as usize])),
                        O1::Define | O1::Lookup | O1::LookupBound => {
                            let var = self.g.variable(x);
                            if matches!(op, O1::LookupBound) {
                                if let Obj::Variable { val, .. } = var.obj() {
                                    if val.get() == UNDEFINED {
                                        return Err(format!(
                                            "Unbound variable: {}",
                                            printer::to_string(x, false)
                                        ));
                                    }
                                }
                            }
                            set!(*d, var)
                        }
                    }
                }
                I::Op2 { op, d, a, b } => {
                    let (x, y) = (get!(*a), get!(*b));
                    let (rx, ry) = (x.0, y.0);
                    match op {
                        O2::Cons => set!(*d, cons(x, y)),
                        O2::Add => set!(*d, num::arith(num::Op::Add, x, y)?),
                        O2::Sub => set!(*d, num::arith(num::Op::Sub, x, y)?),
                        O2::Mul => {
                            if x.is_fix() && y.is_fix() {
                                if let Some(r) = x.fix_val().checked_mul(y.fix_val()) {
                                    if (FIX_MIN..=FIX_MAX).contains(&r) {
                                        set!(*d, Value::fix(r));
                                        continue;
                                    }
                                }
                            }
                            set!(*d, num::arith(num::Op::Mul, x, y)?)
                        }
                        O2::Div => set!(*d, num::arith(num::Op::Div, x, y)?),
                        O2::Quo => set!(*d, num::int_div(num::IntDiv::Quo, x, y)?),
                        O2::Rem => set!(*d, num::int_div(num::IntDiv::Rem, x, y)?),
                        O2::Mod => set!(*d, num::int_div(num::IntDiv::Mod, x, y)?),
                        O2::VectorRef => match x.heap() {
                            Some(Obj::Vector(v)) => {
                                let i = fix_or!(y, "vector-ref", "exact integer");
                                if i < 0 || i as usize >= v.len() {
                                    return Err(format!(
                                        "In procedure vector-ref: Argument 2 out of range: {}",
                                        i
                                    ));
                                }
                                set!(*d, v[i as usize].get())
                            }
                            _ => return Err(bad_type("vector-ref", "vector", x)),
                        },
                        O2::StringRef => match x.heap() {
                            Some(Obj::Str(s)) => {
                                let s = s.lock().unwrap();
                                let i = fix_or!(y, "string-ref", "exact integer");
                                if i < 0 || i as usize >= s.len() {
                                    return Err(format!(
                                        "In procedure string-ref: Argument 2 out of range: {}",
                                        i
                                    ));
                                }
                                let c = s[i as usize];
                                drop(s);
                                set!(*d, Value::chr(c))
                            }
                            _ => return Err(bad_type("string-ref", "string", x)),
                        },
                        O2::MakeVector => {
                            let n = fix_or!(x, "make-vector", "exact integer");
                            if n < 0 {
                                return Err(format!(
                                    "In procedure make-vector: Argument 1 out of range: {}",
                                    n
                                ));
                            }
                            set!(*d, vector(vec![y; n as usize]))
                        }
                        O2::FAdd => {
                            setraw!(*d, (f64::from_bits(rx) + f64::from_bits(ry)).to_bits())
                        }
                        O2::FSub => {
                            setraw!(*d, (f64::from_bits(rx) - f64::from_bits(ry)).to_bits())
                        }
                        O2::FMul => {
                            setraw!(*d, (f64::from_bits(rx) * f64::from_bits(ry)).to_bits())
                        }
                        O2::FDiv => {
                            setraw!(*d, (f64::from_bits(rx) / f64::from_bits(ry)).to_bits())
                        }
                        O2::UAdd => setraw!(*d, rx.wrapping_add(ry)),
                        O2::USub => setraw!(*d, rx.wrapping_sub(ry)),
                        O2::UMul => setraw!(*d, rx.wrapping_mul(ry)),
                        O2::SAdd => setraw!(*d, (rx as i64).wrapping_add(ry as i64) as u64),
                        O2::SSub => setraw!(*d, (rx as i64).wrapping_sub(ry as i64) as u64),
                        O2::SMul => setraw!(*d, (rx as i64).wrapping_mul(ry as i64) as u64),
                        O2::ULogand => setraw!(*d, rx & ry),
                        O2::ULogior => setraw!(*d, rx | ry),
                        O2::ULogxor => setraw!(*d, rx ^ ry),
                        O2::ULogsub => setraw!(*d, rx & !ry),
                        O2::URsh => setraw!(*d, if ry >= 64 { 0 } else { rx >> ry }),
                        O2::ULsh => setraw!(*d, if ry >= 64 { 0 } else { rx << ry }),
                        O2::SRsh => setraw!(*d, ((rx as i64) >> ry.min(63)) as u64),
                        O2::Logand | O2::Logior | O2::Logxor | O2::Logsub | O2::Lsh | O2::Rsh => {
                            let i = fix_or!(x, "logand", "integer");
                            let j = fix_or!(y, "logand", "integer");
                            let r: i128 = match op {
                                O2::Logand => (i & j) as i128,
                                O2::Logior => (i | j) as i128,
                                O2::Logxor => (i ^ j) as i128,
                                O2::Logsub => (i & !j) as i128,
                                O2::Lsh => {
                                    if j >= 64 {
                                        return Err(
                                            "integer overflow: bignums are not supported yet"
                                                .into(),
                                        );
                                    }
                                    (i as i128) << j
                                }
                                _ => (i >> j.min(63)) as i128,
                            };
                            set!(*d, num::from_i128(r)?)
                        }
                        O2::Eq => set!(*d, Value::bool(x == y)),
                    }
                }
                I::OpI { op, d, a, imm } => {
                    let x = get!(*a);
                    let rx = x.0;
                    let imm = *imm;
                    match op {
                        OI::AddImm => set!(*d, num::arith(num::Op::Add, x, Value::fix(imm))?),
                        OI::SubImm => set!(*d, num::arith(num::Op::Sub, x, Value::fix(imm))?),
                        OI::MulImm => set!(*d, num::arith(num::Op::Mul, x, Value::fix(imm))?),
                        OI::VectorRefImm => match x.heap() {
                            Some(Obj::Vector(v)) if (imm as usize) < v.len() => {
                                set!(*d, v[imm as usize].get())
                            }
                            _ => return Err(bad_type("vector-ref", "vector", x)),
                        },
                        OI::UAddImm => setraw!(*d, rx.wrapping_add(imm as u64)),
                        OI::USubImm => setraw!(*d, rx.wrapping_sub(imm as u64)),
                        OI::UMulImm => setraw!(*d, rx.wrapping_mul(imm as u64)),
                        OI::SAddImm => setraw!(*d, (rx as i64).wrapping_add(imm) as u64),
                        OI::SSubImm => setraw!(*d, (rx as i64).wrapping_sub(imm) as u64),
                        OI::SMulImm => setraw!(*d, (rx as i64).wrapping_mul(imm) as u64),
                        OI::URshImm => setraw!(*d, rx >> imm),
                        OI::ULshImm => setraw!(*d, rx << imm),
                        OI::SRshImm => setraw!(*d, ((rx as i64) >> imm) as u64),
                        OI::LshImm => {
                            let i = fix_or!(x, "ash", "integer");
                            set!(*d, num::from_i128((i as i128) << imm)?)
                        }
                        OI::RshImm => {
                            let i = fix_or!(x, "ash", "integer");
                            set!(*d, Value::fix(i >> imm))
                        }
                        OI::MakeVectorImm => set!(*d, vector(vec![x; imm as usize])),
                        OI::FreeRef => match x.heap() {
                            Some(Obj::Closure { free, .. }) => set!(*d, free[imm as usize].get()),
                            _ => return Err("free-ref: not a closure".into()),
                        },
                        OI::PairRef => match x.heap() {
                            Some(Obj::Pair(a, b)) => {
                                set!(*d, if imm == 0 { a.get() } else { b.get() })
                            }
                            _ => return Err("pair-ref: not a pair".into()),
                        },
                    }
                }
                I::Set2 { op, a, b } => {
                    let (x, y) = (get!(*a), get!(*b));
                    match op {
                        O2Set::SetCar => match x.heap() {
                            Some(Obj::Pair(c, _)) => c.set(y),
                            _ => return Err(bad_type("set-car!", "pair", x)),
                        },
                        O2Set::SetCdr => match x.heap() {
                            Some(Obj::Pair(_, c)) => c.set(y),
                            _ => return Err(bad_type("set-cdr!", "pair", x)),
                        },
                        O2Set::VarSet => match x.heap() {
                            Some(Obj::Variable { val, .. }) => val.set(y),
                            _ => return Err(bad_type("variable-set!", "variable", x)),
                        },
                    }
                }
                I::Set3 { op, a, b, c } => {
                    let (x, y, z) = (get!(*a), get!(*b), get!(*c));
                    match op {
                        O3Set::VectorSet => match x.heap() {
                            Some(Obj::Vector(v)) => {
                                let i = fix_or!(y, "vector-set!", "exact integer");
                                if i < 0 || i as usize >= v.len() {
                                    return Err(format!(
                                        "In procedure vector-set!: Argument 2 out of range: {}",
                                        i
                                    ));
                                }
                                v[i as usize].set(z)
                            }
                            _ => return Err(bad_type("vector-set!", "vector", x)),
                        },
                        O3Set::StringSet => match x.heap() {
                            Some(Obj::Str(s)) => {
                                let mut s = s.lock().unwrap();
                                let i = fix_or!(y, "string-set!", "exact integer");
                                if i < 0 || i as usize >= s.len() || !z.is_char() {
                                    return Err(
                                        "In procedure string-set!: Argument out of range".into()
                                    );
                                }
                                s[i as usize] = z.char_val();
                            }
                            _ => return Err(bad_type("string-set!", "string", x)),
                        },
                    }
                }
                I::SetI { op, a, imm, b } => {
                    let (x, y) = (get!(*a), get!(*b));
                    let i = *imm as usize;
                    match (op, x.heap()) {
                        (OISet::VectorSetImm, Some(Obj::Vector(v))) if i < v.len() => v[i].set(y),
                        (OISet::FreeSet, Some(Obj::Closure { free, .. })) => free[i].set(y),
                        (OISet::PairSet, Some(Obj::Pair(a, b))) => {
                            if i == 0 {
                                a.set(y)
                            } else {
                                b.set(y)
                            }
                        }
                        _ => return Err(bad_type("set", "object", x)),
                    }
                }
                I::MakeClosure { d, nfree } => {
                    let free: Box<[Field]> = (0..*nfree).map(|_| Field::new(FALSE)).collect();
                    set!(
                        *d,
                        alloc(Obj::Closure {
                            code: AtomicU32::new(u32::MAX),
                            free
                        })
                    )
                }
                I::SetCode { c, code: cs } => {
                    let x = get!(*c);
                    if let Some(Obj::Closure { code: cc, .. }) = x.heap() {
                        cc.store(raw!(*cs) as u32, Relaxed);
                    }
                }
                I::MakePairEnv { d } => set!(*d, cons(FALSE, FALSE)),
                I::Throw { op, param, args } => {
                    let vals: Vec<Value> = args.iter().map(|s| get!(*s)).collect();
                    return Err(format_throw(*op, *param, &vals));
                }
                I::Unreachable => return Err("unreachable".into()),
            }
        }
    }
}

fn format_throw(op: Value, param: Value, args: &[Value]) -> String {
    // throw/value+data: param = #(key subr message), message uses ~S/~A
    // throw/value: param = (key . subr) ; throw: args = (key args)
    let show = |v: Value| printer::to_string(v, true);
    if let Some(Obj::Vector(items)) = param.heap() {
        if items.len() == 3 {
            let subr = printer::to_string(items[1].get(), false);
            let mut msg = printer::to_string(items[2].get(), false);
            for a in args {
                if let Some(i) = msg.find("~S").or_else(|| msg.find("~A")) {
                    msg.replace_range(i..i + 2, &show(*a));
                }
            }
            return format!("In procedure {}: {}", subr, msg);
        }
    }
    format!(
        "{} {} {}",
        printer::to_string(op, false),
        show(param),
        args.iter().map(|a| show(*a)).collect::<Vec<_>>().join(" ")
    )
}
