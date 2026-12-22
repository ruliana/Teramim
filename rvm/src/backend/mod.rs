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
use crate::ir::sexp::Sexp;
use crate::object::{self, FALSE, UNSPECIFIED, Value};
use crate::passes::Options;
use crate::passes::liveness::{self, FnInfo};
use crate::passes::solver::BitSet;
use rustc_hash::FxHashMap as HashMap;
use std::sync::Arc;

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

/// Compile a program; returns its functions (ids starting at `base`) and
/// the function id of its entry thunk.
pub fn compile_program(
    prog: &Arc<Program>,
    base: u32,
    env: &mut dyn Env,
    opts: Options,
) -> R<(Vec<Func>, u32)> {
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
        if opts.dump {
            dump(&f);
        }
        funcs.push(f);
    }
    if std::env::var_os("RVM_TIME").is_some() {
        eprintln!("[time] liveness {:?} backend {:?}", tl, t0.elapsed() - tl);
    }
    let entry = *fid.get(&0).ok_or("program has no entry function")?;
    Ok((funcs, entry))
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
    for &(pc, _) in &f.maps.calls {
        let sl: Vec<usize> = crate::code::StackMaps::slots(f.maps.at_call(pc).unwrap()).collect();
        eprintln!("  call-map ret {} {:?}", pc, sl);
    }
    for &(pc, _) in &f.maps.polls {
        let sl: Vec<usize> = crate::code::StackMaps::slots(f.maps.at_poll(pc).unwrap()).collect();
        eprintln!("  poll-map {} {:?}", pc, sl);
    }
}

/// Label targets during emission: a CPS label, or (high bit) a stub.
const STUB: u32 = 1 << 31;

struct FnC<'a> {
    prog: &'a Arc<Program>,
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
        prog: &'a Arc<Program>,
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
            match ins {
                I::Jmp(t)
                | I::Loop(t)
                | I::Br1 { t, .. }
                | I::BrFalse { t, .. }
                | I::Br2 { t, .. }
                | I::BrEq { t, .. }
                | I::BrConst { t, .. }
                | I::BrCode { t, .. }
                | I::PrimFast { t, .. }
                | I::BrImm { t, .. }
                | I::BrCmpI { t, .. }
                | I::BrLt { t, .. }
                | I::BrNumEq { t, .. } => *t = pc(*t)?,
                I::Prompt { handler, .. } => *handler = pc(*handler)?,
                I::Arity { alt, .. } | I::ArityKw { alt, .. } if *alt != NO_ALT => *alt = pc(*alt)?,
                _ => {}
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
            dbg: std::mem::take(&mut self.dbg).encode(),
            maps,
            native: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
            native_body: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
            counter: std::sync::atomic::AtomicU32::new(0),
            entries: entries.into(),
            cps: Some((self.prog.clone(), self.info.kfun)),
            eff: Default::default(),
            eff_memo: std::sync::atomic::AtomicU8::new(crate::code::NO_EFFECTS_YET),
            observed: std::sync::atomic::AtomicU8::new(0),
        })
    }

    /// Tagged variables live at a label, as a slot set.
    fn slots_of(&self, vars: &BitSet) -> BitSet {
        let mut b = BitSet::new(self.nslots as usize);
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
        let wpm = (self.nslots as usize).div_ceil(64).max(1);
        let mut bits = Vec::new();
        let mut push = |b: &BitSet| -> u32 {
            let start = bits.len() as u32;
            let mut words = vec![0u64; wpm];
            for s in b.iter() {
                words[s / 64] |= 1 << (s % 64);
            }
            bits.extend(words);
            start
        };
        let mut calls: Vec<(u32, u32)> = self.call_maps.iter().map(|(pc, b)| (*pc, push(b))).collect();
        calls.sort_by_key(|x| x.0);
        let mut polls: Vec<(u32, u32)> = self.poll_maps.iter().map(|(pc, b)| (*pc, push(b))).collect();
        polls.sort_by_key(|x| x.0);
        let mut labels: Vec<(u32, u32)> = self.label_maps.iter().map(|(pc, b)| (*pc, push(b))).collect();
        labels.sort_by_key(|x| x.0);
        // Several labels can start at the same pc (empty labels); keep the
        // last, which is the label whose code starts there.
        labels.dedup_by(|b, a| {
            if a.0 == b.0 {
                a.1 = b.1;
                true
            } else {
                false
            }
        });
        StackMaps {
            calls,
            polls,
            labels,
            bits,
            words_per_map: wpm as u32,
        }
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
                    // Use the prelude's own name: boot-9 rebinds the
                    // plain names in the root module to wrappers that
                    // call back into the primitive.
                    let name = match name.as_str() {
                        "abort-to-prompt" => "%rvm-abort-to-prompt",
                        "call-with-current-continuation" | "call/cc" => "%rvm-call/cc",
                        "call-with-values" => "%rvm-call-with-values",
                        n => n,
                    };
                    let var = self.env.toplevel_var(object::intern(name));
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

    fn emit_primcall(&mut self, name: &str, param: &Sexp, args: &[Var], d: S) -> R<bool> {
        let a = self.ss(args)?;
        let arg = |i: usize| -> R<S> {
            a.get(i)
                .copied()
                .ok_or_else(|| format!("{}: missing argument {}", name, i))
        };
        let imm = || -> R<i64> {
            param
                .int()
                .ok_or_else(|| format!("{}: expected integer param", name))
        };
        // (kind . index) annotation used by Guile's low-level memory ops.
        let ann = || -> R<(String, i64)> {
            let (k, i) = param.pair().ok_or("bad annotation")?;
            let k = k.sym().ok_or("bad annotation")?.to_string();
            let i = i.int().ok_or("bad annotation")?;
            Ok((k, i))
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
        macro_rules! set2 {
            ($op:ident) => {{
                self.emit(I::Set2 {
                    op: O2Set::$op,
                    a: arg(0)?,
                    b: arg(1)?,
                });
                return Ok(false);
            }};
        }
        match name {
            // (primcall values #f x): the identity on one value.
            "values" if a.len() == 1 => {
                if a[0] != d {
                    self.emit(I::Mov(d, a[0]));
                }
            }
            // --- raw memory (Guile's low-level object access) ---
            "word-ref/immediate" => {
                let (k, i) = ann()?;
                let op = match (k.as_str(), i) {
                    ("symbol", 2) => O1::SymbolHash,
                    ("bytevector", 1) => O1::BvLength,
                    _ => return Err(format!("word-ref/immediate ({} . {}) unsupported", k, i)),
                };
                self.emit(I::Op1 { op, d, a: arg(0)? });
            }
            // The raw hash `case` dispatch reads (Guile 3.0.10 on).
            "symbol-hash" => self.emit(I::Op1 { op: O1::SymbolHash, d, a: arg(0)? }),
            "pointer-ref/immediate" => {
                let (k, i) = ann()?;
                if (k.as_str(), i) != ("bytevector", 2) {
                    return Err(format!("pointer-ref/immediate ({} . {}) unsupported", k, i));
                }
                self.emit(I::Op1 { op: O1::BvPointer, d, a: arg(0)? });
            }
            // Raw words, as Guile 3.0.10's high-level primcalls.
            "bv-length" => self.emit(I::Op1 { op: O1::BvLength, d, a: arg(0)? }),
            "bv-contents" => self.emit(I::Op1 { op: O1::BvPointer, d, a: arg(0)? }),
            "string-utf8-length" => {
                let id = self.env.prim_index(name).ok_or("string-utf8-length: no primitive")?;
                let f = self.f();
                self.emit(I::Mov(f + 1, arg(0)?));
                self.max_out = self.max_out.max(2);
                self.emit(I::PrimCall { d, id, f, nargs: 1 });
                self.emit(I::Op1 { op: O1::UntagFixnum, d, a: d });
            }
            // (X-ref bv ptr idx): the data pointer is not used, so a
            // moving collector between the two loads cannot break it.
            "u8-ref" | "s8-ref" | "u16-ref" | "s16-ref" | "u32-ref" | "s32-ref" | "u64-ref" | "s64-ref"
            | "f32-ref" | "f64-ref" => {
                let op = match name {
                    "u8-ref" => O2::BvU8Ref,
                    "s8-ref" => O2::BvS8Ref,
                    "u16-ref" => O2::BvU16Ref,
                    "s16-ref" => O2::BvS16Ref,
                    "u32-ref" => O2::BvU32Ref,
                    "s32-ref" => O2::BvS32Ref,
                    "u64-ref" => O2::BvU64Ref,
                    "s64-ref" => O2::BvS64Ref,
                    "f32-ref" => O2::BvF32Ref,
                    _ => O2::BvF64Ref,
                };
                self.emit(I::Op2 { op, d, a: arg(0)?, b: arg(2)? });
            }
            "u8-set!" | "s8-set!" | "u16-set!" | "s16-set!" | "u32-set!" | "s32-set!" | "u64-set!"
            | "s64-set!" | "f32-set!" | "f64-set!" => {
                let op = match name {
                    "u8-set!" => O3Set::BvU8Set,
                    "s8-set!" => O3Set::BvS8Set,
                    "u16-set!" => O3Set::BvU16Set,
                    "s16-set!" => O3Set::BvS16Set,
                    "u32-set!" => O3Set::BvU32Set,
                    "s32-set!" => O3Set::BvS32Set,
                    "u64-set!" => O3Set::BvU64Set,
                    "s64-set!" => O3Set::BvS64Set,
                    "f32-set!" => O3Set::BvF32Set,
                    _ => O3Set::BvF64Set,
                };
                self.emit(I::Set3 { op, a: arg(0)?, b: arg(2)?, c: arg(3)? });
                return Ok(false);
            }
            "push-dynamic-state" => return self.emit_primcall("%push-dynamic-state", param, args, d),
            "pop-dynamic-state" => return self.emit_primcall("%pop-dynamic-state", param, args, d),
            // --- top level ---
            "current-module" => {
                let fl = self.env.the_module();
                self.konst(d, fl);
                self.emit(I::Op1 { op: O1::FluidRef, d, a: d });
            }
            // Per-unit cache cells (passes::toplevel names them).
            "cache-ref" => {
                let key = match param {
                    Sexp::Str(k) => k.to_string(),
                    _ => return Err("cache-ref: unlowered key".into()),
                };
                let cell = self.env.cache_cell(&key);
                self.konst(d, cell);
                self.emit(I::Op1 { op: O1::VarRef, d, a: d });
            }
            "cache-set!" => {
                let key = match param {
                    Sexp::Str(k) => k.to_string(),
                    _ => return Err("cache-set!: unlowered key".into()),
                };
                let cell = self.env.cache_cell(&key);
                let t = self.scratch;
                self.konst(t, cell);
                self.emit(I::Set2 { op: O2Set::CacheSet, a: t, b: arg(0)? });
                return Ok(false);
            }

            // --- closures (Guile 3.0.10's closure conversion) ---
            // Built in the scratch slot: `d` may reuse the code's slot.
            "make-closure" => {
                let t = self.scratch;
                self.emit(I::MakeClosure { d: t, nfree: imm()? as u32 });
                self.emit(I::SetCode { c: t, code: arg(0)? });
                if d != t {
                    self.emit(I::Mov(d, t));
                }
            }
            // Param (index . number of free variables).
            "closure-ref" => {
                let i = param.pair().and_then(|(i, _)| i.int()).ok_or("closure-ref: bad param")?;
                self.emit(I::OpI { op: OI::FreeRef, d, a: arg(0)?, imm: i });
            }
            "closure-set!" => {
                let i = param.pair().and_then(|(i, _)| i.int()).ok_or("closure-set!: bad param")?;
                self.emit(I::SetI { op: OISet::FreeSet, a: arg(0)?, b: arg(1)?, imm: i });
                return Ok(false);
            }
            "allocate-vector/immediate" => {
                let t = self.scratch;
                self.emit(I::Const(t, FALSE));
                self.emit(I::OpI { op: OI::MakeVectorImm, d, a: t, imm: imm()? });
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
                        b,
                        imm: i - 2,
                    }),
                    "pair" => self.emit(I::SetI {
                        op: OISet::PairSet,
                        a: o,
                        b,
                        imm: i,
                    }),
                    "vector" => self.emit(I::SetI {
                        op: OISet::VectorSetImm,
                        a: o,
                        b,
                        imm: i - 1,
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
            "load-u64" | "load-s64" => {
                let w = match param {
                    Sexp::BigInt(t) => t
                        .parse::<u64>()
                        .ok()
                        .or_else(|| t.parse::<i64>().ok().map(|i| i as u64))
                        .ok_or_else(|| format!("{}: bad param {}", name, t))?,
                    _ => imm()? as u64,
                };
                self.emit(I::Raw(d, w));
            }
            "load-f64" => {
                let f = param.as_f64().ok_or("load-f64 param")?;
                self.emit(I::Raw(d, f.to_bits()));
            }
            "load-const/unlikely" => {
                let v = param.to_literal();
                self.konst(d, v)
            }

            // --- pairs, boxes, vectors, strings ---
            "cons" => op2!(Cons),
            "car" => op1!(Car),
            "cdr" => op1!(Cdr),
            "set-car!" => set2!(SetCar),
            "set-cdr!" => set2!(SetCdr),
            "box" => op1!(BoxNew),
            // Guile 3.0.10's high-level box-ref: its converters emit the
            // checks.
            "box-ref" => op1!(VarRef),
            "box-set!" => set2!(VarSet),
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
                    b: arg(1)?,
                    imm: imm()?,
                });
                return Ok(false);
            }
            "make-vector" => op2!(MakeVector),
            "make-vector/immediate" => opi!(MakeVectorImm),
            "allocate-vector" => {
                if let Some(n) = param.int() {
                    let t = self.scratch;
                    self.emit(I::Const(t, FALSE));
                    self.emit(I::OpI {
                        op: OI::MakeVectorImm,
                        d,
                        a: t,
                        imm: n,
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

            // --- structs, fluids ---
            "struct-vtable" => op1!(StructVtable),
            "%class-of" => op1!(ClassOf),
            "struct-ref/immediate" => opi!(StructRefImm),
            "allocate-struct" => opi!(AllocStruct),
            "struct-init!" => {
                self.emit(I::SetI {
                    op: OISet::StructSetImm,
                    a: arg(0)?,
                    b: arg(1)?,
                    imm: imm()?,
                });
                return Ok(false);
            }
            "struct-ref" => op2!(StructRef),
            "struct-set!/immediate" => {
                self.emit(I::SetI {
                    op: OISet::StructSetImm,
                    a: arg(0)?,
                    b: arg(1)?,
                    imm: imm()?,
                });
                // As struct-set! below: the value is the result.
                if d != self.scratch {
                    self.emit(I::Mov(d, arg(1)?));
                    return Ok(true);
                }
                return Ok(false);
            }
            "struct-set!" => {
                self.emit(I::Set3 {
                    op: O3Set::StructSet,
                    a: arg(0)?,
                    b: arg(1)?,
                    c: arg(2)?,
                });
                // Guile's struct-set! (a call to the C primitive) returns
                // the value; r6rs enums rely on it.
                if d != self.scratch {
                    self.emit(I::Mov(d, arg(2)?));
                    return Ok(true);
                }
                return Ok(false);
            }
            "fluid-ref" => op1!(FluidRef),
            "fluid-set!" => set2!(FluidSet),
            "push-fluid" => {
                self.emit(I::PushFluid {
                    a: arg(0)?,
                    b: arg(1)?,
                });
                return Ok(false);
            }
            "pop-fluid" => {
                self.emit(I::PopFluid);
                return Ok(false);
            }
            "wind" => {
                self.emit(I::Wind {
                    a: arg(0)?,
                    b: arg(1)?,
                });
                return Ok(false);
            }
            "unwind" => {
                self.emit(I::Unwind);
                return Ok(false);
            }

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
            // (- 0 x), as Guile's lower-primcalls has it.
            "neg" => {
                let t = self.scratch;
                self.konst(t, crate::object::Value::fix(0));
                self.emit(I::Sub { d, a: t, b: arg(0)? });
            }
            // An immediate beyond the fixnum range (a folded bignum) is an
            // ordinary constant operand.
            "add/immediate" | "sub/immediate" | "mul/immediate"
                if !param.int().is_some_and(crate::object::Value::fits_fix) =>
            {
                let t = self.scratch;
                let v = param.to_literal();
                self.konst(t, v);
                let (a0, b0) = (arg(0)?, t);
                match name {
                    "add/immediate" => self.emit(I::Add { d, a: a0, b: b0 }),
                    "sub/immediate" => self.emit(I::Sub { d, a: a0, b: b0 }),
                    _ => self.emit(I::Op2 {
                        op: O2::Mul,
                        d,
                        a: a0,
                        b: b0,
                    }),
                }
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
            "logand/immediate" => {
                let t = self.scratch;
                let v = param.to_literal();
                self.konst(t, v);
                self.emit(I::Op2 { op: O2::Logand, d, a: arg(0)?, b: t });
            }
            "logior" => op2!(Logior),
            "logxor" => op2!(Logxor),
            "logsub" => op2!(Logsub),
            "lognot" => op1!(Lognot),
            "lsh" => op2!(Lsh),
            "rsh" => op2!(Rsh),
            // A count past an i64 is one the program computes: the general
            // shift answers it.
            "lsh/immediate" | "rsh/immediate" if param.int().is_none() => {
                let t = self.scratch;
                self.konst(t, param.to_literal());
                self.emit(I::Op1 { op: O1::ScmToU64, d: t, a: t });
                let op = if name == "lsh/immediate" { O2::Lsh } else { O2::Rsh };
                self.emit(I::Op2 { op, d, a: arg(0)?, b: t });
            }
            "lsh/immediate" => opi!(LshImm),
            "rsh/immediate" => opi!(RshImm),

            // --- unboxed ---
            "scm->f64" => op1!(ScmToF64),
            "f64->scm" => op1!(F64ToScm),
            "scm->u64" => op1!(ScmToU64),
            "scm->u64/truncate" => op1!(ScmToU64Truncate),
            "scm->s64" => op1!(ScmToS64),
            "u64->scm" | "u64->scm/unlikely" => op1!(U64ToScm),
            "s64->scm" | "s64->scm/unlikely" => op1!(S64ToScm),
            "untag-fixnum" => op1!(UntagFixnum),
            "tag-fixnum" | "tag-fixnum/unlikely" => op1!(TagFixnum),
            "untag-char" => op1!(UntagChar),
            "tag-char" => op1!(TagChar),
            "u64->s64" | "s64->u64" | "assume-u64" | "assume-s64" => op1!(Identity),
            "s64->f64" => op1!(S64ToF64),
            "u64->f64" => op1!(U64ToF64),
            "fadd/immediate" | "fmul/immediate" | "fsub/immediate" => {
                let f = param.as_f64().ok_or_else(|| format!("{}: bad param", name))?;
                let t = self.scratch;
                self.emit(I::Raw(t, f.to_bits()));
                let op = match name {
                    "fadd/immediate" => O2::FAdd,
                    "fsub/immediate" => O2::FSub,
                    _ => O2::FMul,
                };
                self.emit(I::Op2 {
                    op,
                    d,
                    a: arg(0)?,
                    b: t,
                });
            }
            "slsh" => op2!(ULsh),
            "slsh/immediate" => opi!(ULshImm),
            "fadd" => op2!(FAdd),
            "fsub" => op2!(FSub),
            "fmul" => op2!(FMul),
            "fdiv" => op2!(FDiv),
            "fsqrt" => op1!(FSqrt),
            "fabs" => op1!(FAbs),
            "fneg" => op1!(FNeg),
            "ffloor" => op1!(FFloor),
            "fceiling" => op1!(FCeiling),
            "fsin" => op1!(FSin),
            "fcos" => op1!(FCos),
            "ftan" => op1!(FTan),
            "fasin" => op1!(FAsin),
            "facos" => op1!(FAcos),
            "fatan" => op1!(FAtan),
            "fatan2" => op2!(FAtan2),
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
            "ulogand/immediate" => {
                let t = self.scratch;
                // A mask may be up to 2^64 - 1.
                let m = match param {
                    Sexp::BigInt(t) => t.parse::<u64>().ok(),
                    _ => param.int().map(|i| i as u64),
                };
                self.emit(I::Raw(t, m.ok_or("ulogand/immediate: bad param")?));
                self.emit(I::Op2 { op: O2::ULogand, d, a: arg(0)?, b: t });
            }
            "ulogior" => op2!(ULogior),
            "ulogxor" => op2!(ULogxor),
            "ulogsub" => op2!(ULogsub),
            "ursh" => op2!(URsh),
            "ulsh" => op2!(ULsh),
            "srsh" => op2!(SRsh),
            "ursh/immediate" => opi!(URshImm),
            "ulsh/immediate" => opi!(ULshImm),
            "srsh/immediate" => opi!(SRshImm),
            _ => {
                // Any registered primitive can be called by name.
                let id = match self.env.prim_index(name) {
                    Some(id) => id,
                    None => {
                        // Not implemented yet: raise when (if) it runs.
                        if std::env::var("RVM_WARN_UNSUPPORTED").is_ok() {
                            eprintln!("warning: unsupported primcall {}", name);
                        }
                        let id = self
                            .env
                            .prim_index("%unsupported-primcall")
                            .ok_or_else(|| format!("unsupported primcall {}", name))?;
                        let f = self.f();
                        let c = object::literal_string(name);
                        self.konst(f + 1, c);
                        self.max_out = self.max_out.max(2);
                        self.emit(I::PrimCall { d, id, f, nargs: 1 });
                        return Ok(true);
                    }
                };
                let f = self.f();
                let t = self.scratch;
                let _ = t;
                for (i, s) in a.iter().enumerate() {
                    self.emit(I::Mov(f + 1 + i as S, *s));
                }
                self.max_out = self.max_out.max(1 + a.len() as u32);
                self.emit(I::PrimCall {
                    d,
                    id,
                    f,
                    nargs: a.len() as u16,
                });
            }
        }
        Ok(true)
    }

    fn emit_branch(&mut self, op: &str, param: &Sexp, args: &[Var], t: u32, neg: bool) -> R<()> {
        let a = self.ss(args)?;
        let imm = || -> R<i64> {
            param
                .int()
                .ok_or_else(|| format!("{}: expected integer param", op))
        };
        if op == "false?" {
            self.emit(I::BrFalse { neg, a: a[0], t });
            return Ok(());
        }
        let b1 = match op {
            "null?" => Some(B1::Null),
            "pair?" => Some(B1::Pair),
            "nil?" => Some(B1::Nil),
            "heap-object?" => Some(B1::HeapObject),
            "fixnum?" => Some(B1::Fixnum),
            "flonum?" => Some(B1::Flonum),
            "heap-number?" => Some(B1::HeapNumber),
            "number?" | "complex?" => Some(B1::Number),
            "integer?" => Some(B1::Integer),
            "exact-integer?" => Some(B1::ExactInteger),
            "vector?" | "mutable-vector?" => Some(B1::Vector),
            "string?" => Some(B1::String),
            "symbol?" => Some(B1::Symbol),
            "keyword?" => Some(B1::Keyword),
            "char?" => Some(B1::Char),
            "procedure?" | "program?" => Some(B1::Procedure),
            "variable?" => Some(B1::Variable),
            "undefined?" => Some(B1::Undefined),
            "zero?" => Some(B1::Zero),
            "struct?" => Some(B1::Struct),
            "fluid?" => Some(B1::Fluid),
            "bignum?" => Some(B1::Bignum),
            "fracnum?" => Some(B1::Fracnum),
            "compnum?" => Some(B1::Compnum),
            "dynamic-state?" | "frame?"
            | "weak-table?" | "weak-vector?" | "smob?"
            | "stringbuf?" => Some(B1::Never),
            _ => None,
        };
        if let Some(op) = b1 {
            self.emit(I::Br1 { op, neg, a: a[0], t });
            return Ok(());
        }
        let b2 = match op {
            "eq?" => {
                self.emit(I::BrEq {
                    neg,
                    a: a[0],
                    b: a[1],
                    t,
                });
                return Ok(());
            }
            "eqv?" | "heap-numbers-equal?" => Some(B2::Eqv),
            "<" | "=" if self.fix_const(args[1]).is_some() || self.fix_const(args[0]).is_some() => {
                let (x, imm, op) = match (self.fix_const(args[0]), self.fix_const(args[1])) {
                    (_, Some(i)) => (a[0], i, if op == "<" { CmpI::Lt } else { CmpI::Eq }),
                    (Some(i), None) => (a[1], i, if op == "<" { CmpI::Gt } else { CmpI::Eq }),
                    _ => unreachable!(),
                };
                self.emit(I::BrCmpI { op, neg, a: x, t, imm });
                return Ok(());
            }
            "<=" if self.fix_const(args[1]).is_some() || self.fix_const(args[0]).is_some() => {
                let (x, imm, op) = match (self.fix_const(args[0]), self.fix_const(args[1])) {
                    (_, Some(i)) => (a[0], i, CmpI::Le),
                    (Some(i), None) => (a[1], i, CmpI::Ge),
                    _ => unreachable!(),
                };
                self.emit(I::BrCmpI { op, neg, a: x, t, imm });
                return Ok(());
            }
            "<" => {
                self.emit(I::BrLt {
                    neg,
                    a: a[0],
                    b: a[1],
                    t,
                });
                return Ok(());
            }
            "=" => {
                self.emit(I::BrNumEq {
                    neg,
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
                neg,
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
            let wide = imm()?;
            let Ok(imm) = i32::try_from(wide) else {
                // Too wide for the instruction: compare against a register.
                let r = self.scratch;
                self.emit(I::Raw(r, wide as u64));
                let (op, x, y) = match op {
                    BImm::U64Lt => (B2::U64Lt, a[0], r),
                    BImm::ImmU64Lt => (B2::U64Lt, r, a[0]),
                    BImm::U64Eq => (B2::U64Eq, a[0], r),
                    BImm::S64Lt => (B2::S64Lt, a[0], r),
                    BImm::ImmS64Lt => (B2::S64Lt, r, a[0]),
                    BImm::S64Eq => (B2::S64Eq, a[0], r),
                };
                self.emit(I::Br2 { op, neg, a: x, b: y, t });
                return Ok(());
            };
            self.emit(I::BrImm {
                op,
                neg,
                a: a[0],
                t,
                imm,
            });
            return Ok(());
        }
        if op == "eq-constant?" {
            let c = param.to_literal();
            if c.is_heap() {
                self.consts.push(c);
            }
            self.emit(I::BrConst { neg, a: a[0], t, c });
            return Ok(());
        }
        // A predicate a plugin implements (hash-table?, syntax?, port?):
        // call it, then branch on the result.
        if let Some(id) = self.env.prim_index(op) {
            let f = self.f();
            let r = self.scratch;
            for (i, s) in a.iter().enumerate() {
                self.emit(I::Mov(f + 1 + i as S, *s));
            }
            self.max_out = self.max_out.max(1 + a.len() as u32);
            self.emit(I::PrimCall {
                d: r,
                id,
                f,
                nargs: a.len() as u16,
            });
            self.emit(I::BrFalse { neg: !neg, a: r, t });
            return Ok(());
        }
        Err(format!("unsupported branch op {}", op))
    }
}
