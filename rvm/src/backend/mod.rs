//! Backend (kernel): slot allocation from liveness, stack maps, bytecode
//! emission. `Function -> Code`.
//!
//! Slot allocation: slot 0 = closure, slots 1..=n = the arguments bound by
//! the entry clause(s), then each variable gets the lowest slot not held by
//! a variable live where it is defined (SSA coloring in reverse post-order,
//! which is optimal for interference given dominance). One extra scratch
//! slot serves parallel moves. With `slot_reuse` off, every variable gets
//! its own slot (the M1 scheme), for property P6.

pub mod check;

use crate::code::bytecode::*;
use crate::code::debug::{Arity, Dbg};
use crate::code::{Func, KwSpec, StackMaps};
use crate::ir::cps::*;
use crate::ir::ops::{self, Code, Test};
use crate::ir::sexp::Sexp;
use crate::object::{self, FALSE, UNSPECIFIED, Value};
use crate::passes::Options;
use crate::passes::liveness::{self, FnInfo};
use crate::passes::solver::BitSet;
use rustc_hash::FxHashMap as HashMap;

type R<T> = Result<T, String>;

/// What the compiler needs from the runtime.
pub trait Env {
    /// The procedure object of a primitive, for `(prim name)`.
    fn builtin(&self, name: &str) -> Option<Value>;
    /// Registry index of a primitive callable through `PrimCall`.
    fn prim_index(&self, name: &str) -> Option<u16>;
    /// The root module's variable object for a symbol.
    fn toplevel_var(&mut self, name: Value) -> Value;
    /// The cache cell (a variable object) for `key`, private to the
    /// compilation unit.
    fn cache_cell(&mut self, key: &str) -> Value;
    /// The fluid holding the current module.
    fn the_module(&self) -> Value;
}

/// The prelude's name for a Guile primitive that it implements in Scheme:
/// boot-9 rebinds the plain names in the root module to wrappers that call
/// back into the primitive.
pub fn prelude_name(name: &str) -> &str {
    match name {
        "abort-to-prompt" => "%rvm-abort-to-prompt",
        "call-with-current-continuation" | "call/cc" => "%rvm-call/cc",
        "call-with-values" => "%rvm-call-with-values",
        n => n,
    }
}

/// Compile a program; returns its functions (ids starting at `base`), the
/// `kfun` label of each, and the function id of its entry thunk.
pub fn compile_program(
    prog: &Program,
    base: u32,
    env: &mut dyn Env,
    opts: Options,
) -> R<(Vec<Func>, Vec<Label>, u32)> {
    let fun_labels: Vec<Label> = prog
        .conts
        .iter()
        .enumerate()
        .filter(|(_, c)| matches!(c, Cont::Kfun { .. }))
        .map(|(l, _)| l as Label)
        .collect();
    let fid: HashMap<Label, u32> = fun_labels
        .iter()
        .enumerate()
        .map(|(i, &l)| (l, base + i as u32))
        .collect();
    let mut const_funs: HashMap<Label, Value> = HashMap::default();
    let mut funcs = Vec::new();
    let mut tl = std::time::Duration::ZERO;
    let t0 = std::time::Instant::now();
    for &l in &fun_labels {
        let a = std::time::Instant::now();
        let info = liveness::analyze(prog, l);
        tl += a.elapsed();
        let b0 = std::time::Instant::now();
        let mut fc = FnC::new(prog, &info, &fid, &mut const_funs, env, opts);
        let f = fc
            .compile()
            .map_err(|e| format!("in function at label {}: {}", l, e))?;
        static TIME_FN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *TIME_FN.get_or_init(|| std::env::var_os("RVM_TIME_FN").is_some()) && b0.elapsed().as_millis() >= 2 {
            eprintln!("[time] fn {:?} labels {} slots {} code {}: {:?}", f.name, info.labels.len(), f.nslots, f.code.len(), b0.elapsed());
        }
        funcs.push(f);
    }
    if std::env::var_os("RVM_TIME").is_some() {
        eprintln!("[time] liveness {:?} backend {:?}", tl, t0.elapsed() - tl);
    }
    let entry = *fid.get(&0).ok_or("program has no entry function")?;
    Ok((funcs, fun_labels, entry))
}

pub fn dump(f: &Func) {
    eprintln!(
        "func {} {:?} nslots={} frame={}",
        f.id, f.name, f.nslots, f.frame_len
    );
    for (pc, ins) in f.code.iter().enumerate() {
        eprintln!("  {:3} {:?}", pc, ins);
    }
    if !f.call_hints.is_empty() {
        eprintln!("  call-hints {:?}", f.call_hints.iter().map(|h| h.0).collect::<Vec<_>>());
    }
    for pc in 0..=f.code.len() as u32 {
        for (kind, m) in [("call-map ret", f.maps().at_call(pc)), ("poll-map", f.maps().at_poll(pc))] {
            if let Some(m) = m {
                eprintln!("  {} {} {:?}", kind, pc, m.slots().collect::<Vec<_>>());
            }
        }
    }
}

/// Label targets during emission: a CPS label, or (high bit) a stub.
const STUB: u32 = 1 << 31;

struct FnC<'a> {
    prog: &'a Program,
    info: &'a FnInfo,
    fid: &'a HashMap<Label, u32>,
    const_funs: &'a mut HashMap<Label, Value>,
    env: &'a mut dyn Env,
    opts: Options,
    order: Vec<Label>,
    pos: HashMap<Label, usize>,
    slot: Vec<S>,
    nslots: u32,
    scratch: S,
    max_out: u32,
    code: Vec<I>,
    label_pc: HashMap<Label, u32>,
    cur: usize,
    stubs: Vec<Label>,
    lists: Vec<Box<[S]>>,
    tables: Vec<Box<[u32]>>,
    throws: Vec<(Value, Value)>,
    kwargs: Vec<KwSpec>,
    consts: Vec<Value>,
    call_maps: Vec<(u32, BitSet)>,
    label_maps: Vec<(u32, BitSet)>,
    poll_maps: Vec<(u32, BitSet)>,
    loop_heads: Vec<Label>,
    handlers: rustc_hash::FxHashSet<Label>,
    /// Variables bound once to a constant or a primitive.
    consts_of: HashMap<Var, &'a Exp>,
    check_err: Option<String>,
    /// Call sites whose callee is known: (pc, the cache cell of the
    /// top-level binding it is read from, or the primitive itself), for
    /// the JIT (`Func::call_hints`).
    hints: Vec<(u32, Value)>,
    pending_hint: Option<Hint>,
    dbg: Dbg,
    /// `Program::strs` index -> `dbg.strs` index.
    dbg_strs: HashMap<u32, u32>,
}

/// Where a call's callee comes from.
enum Hint {
    /// A cached top-level binding (its cache key).
    Top(String),
    /// A primitive.
    Prim(Value),
}

/// Variables of this function bound to a constant or a primitive by
/// their only definition.
fn consts_of<'a>(prog: &'a Program, info: &FnInfo) -> HashMap<Var, &'a Exp> {
    // Only labels with a single predecessor: a join's vars have several
    // definitions.
    let mut npred: HashMap<Label, u32> = HashMap::default();
    let mut ss = Vec::new();
    for &l in &info.labels {
        ss.clear();
        prog.conts[l as usize].succs(&mut ss);
        for &k in &ss {
            *npred.entry(k).or_default() += 1;
        }
    }
    let mut m = HashMap::default();
    for &l in &info.labels {
        if let Cont::Kargs {
            term: Term::Continue { k, exp: exp @ (Exp::Const(_) | Exp::Prim(_)) },
            ..
        } = &prog.conts[l as usize]
        {
            if npred.get(k) != Some(&1) {
                continue;
            }
            if let Cont::Kargs { vars, .. } = &prog.conts[*k as usize] {
                if let [v] = vars.as_slice() {
                    m.insert(*v, exp);
                }
            }
        }
    }
    m
}

/// Reverse post-order of the function's labels from `kfun`.
fn rpo(prog: &Program, kfun: Label) -> Vec<Label> {
    let mut seen = rustc_hash::FxHashSet::default();
    let mut post = Vec::new();
    // iterative DFS
    let mut stack: Vec<(Label, Vec<Label>)> = Vec::new();
    let succs = |l: Label| {
        let mut s = Vec::new();
        prog.conts[l as usize].succs(&mut s);
        s.reverse();
        s
    };
    seen.insert(kfun);
    stack.push((kfun, succs(kfun)));
    while let Some((l, rest)) = stack.last_mut() {
        if let Some(n) = rest.pop() {
            if seen.insert(n) {
                let s = succs(n);
                stack.push((n, s));
            }
        } else {
            post.push(*l);
            stack.pop();
        }
    }
    post.reverse();
    post
}

impl<'a> FnC<'a> {
    fn new(
        prog: &'a Program,
        info: &'a FnInfo,
        fid: &'a HashMap<Label, u32>,
        const_funs: &'a mut HashMap<Label, Value>,
        env: &'a mut dyn Env,
        opts: Options,
    ) -> Self {
        FnC {
            prog,
            info,
            fid,
            const_funs,
            env,
            opts,
            order: vec![],
            pos: HashMap::default(),
            slot: vec![],
            nslots: 0,
            scratch: 0,
            max_out: 0,
            code: vec![],
            label_pc: HashMap::default(),
            cur: 0,
            stubs: vec![],
            lists: vec![],
            tables: vec![],
            throws: vec![],
            kwargs: vec![],
            consts: vec![],
            call_maps: vec![],
            label_maps: vec![],
            poll_maps: vec![],
            loop_heads: vec![],
            handlers: Default::default(),
            consts_of: consts_of(prog, info),
            check_err: None,
            hints: Vec::new(),
            pending_hint: None,
            dbg: Dbg::default(),
            dbg_strs: HashMap::default(),
        }
    }

    /// The fixnum constant bound to `v`, if it fits an immediate.
    fn fix_const(&self, v: Var) -> Option<i32> {
        let Some(Exp::Const(c)) = self.consts_of.get(&v) else { return None };
        let i = i32::try_from(c.int()?).ok()?;
        Value::fits_fix(i as i64).then_some(i)
    }

    fn cont(&self, l: Label) -> &'a Cont {
        &self.prog.conts[l as usize]
    }

    fn allocate_slots(&mut self) -> R<()> {
        let info = self.info;
        const UNSET: S = S::MAX;
        let nv = info.vars.len();
        let mut slot = vec![UNSET; nv];
        let Cont::Kfun {
            self_var, kentry, ..
        } = self.cont(info.kfun)
        else {
            unreachable!()
        };
        if let Some(v) = self_var {
            slot[info.vi(*v)] = 0;
        }
        let mut max_params = 0usize;
        let mut bind = |vars: &Vec<Var>, slot: &mut Vec<S>| {
            for (i, v) in vars.iter().enumerate() {
                slot[info.vi(*v)] = (1 + i) as S;
            }
            max_params = max_params.max(vars.len());
        };
        if let Some(ke) = kentry {
            match self.cont(*ke) {
                Cont::Kargs { vars, .. } => bind(vars, &mut slot),
                Cont::Kclause { .. } => {
                    let mut c = Some(*ke);
                    while let Some(cl) = c {
                        let Cont::Kclause { kbody, kalt, .. } = self.cont(cl) else {
                            return Err("bad clause chain".into());
                        };
                        let Cont::Kargs { vars, .. } = self.cont(*kbody) else {
                            return Err("clause body is not kargs".into());
                        };
                        bind(vars, &mut slot);
                        c = *kalt;
                    }
                }
                _ => return Err("unexpected function entry".into()),
            }
        }
        let mut next = 1 + max_params;
        if self.opts.slot_reuse {
            let mut used: Vec<bool> = Vec::new();
            for &l in &self.order {
                let Cont::Kargs { vars, .. } = self.cont(l) else {
                    continue;
                };
                if vars.iter().all(|v| slot[info.vi(*v)] != UNSET) {
                    continue;
                }
                let i = info.index[&l];
                let live = info.live_after_binding(i);
                used.clear();
                for w in live.iter() {
                    let s = slot[w];
                    if s != UNSET {
                        let s = s as usize;
                        if used.len() <= s {
                            used.resize(s + 1, false);
                        }
                        used[s] = true;
                    }
                }
                // Already-assigned defs of this label are taken too.
                for v in vars {
                    let s = slot[info.vi(*v)];
                    if s != UNSET {
                        let s = s as usize;
                        if used.len() <= s {
                            used.resize(s + 1, false);
                        }
                        used[s] = true;
                    }
                }
                for v in vars {
                    let j = info.vi(*v);
                    if slot[j] != UNSET {
                        continue;
                    }
                    let mut s = 1 + max_params;
                    while s < used.len() && used[s] {
                        s += 1;
                    }
                    if used.len() <= s {
                        used.resize(s + 1, false);
                    }
                    used[s] = true;
                    slot[j] = s as S;
                    next = next.max(s + 1);
                }
            }
        } else {
            for &l in &self.order {
                if let Cont::Kargs { vars, .. } = self.cont(l) {
                    for v in vars {
                        let j = info.vi(*v);
                        if slot[j] == UNSET {
                            slot[j] = next as S;
                            next += 1;
                        }
                    }
                }
            }
        }
        // Unreachable-from-defs vars (should not happen) get fresh slots.
        for s in slot.iter_mut() {
            if *s == UNSET {
                *s = next as S;
                next += 1;
            }
        }
        if next + 4 >= S::MAX as usize {
            return Err("function has too many slots".into());
        }
        self.slot = slot;
        self.scratch = next as S;
        self.nslots = next as u32 + 1;
        Ok(())
    }

    fn compile(&mut self) -> R<Func> {
        self.order = rpo(self.prog, self.info.kfun);
        self.pos = self
            .order
            .iter()
            .enumerate()
            .map(|(i, &l)| (l, i))
            .collect();
        self.allocate_slots()?;
        if self.opts.check {
            check::check_reps(self.prog, self.info)?;
            check::check_slots(self.prog, self.info, &self.slot)?;
        }
        for &l in &self.order {
            if let Cont::Kargs {
                term: Term::Prompt { kh, .. },
                ..
            } = self.cont(l)
            {
                self.handlers.insert(*kh);
            }
        }
        let Cont::Kfun { name, props, .. } = self.cont(self.info.kfun) else {
            unreachable!()
        };
        let name = name.to_literal();
        let props = if props.items().is_some() { props.to_literal() } else { crate::object::NIL };
        self.consts.push(props);

        let order = self.order.clone();
        for (i, &l) in order.iter().enumerate() {
            self.cur = i;
            let pc = self.code.len() as u32;
            self.label_pc.insert(l, pc);
            if let Some(map) = self.label_map(l) {
                self.label_maps.push((pc, map));
            }
            self.debug_label(l, pc);
            self.emit_cont(l)?;
        }
        self.debug_arities();
        // Back-edge stubs.
        let mut stub_pc = Vec::new();
        for i in 0..self.stubs.len() {
            stub_pc.push(self.code.len() as u32);
            let target = self.stubs[i];
            self.record_poll_map(target);
            self.emit(I::Loop(target));
        }
        // Patch label targets to pcs.
        let lp = &self.label_pc;
        let pc = |l: u32| -> R<u32> {
            if l & STUB != 0 {
                return Ok(stub_pc[(l & !STUB) as usize]);
            }
            lp.get(&l)
                .copied()
                .ok_or_else(|| format!("unknown label {}", l))
        };
        let mut code = std::mem::take(&mut self.code);
        for ins in code.iter_mut() {
            if let Some(t) = ins.target_mut() {
                *t = pc(*t)?;
            } else if let I::Prompt { handler, .. } = ins {
                *handler = pc(*handler)?;
            }
        }
        for t in self.tables.iter_mut() {
            for x in t.iter_mut() {
                *x = pc(*x)?;
            }
        }
        let mut entries: Vec<u32> = vec![0];
        for l in &self.loop_heads {
            entries.push(pc(*l)?);
        }
        entries.sort();
        entries.dedup();

        let maps = self.build_maps();
        if let Some(e) = self.check_err.take() {
            return Err(e);
        }
        Ok(Func {
            id: self.fid[&self.info.kfun],
            name,
            props,
            code: code.into(),
            nslots: self.nslots,
            frame_len: self.nslots + 2 + self.max_out,
            lists: std::mem::take(&mut self.lists).into(),
            tables: std::mem::take(&mut self.tables).into(),
            throws: std::mem::take(&mut self.throws).into(),
            kwargs: std::mem::take(&mut self.kwargs).into(),
            consts: std::mem::take(&mut self.consts).into(),
            call_hints: std::mem::take(&mut self.hints).into(),
            dbg: Box::leak(std::mem::take(&mut self.dbg).encode()),
            live: Default::default(),
            maps,
            native: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
            native_body: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
            counter: std::sync::atomic::AtomicU32::new(0),
            warm: std::sync::atomic::AtomicU32::new(0),
            quick: Default::default(),
            calm: Default::default(),
            stops: Default::default(),
            entries: entries.into(),
            effects: Default::default(),
            summary: &[],
            unit: &[],
        })
    }

    /// Tagged variables live at a label, as a slot set.
    fn slots_of(&self, vars: &BitSet) -> BitSet {
        let mut b = BitSet::default();
        for j in vars.iter() {
            if !self.info.raw[j] {
                b.insert(self.slot[j] as usize);
            }
        }
        b
    }

    fn label_map(&self, l: Label) -> Option<BitSet> {
        let info = self.info;
        let i = info.index[&l];
        match self.cont(l) {
            Cont::Kargs { .. } => Some(self.slots_of(&info.live_after_binding(i))),
            Cont::Kclause { kbody, .. } => {
                Some(self.slots_of(&info.live_after_binding(info.index[kbody])))
            }
            Cont::Kreceive { k, .. } => Some(self.slots_of(&info.live_through(info.index[k]))),
            Cont::Kfun {
                kentry: Some(ke), ..
            } => match self.cont(*ke) {
                Cont::Kargs { .. } => {
                    Some(self.slots_of(&info.live_after_binding(info.index[ke])))
                }
                _ => None,
            },
            _ => None,
        }
    }

    fn build_maps(&mut self) -> StackMaps {
        for maps in [&mut self.call_maps, &mut self.poll_maps, &mut self.label_maps] {
            maps.sort_by_key(|x| x.0);
        }
        // Several labels can start at the same pc (empty labels); keep the
        // last, which is the label whose code starts there.
        self.label_maps.dedup_by(|b, a| {
            let same = a.0 == b.0;
            if same {
                std::mem::swap(a, b);
            }
            same
        });
        StackMaps::new([&self.call_maps, &self.poll_maps, &self.label_maps], self.nslots as usize)
    }

    fn s(&self, v: Var) -> R<S> {
        self.info
            .var_index
            .get(&v)
            .map(|&j| self.slot[j])
            .ok_or_else(|| format!("unbound var {}", v))
    }
    fn ss(&self, vs: &[Var]) -> R<Vec<S>> {
        vs.iter().map(|&v| self.s(v)).collect()
    }
    fn emit(&mut self, i: I) {
        if let I::Call { .. } | I::TailCall { .. } = i {
            let hint = match self.pending_hint.take() {
                Some(Hint::Top(key)) => Some(self.env.cache_cell(&key)),
                Some(Hint::Prim(p)) => Some(p),
                None => None,
            };
            if let Some(h) = hint {
                self.hints.push((self.code.len() as u32, h));
            }
        }
        self.code.push(i);
    }
    fn f(&self) -> S {
        (self.nslots + 2) as S
    }
    fn is_backward(&self, k: Label) -> bool {
        self.pos.get(&k).is_some_and(|&p| p <= self.cur)
    }
    /// Target for a branch to `k`: backward branches go through a stub
    /// that polls (safepoint on every loop back-edge).
    fn target(&mut self, k: Label) -> u32 {
        if self.is_backward(k) {
            self.loop_heads.push(k);
            self.stubs.push(k);
            STUB | (self.stubs.len() as u32 - 1)
        } else {
            k
        }
    }
    fn goto(&mut self, k: Label) {
        if self.is_backward(k) {
            self.loop_heads.push(k);
            self.record_poll_map(k);
            self.emit(I::Loop(k));
        } else if self.order.get(self.cur + 1) != Some(&k) {
            self.emit(I::Jmp(k));
        }
    }
    fn list(&mut self, ss: Vec<S>) -> u32 {
        self.lists.push(ss.into());
        self.lists.len() as u32 - 1
    }
    fn konst(&mut self, d: S, v: Value) {
        if v.is_heap() {
            self.consts.push(v);
        }
        self.emit(I::Const(d, v));
    }
    /// Exact map for a poll that is about to transfer to `target`: what is
    /// live once `target` has bound its variables.
    fn record_poll_map(&mut self, target: Label) {
        let i = self.info.index[&target];
        let live = self.info.live_after_binding(i);
        let b = self.slots_of(&live);
        self.check_map(&live, &b);
        self.poll_maps.push((self.code.len() as u32, b));
    }

    fn check_map(&mut self, live: &BitSet, b: &BitSet) {
        if self.opts.check && self.check_err.is_none() {
            let pc = self.code.len() as u32;
            if let Err(e) = check::check_map(self.info, &self.slot, live, b, pc) {
                self.check_err = Some(e);
            }
        }
    }

    fn record_call_map(&mut self, recv_label: Label) {
        let info = self.info;
        let i = info.index[&recv_label];
        let live = match self.cont(recv_label) {
            Cont::Kreceive { k, .. } => info.live_through(info.index[k]),
            _ => info.live_through(i),
        };
        let b = self.slots_of(&live);
        self.check_map(&live, &b);
        let ret_pc = self.code.len() as u32; // pc after the call instruction
        self.call_maps.push((ret_pc, b));
    }

    fn dbg_str(&mut self, i: u32) -> u32 {
        if let Some(&x) = self.dbg_strs.get(&i) {
            return x;
        }
        let x = self.dbg.strs.len() as u32;
        self.dbg.strs.push(self.prog.strs[i as usize].to_string());
        self.dbg_strs.insert(i, x);
        x
    }

    /// Debug tables for label `l`, whose code starts at `pc`: its source
    /// location and the variables it binds.
    fn debug_label(&mut self, l: Label, pc: u32) {
        if let Some((file, line, col)) = self.prog.src(l) {
            let e = (pc, self.dbg_str(file), line, col);
            match self.dbg.srcs.last_mut() {
                // The label before this one emitted nothing.
                Some(last) if last.0 == pc => *last = e,
                Some(last) if (last.1, last.2, last.3) == (e.1, e.2, e.3) => {}
                _ => self.dbg.srcs.push(e),
            }
        }
        self.debug_binds(l, pc);
    }

    /// The variables label `l` binds are in their slots from `pc` on.
    fn debug_binds(&mut self, l: Label, pc: u32) {
        if let Cont::Kargs { names, vars, .. } = self.cont(l) {
            for (&n, &v) in names.iter().zip(vars) {
                let s = self.slot[self.info.vi(v)];
                if s != S::MAX {
                    let n = self.dbg_str(n);
                    self.dbg.binds.push((pc, s as u32, n));
                }
            }
        }
    }

    /// The function's clauses, and which code belongs to which: a label
    /// belongs to the first clause that reaches it.
    fn debug_arities(&mut self) {
        let Cont::Kfun { kentry: Some(ke), .. } = self.cont(self.info.kfun) else { return };
        let mut clause: HashMap<Label, u32> = HashMap::default();
        let mut next = Some(*ke);
        while let Some(l) = next {
            let i = self.dbg.arities.len() as u32;
            let mut a = Arity::default();
            let body = match self.cont(l) {
                Cont::Kclause { req, opt, rest, kws, allow_other_keys, names, kbody, kalt } => {
                    let Cont::Kargs { vars, .. } = self.cont(*kbody) else { return };
                    let ns: Vec<u32> = names.iter().map(|&n| self.dbg_str(n)).collect();
                    a.req = ns[..*req].to_vec();
                    a.opt = ns[*req..req + opt].to_vec();
                    a.rest = rest.then(|| ns[req + opt]);
                    for (k, v) in kws {
                        let at = vars.iter().position(|x| x == v).map_or(0, |p| p as u32 + 1);
                        self.dbg.strs.push(k.clone());
                        a.kws.push((self.dbg.strs.len() as u32 - 1, at));
                    }
                    a.allow_other_keys = *allow_other_keys;
                    clause.insert(l, i);
                    next = *kalt;
                    *kbody
                }
                // A function that is only called directly: no clause.
                Cont::Kargs { names, .. } => {
                    a.req = names.iter().map(|&n| self.dbg_str(n)).collect();
                    next = None;
                    l
                }
                _ => return,
            };
            self.dbg.arities.push(a);
            let mut work = vec![body];
            let mut succs = Vec::new();
            while let Some(k) = work.pop() {
                if clause.contains_key(&k) || !self.pos.contains_key(&k) {
                    continue;
                }
                clause.insert(k, i);
                succs.clear();
                self.cont(k).succs(&mut succs);
                work.extend(succs.iter().copied());
            }
        }
        for &l in &self.order {
            if let (Some(&c), Some(&pc)) = (clause.get(&l), self.label_pc.get(&l)) {
                if self.dbg.clauses.last().is_none_or(|last| last.1 != c) {
                    self.dbg.clauses.push((pc, c));
                }
            }
        }
    }

    fn emit_cont(&mut self, l: Label) -> R<()> {
        match self.cont(l) {
            Cont::Kfun { kentry, .. } => {
                if let Some(k) = kentry {
                    if matches!(self.cont(*k), Cont::Kargs { .. }) {
                        self.record_poll_map(*k);
                        // The arguments are bound at the entry poll.
                        self.debug_binds(*k, self.code.len() as u32);
                        self.emit(I::Enter);
                    }
                    self.goto(*k);
                } else {
                    // `(case-lambda)': no clause accepts any argument count.
                    self.emit(I::Arity { req: u16::MAX, opt: 0, rest: false, alt: NO_ALT });
                    self.emit(I::Unreachable);
                }
            }
            Cont::Kclause {
                req,
                opt,
                rest,
                kbody,
                kalt,
                kws,
                allow_other_keys,
                ..

            } => {
                if kws.is_empty() {
                    self.emit(I::Arity {
                        req: *req as u16,
                        opt: *opt as u16,
                        rest: *rest,
                        alt: kalt.unwrap_or(NO_ALT),
                    });
                } else {
                    // Body variables are bound to slots 1.. in order.
                    let Cont::Kargs { vars, .. } = self.cont(*kbody) else {
                        return Err("clause body is not kargs".into());
                    };
                    let mut keys = Vec::new();
                    for (k, v) in kws {
                        let i = vars
                            .iter()
                            .position(|x| x == v)
                            .ok_or("keyword variable not in clause body")?;
                        let kv = object::keyword(object::intern(k));
                        crate::code::cache::note(kv, || crate::code::cache::Recipe::Lit(Sexp::Keyword(k.as_str().into())));
                        keys.push((kv, (1 + i) as S));
                    }
                    self.kwargs.push(KwSpec {
                        keys: keys.into(),
                        allow_other: *allow_other_keys,
                        rest_slot: (1 + req + opt) as S,
                    });
                    self.emit(I::ArityKw {
                        req: *req as u16,
                        opt: *opt as u16,
                        rest: *rest,
                        alt: kalt.unwrap_or(NO_ALT),
                        kw: (self.kwargs.len() - 1) as u32,
                    });
                }
                self.record_poll_map(*kbody);
                self.debug_binds(*kbody, self.code.len() as u32);
                self.emit(I::Enter);
                self.goto(*kbody);
            }
            Cont::Kreceive { req, rest, k } if self.handlers.contains(&l) => {
                // Prompt handler: an abort delivers (continuation, args...)
                // at the outgoing area, as if a call had returned.
                let Cont::Kargs { vars, .. } = self.cont(*k) else {
                    return Err("kreceive target".into());
                };
                let ds = self.ss(&vars[..*req])?;
                let rest = if *rest { self.s(vars[*req])? } else { NO_REST };
                let f = self.f();
                let list = self.list(ds);
                self.emit(I::Recv { f, rest, list });
                self.goto(*k);
            }
            Cont::Ktail | Cont::Kreceive { .. } => {}
            Cont::Kargs { term, .. } => self.emit_term(term)?,
        }
        Ok(())
    }

    fn emit_term(&mut self, t: &Term) -> R<()> {
        match t {
            Term::Continue { k, exp } => {
                let exp = normalize(exp);
                let exp = exp.as_ref().unwrap_or(exp_ref(t));
                match self.cont(*k) {
                    Cont::Ktail => self.emit_tail(exp),
                    Cont::Kargs { vars, .. } => {
                        let vars = vars.clone();
                        self.emit_to_vars(exp, &vars, *k)?;
                        self.goto(*k);
                        Ok(())
                    }
                    Cont::Kreceive { req, rest, k: k2 } => {
                        let Cont::Kargs { vars, .. } = self.cont(*k2) else {
                            return Err("kreceive target".into());
                        };
                        let ds = self.ss(&vars[..*req])?;
                        let rest = if !*rest {
                            NO_REST
                        } else if self.dead_at(*k2, vars[*req]) {
                            DROP_REST
                        } else {
                            self.s(vars[*req])?
                        };
                        let f = self.f();
                        match exp {
                            Exp::Call { proc, args } => {
                                self.outgoing(Some(*proc), args)?;
                                self.emit(I::Call {
                                    f,
                                    nargs: args.len() as u16,
                                });
                            }
                            Exp::CallK { k: kf, proc, args } => {
                                self.outgoing(*proc, args)?;
                                let func = self.fid[kf];
                                self.emit(I::CallK {
                                    f,
                                    nargs: args.len() as u16,
                                    func,
                                });
                            }
                            _ => return Err(format!("non-call into kreceive: {:?}", exp)),
                        }
                        self.record_call_map(*k);
                        let list = self.list(ds);
                        self.emit(I::Recv { f, rest, list });
                        self.goto(*k2);
                        Ok(())
                    }
                    _ => Err("continue to unexpected continuation".into()),
                }
            }
            Term::Branch {
                kf,
                kt,
                op,
                param,
                args,
            } => {
                // Fall through to whichever successor comes next.
                let next = self.order.get(self.cur + 1).copied();
                if next == Some(*kt) && !self.is_backward(*kf) {
                    let t = self.target(*kf);
                    self.emit_branch(op, param, args, t, true)?;
                } else {
                    let t = self.target(*kt);
                    self.emit_branch(op, param, args, t, false)?;
                    self.goto(*kf);
                }
                Ok(())
            }
            Term::Switch { kf, kts, arg } => {
                let a = self.s(*arg)?;
                let mut tab: Vec<u32> = Vec::new();
                for k in kts {
                    let t = self.target(*k);
                    tab.push(t);
                }
                let d = self.target(*kf);
                tab.push(d);
                self.tables.push(tab.into());
                let table = self.tables.len() as u32 - 1;
                self.emit(I::Switch { a, table });
                Ok(())
            }
            Term::Throw { op, param, args } => {
                let args = self.ss(args)?;
                let key = object::intern(op);
                crate::code::cache::note(key, || crate::code::cache::Recipe::Lit(Sexp::Sym(op.as_str().into())));
                let p = param.to_literal();
                if p.is_heap() {
                    self.consts.push(p);
                }
                self.throws.push((key, p));
                let idx = self.throws.len() as u32 - 1;
                let list = self.list(args);
                self.emit(I::Throw { idx, list });
                Ok(())
            }
            Term::Prompt {
                k,
                kh,
                escape,
                tag,
            } => {
                let tag = self.s(*tag)?;
                // The handler is a kreceive: an abort delivers its values
                // at the outgoing area, like a call return.
                let handler = *kh;
                self.emit(I::Prompt {
                    tag,
                    escape: *escape,
                    handler,
                });
                self.goto(*k);
                Ok(())
            }
        }
    }

}

fn exp_ref(t: &Term) -> &Exp {
    match t {
        Term::Continue { exp, .. } => exp,
        _ => unreachable!(),
    }
}

/// Rewrite primcalls that are really calls.
fn normalize(exp: &Exp) -> Option<Exp> {
    match exp {
        Exp::Primcall { name, args, .. } if name == "call-thunk/no-inline" => Some(Exp::Call {
            proc: args[0],
            args: vec![],
        }),
        _ => None,
    }
}

impl<'a> FnC<'a> {
    /// Write proc and args into the outgoing area.
    fn outgoing(&mut self, proc: Option<Var>, args: &[Var]) -> R<()> {
        let f = self.f();
        match proc {
            Some(p) => {
                let s = self.s(p)?;
                self.emit(I::Mov(f, s));
                self.pending_hint = match (self.prog.top_procs.get(&p), self.consts_of.get(&p)) {
                    (Some(key), _) => Some(Hint::Top(key.clone())),
                    (None, Some(Exp::Prim(name))) => self.env.builtin(name).map(Hint::Prim),
                    _ => None,
                };
            }
            // A known callee without a closure never reads its slot 0.
            None => {}
        }
        for (i, a) in args.iter().enumerate() {
            let s = self.s(*a)?;
            self.emit(I::Mov(f + 1 + i as S, s));
        }
        self.max_out = self.max_out.max(1 + args.len() as u32);
        Ok(())
    }

    fn emit_tail(&mut self, exp: &Exp) -> R<()> {
        let f = self.f();
        match exp {
            Exp::Call { proc, args } => {
                self.outgoing(Some(*proc), args)?;
                self.emit(I::TailCall {
                    f,
                    nargs: args.len() as u16,
                });
            }
            Exp::CallK { k, proc, args } => {
                self.outgoing(*proc, args)?;
                let func = self.fid[k];
                self.emit(I::TailCallK {
                    f,
                    nargs: args.len() as u16,
                    func,
                });
            }
            Exp::Values(vs) if vs.len() == 1 => {
                let s = self.s(vs[0])?;
                self.emit(I::Ret1(s));
            }
            Exp::Values(vs) => {
                let ss = self.ss(vs)?;
                let list = self.list(ss);
                self.emit(I::Ret { list });
            }
            _ => {
                let d = self.scratch;
                if self.emit_value(exp, d)? {
                    self.emit(I::Ret1(d));
                } else {
                    let list = self.list(vec![]);
                    self.emit(I::Ret { list });
                }
            }
        }
        Ok(())
    }

    fn emit_to_vars(&mut self, exp: &Exp, vars: &[Var], k: Label) -> R<()> {
        let f = self.f();
        let ds = self.ss(vars)?;
        match exp {
            Exp::Call { proc, args } => {
                self.outgoing(Some(*proc), args)?;
                self.emit(I::Call {
                    f,
                    nargs: args.len() as u16,
                });
                self.record_call_map(k);
                self.recv_exact(f, ds);
            }
            Exp::CallK { k: kf, proc, args } => {
                self.outgoing(*proc, args)?;
                let func = self.fid[kf];
                self.emit(I::CallK {
                    f,
                    nargs: args.len() as u16,
                    func,
                });
                self.record_call_map(k);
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
                let d = ds.first().copied().unwrap_or(self.scratch);
                let produced = self.emit_value(exp, d)?;
                if !produced && !ds.is_empty() {
                    self.emit(I::Const(d, UNSPECIFIED));
                }
            }
        }
        Ok(())
    }

    /// `v`, bound at label `k`, is never read.
    fn dead_at(&self, k: Label, v: Var) -> bool {
        match (self.info.index.get(&k), self.info.var_index.get(&v)) {
            (Some(&i), Some(&j)) => !self.info.live_after_binding(i).contains(j),
            _ => false,
        }
    }

    fn recv_exact(&mut self, f: S, ds: Vec<S>) {
        if ds.len() == 1 {
            self.emit(I::Recv1 { f, d: ds[0] });
        } else {
            let list = self.list(ds);
            self.emit(I::Recv {
                f,
                rest: NO_REST,
                list,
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
            if let Some(i) =
                (0..moves.len()).find(|&i| !moves.iter().any(|&(_, s)| s == moves[i].0))
            {
                let (d, s) = moves.remove(i);
                self.emit(I::Mov(d, s));
            } else {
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
        *self
            .const_funs
            .entry(l)
            .or_insert_with(|| {
                let v = object::immortal_closure(id);
                crate::code::cache::note(v, || crate::code::cache::Recipe::Closure(id));
                v
            })
    }

    /// Emit an expression whose result (if any) goes to `d`.
    /// Returns whether a value was produced.
    fn emit_value(&mut self, exp: &Exp, d: S) -> R<bool> {
        match exp {
            Exp::Const(v) => {
                let v = v.to_literal();
                self.konst(d, v)
            }
            Exp::Unspecified => self.emit(I::Const(d, UNSPECIFIED)),
            Exp::Prim(name) => match self.env.builtin(name) {
                Some(v) => self.konst(d, v),
                None => {
                    // Guile primitives the prelude implements in Scheme
                    // (abort-to-prompt, call/cc, ...): read the top-level
                    // variable when the code runs.
                    let var = self.env.toplevel_var(object::intern(prelude_name(name)));
                    self.konst(d, var);
                    self.emit(I::Op1 {
                        op: O1::VarRefChecked,
                        d,
                        a: d,
                    });
                }
            },
            Exp::ConstFun(l) => {
                let v = self.const_fun(*l);
                self.konst(d, v);
            }
            Exp::Code(l) => {
                let id = self.fid[l];
                self.emit(I::Code(d, id));
            }
            Exp::Primcall { name, param, args } => {
                return self.emit_primcall(name, param, args, d);
            }
            Exp::Values(_) | Exp::Call { .. } | Exp::CallK { .. } => {
                return Err("unexpected call/values".into());
            }
        }
        Ok(true)
    }

    /// Emit a primcall; whether it leaves a value in `d`.
    fn emit_primcall(&mut self, name: &str, param: &Sexp, args: &[Var], d: S) -> R<bool> {
        let a = self.ss(args)?;
        let arg = |i: usize| -> R<S> { a.get(i).copied().ok_or_else(|| format!("{}: missing argument {}", name, i)) };
        let imm = || -> R<i64> { ops::index(param).ok_or_else(|| format!("{}: expected an integer param", name)) };
        let t = self.scratch;
        let Some(op) = ops::find(name).filter(|_| name != "values" || a.len() == 1) else {
            return self.emit_prim(name, &a, d);
        };
        match op.code {
            Code::Op1(op) => self.emit(I::Op1 { op, d, a: arg(0)? }),
            Code::Op2(op) => self.emit(I::Op2 { op, d, a: arg(0)?, b: arg(1)? }),
            Code::Element(op) => self.emit(I::Op2 { op, d, a: arg(0)?, b: arg(2)? }),
            Code::OpI(op) => match (op, param.int().filter(|&i| Value::fits_fix(i))) {
                // An immediate beyond the fixnum range (a folded bignum) is
                // an ordinary constant operand.
                (OI::MulImm, None) => self.emit_param(O2::Mul, param, d, arg(0)?)?,
                // As is a count that the program computes.
                (OI::LshImm, None) => self.emit_param(O2::Lsh, param, d, arg(0)?)?,
                (OI::RshImm, None) => self.emit_param(O2::Rsh, param, d, arg(0)?)?,
                _ => self.emit(I::OpI { op, d, a: arg(0)?, imm: imm()? }),
            },
            Code::Param(op) => self.emit_param(op, param, d, arg(0)?)?,
            Code::Set2(op) => {
                self.emit(I::Set2 { op, a: arg(0)?, b: arg(1)? });
                return Ok(false);
            }
            Code::SetElement(op) => {
                self.emit(I::Set3 { op, a: arg(0)?, b: arg(2)?, c: arg(3)? });
                return Ok(false);
            }
            Code::Set3(op) => {
                self.emit(I::Set3 { op, a: arg(0)?, b: arg(1)?, c: arg(2)? });
                return self.stored(name, d, arg(2)?);
            }
            Code::SetI(op) => {
                self.emit(I::SetI { op, a: arg(0)?, b: arg(1)?, imm: imm()? });
                return self.stored(name, d, arg(1)?);
            }
            Code::Own(_) => match name {
                "values" => {
                    if a[0] != d {
                        self.emit(I::Mov(d, a[0]));
                    }
                }
                "string-utf8-length" => {
                    self.emit_prim(name, &a, d)?;
                    self.emit(I::Op1 { op: O1::UntagFixnum, d, a: d });
                }
                "push-dynamic-state" => self.emit(I::PushState { a: arg(0)? }),
                "pop-dynamic-state" => return self.emit_prim("%pop-dynamic-state", &a, d),
                // --- top level ---
                "current-module" => {
                    let fl = self.env.the_module();
                    self.konst(d, fl);
                    self.emit(I::Op1 { op: O1::FluidRef, d, a: d });
                }
                // Per-unit cache cells (passes::toplevel names them).
                "cache-ref" | "cache-set!" => {
                    let Sexp::Str(key) = param else { return Err(format!("{}: unlowered key", name)) };
                    let cell = self.env.cache_cell(key);
                    if name == "cache-ref" {
                        self.konst(d, cell);
                        self.emit(I::Op1 { op: O1::VarRef, d, a: d });
                    } else {
                        self.konst(t, cell);
                        self.emit(I::Set2 { op: O2Set::CacheSet, a: t, b: arg(0)? });
                        return Ok(false);
                    }
                }
                // Built in the scratch slot: `d` may reuse the code's slot.
                "make-closure" => {
                    self.emit(I::MakeClosure { d: t, nfree: imm()? as u32 });
                    self.emit(I::SetCode { c: t, code: arg(0)? });
                    if d != t {
                        self.emit(I::Mov(d, t));
                    }
                }
                // (Its size is an argument without a param.)
                "allocate-vector" if param.int().is_none() => self.emit(I::Op1 { op: O1::AllocVector, d, a: arg(0)? }),
                "allocate-vector" | "allocate-vector/immediate" => {
                    self.emit(I::Const(t, FALSE));
                    self.emit(I::OpI { op: OI::MakeVectorImm, d, a: t, imm: imm()? });
                }
                "load-u64" | "load-s64" => {
                    let w = param.word().ok_or_else(|| format!("{}: expected a 64-bit param", name))?;
                    self.emit(I::Raw(d, w));
                }
                "load-f64" => {
                    let f = param.as_f64().ok_or("load-f64 param")?;
                    self.emit(I::Raw(d, f.to_bits()));
                }
                "load-const/unlikely" => self.konst(d, param.to_literal()),
                // --- the dynamic state ---
                "push-fluid" => {
                    self.emit(I::PushFluid { a: arg(0)?, b: arg(1)? });
                    return Ok(false);
                }
                "pop-fluid" => {
                    self.emit(I::PopFluid);
                    return Ok(false);
                }
                "wind" => {
                    self.emit(I::Wind { a: arg(0)?, b: arg(1)? });
                    return Ok(false);
                }
                "unwind" => {
                    self.emit(I::Unwind);
                    return Ok(false);
                }
                // --- generic arithmetic ---
                "add" => self.emit(I::Add { d, a: arg(0)?, b: arg(1)? }),
                "sub" => self.emit(I::Sub { d, a: arg(0)?, b: arg(1)? }),
                // (- 0 x), as Guile's lower-primcalls has it.
                "neg" => {
                    self.konst(t, Value::fix(0));
                    self.emit(I::Sub { d, a: t, b: arg(0)? });
                }
                "add/immediate" | "sub/immediate" => {
                    let (add, a) = (name == "add/immediate", arg(0)?);
                    match param.int().filter(|&i| Value::fits_fix(i)) {
                        Some(imm) if add => self.emit(I::AddImm { d, a, imm }),
                        Some(imm) => self.emit(I::SubImm { d, a, imm }),
                        None => {
                            self.konst(t, param.to_literal());
                            self.emit(if add { I::Add { d, a, b: t } } else { I::Sub { d, a, b: t } });
                        }
                    }
                }
                _ => return Err(format!("{}: not lowered", name)),
            },
        }
        Ok(true)
    }

    /// `op` on `a` and the parameter, as an operand.
    fn emit_param(&mut self, op: O2, param: &Sexp, d: S, a: S) -> R<()> {
        let t = self.scratch;
        match op.reps().0 {
            [_, Rep::Double] => self.emit(I::Raw(t, param.as_f64().ok_or("expected a number as param")?.to_bits())),
            // (A count past 64 bits: the conversion answers it.)
            [Rep::Value, Rep::Word] => {
                self.konst(t, param.to_literal());
                self.emit(I::Op1 { op: O1::ScmToU64, d: t, a: t });
            }
            [_, Rep::Word] => self.emit(I::Raw(t, param.word().ok_or("expected a 64-bit param")?)),
            _ => self.konst(t, param.to_literal()),
        }
        self.emit(I::Op2 { op, d, a, b: t });
        Ok(())
    }

    /// The result of a store of `x`: Guile's struct-set! (a call to the C
    /// primitive) returns the value, and r6rs enums rely on it.
    fn stored(&mut self, name: &str, d: S, x: S) -> R<bool> {
        let returns = name.starts_with("struct-set!") && d != self.scratch;
        if returns {
            self.emit(I::Mov(d, x));
        }
        Ok(returns)
    }

    /// Call the primitive `name`.
    fn emit_prim(&mut self, name: &str, args: &[S], d: S) -> R<bool> {
        let f = self.f();
        let (id, nargs) = match self.env.prim_index(name) {
            Some(id) => {
                for (i, s) in args.iter().enumerate() {
                    self.emit(I::Mov(f + 1 + i as S, *s));
                }
                (id, args.len())
            }
            None => {
                // Not implemented yet: raise when (if) it runs.
                if std::env::var("RVM_WARN_UNSUPPORTED").is_ok() {
                    eprintln!("warning: unsupported primcall {}", name);
                }
                let id = self.env.prim_index("%unsupported-primcall").ok_or_else(|| format!("unsupported primcall {}", name))?;
                self.konst(f + 1, object::literal_string(name));
                (id, 1)
            }
        };
        self.max_out = self.max_out.max(1 + nargs as u32);
        self.emit(I::PrimCall { d, id, f, nargs: nargs as u16 });
        Ok(true)
    }

    fn emit_branch(&mut self, name: &str, param: &Sexp, args: &[Var], t: u32, neg: bool) -> R<()> {
        let s = self.ss(args)?;
        let a = s[0];
        let b = s.get(1).copied().unwrap_or(a);
        // A comparison with a small constant, and on which side that is.
        let (left, right) = match args {
            [x, y] => (self.fix_const(*x), self.fix_const(*y)),
            _ => (None, None),
        };
        let small = |of: CmpI, swapped: CmpI| match (left, right) {
            (_, Some(imm)) => Some(I::BrCmpI { op: of, neg, a, t, imm }),
            (Some(imm), None) => Some(I::BrCmpI { op: swapped, neg, a: b, t, imm }),
            _ => None,
        };
        let ins = match ops::test(name) {
            Test::False => I::BrFalse { neg, a, t },
            Test::One(op) => I::Br1 { op, neg, a, t },
            Test::Two(op) => I::Br2 { op, neg, a, b, t },
            Test::Eq => I::BrEq { neg, a, b, t },
            Test::Lt => small(CmpI::Lt, CmpI::Gt).unwrap_or(I::BrLt { neg, a, b, t }),
            Test::NumEq => small(CmpI::Eq, CmpI::Eq).unwrap_or(I::BrNumEq { neg, a, b, t }),
            Test::Le => small(CmpI::Le, CmpI::Ge).unwrap_or(I::Br2 { op: B2::Le, neg, a, b, t }),
            Test::Imm(op) => {
                let wide = param.word().ok_or_else(|| format!("{}: expected a 64-bit param", name))? as i64;
                match i32::try_from(wide) {
                    Ok(imm) => I::BrImm { op, neg, a, t, imm },
                    // Too wide for the instruction: compare against a register.
                    Err(_) => {
                        let r = self.scratch;
                        self.emit(I::Raw(r, wide as u64));
                        let (op, a, b) = match op {
                            BImm::U64Lt => (B2::U64Lt, a, r),
                            BImm::ImmU64Lt => (B2::U64Lt, r, a),
                            BImm::U64Eq => (B2::U64Eq, a, r),
                            BImm::S64Lt => (B2::S64Lt, a, r),
                            BImm::ImmS64Lt => (B2::S64Lt, r, a),
                            BImm::S64Eq => (B2::S64Eq, a, r),
                        };
                        I::Br2 { op, neg, a, b, t }
                    }
                }
            }
            Test::Constant => {
                let c = param.to_literal();
                if c.is_heap() {
                    self.consts.push(c);
                }
                I::BrConst { neg, a, t, c }
            }
            // A predicate a plugin implements (hash-table?, syntax?, port?):
            // call it, then branch on the result.
            Test::Call => {
                if self.env.prim_index(name).is_none() {
                    return Err(format!("unsupported branch op {}", name));
                }
                let r = self.scratch;
                self.emit_prim(name, &s, r)?;
                I::BrFalse { neg: !neg, a: r, t }
            }
        };
        self.emit(ins);
        Ok(())
    }
}
