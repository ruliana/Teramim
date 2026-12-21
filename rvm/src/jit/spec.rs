//! Speculative tier (tier 2): calls whose callee the running program
//! shows are inlined, bytecode to bytecode, behind guards.
//!
//! A function is found hot at a safepoint poll of a live frame
//! (`jit::tier_up`). A call whose callee comes from a slot written at
//! most once (an argument, a free variable of a closure, a constant, a
//! top-level box) takes the procedure there now as its prediction. The
//! call becomes:
//!
//! ```text
//!         guard: the callee is that closure's code (or that primitive)
//!                else to bail
//!         copy the procedure and arguments above the frame
//!         the callee's clause for this argument count, its slots moved
//!         up; a return is a move to the call's result slot and a jump
//!         on; the calls in it are inlined the same way
//!   bail: the original call
//! ```
//!
//! Inlined code is pure: no stores to objects it did not allocate, no
//! calls it could not inline (a tail call excepted, below), no
//! safepoint polls. So it may stop at any point and the original call
//! run instead: a failed guard jumps to the bail block, and an error
//! (its pc carries BAIL) makes the interpreter go on in the frame at the
//! call (`bail`), which then raises the error, or calls a GOOPS method,
//! as the plain code does. A tail call the inliner cannot inline is made
//! for real from the call site, with the frame as the original call
//! would leave it (the caller's tail call drops its frame from
//! backtraces anyway).
//!
//! Outside inlined code the frame is the function's own, slot for slot,
//! and tier 2 is compiled under the function's id with each instruction
//! naming the function's pc it stands for (`Src::origin`), so return
//! addresses, stack maps, debug tables and the interpreter all see the
//! function's own code. Inlined code uses slots above `frame_len`, at
//! most MAX_EXTENT more: the caller's stack check covers `frame_len`,
//! and the margin above the stack limit (`thread::STACK_MARGIN`; overflow
//! handlers leave at least 2048 words of it) the rest. No collection can
//! see those slots: there are no polls, and allocation never collects.

use super::stencil::Src;
use crate::code::{self, Func, bytecode::*};
use crate::object::{self as o, Value};
use crate::runtime::{self, BLOCKS, CONTROL, GENERIC, PURE};
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::Mutex;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering::{Relaxed, Release};

/// Origin flag: inlined code. An error there bails (`bail`).
pub const BAIL: u32 = 1 << 31;
/// Origin flag: a call made from inlined code (the function's call
/// hints do not apply).
pub const INLINED: u32 = 1 << 30;
pub const FLAGS: u32 = BAIL | INLINED;

/// Slots inlined code may use above the frame.
const MAX_EXTENT: usize = 1024;
/// Nesting of inlined calls.
const MAX_DEPTH: usize = 6;
/// Instructions of one inlined call site, and of one callee clause.
const MAX_SITE: usize = 400;
/// Instructions tier 2 may add to a function.
const MAX_GROWTH: usize = 4000;
/// Functions larger than this stay as they are.
const MAX_BASE: usize = 20_000;

/// Tier-2 code for `f`, found hot at the poll at `poll` of a frame whose
/// slots `frame` reads; None when no call can be inlined.
pub fn build(f: &'static Func, poll: u32, frame: &dyn Fn(S) -> Value) -> Option<Src> {
    if f.code.len() > MAX_BASE || f.code.first().is_some_and(|i| matches!(i, I::Decode)) || rounds().get(&f.id).is_some_and(|e| e.0 >= ROUNDS) {
        return None;
    }
    let live: FxHashSet<S> = match f.maps.at_poll(poll) {
        Some(m) => code::StackMaps::slots(m).map(|s| s as S).collect(),
        None => FxHashSet::default(),
    };
    let base = Body::own(f, &|s| live.contains(&s).then(|| frame(s)));
    let mut out = Out {
        code: Vec::with_capacity(f.code.len() + 64),
        origin: Vec::with_capacity(f.code.len() + 64),
        own: Vec::with_capacity(f.code.len() + 64),
        site: 0,
        bail_at: 0,
        recv: None,
        bails: Vec::new(),
        stack: vec![f.id],
        limit: f.frame_len as usize + MAX_EXTENT,
    };
    let n = f.code.len();
    let mut at = vec![0u32; n];
    let mut sites = 0;
    let mut pc = 0;
    while pc < n {
        at[pc] = out.code.len() as u32;
        if out.code.len() < n + MAX_GROWTH
            && let Some((next, start, recv_at)) = out.site(&base, pc, &at)
        {
            for q in start + 1..=pc {
                at[q] = at[start];
            }
            if let Some(r) = recv_at {
                at[pc + 1] = r as u32;
            }
            sites += 1;
            pc = next;
            continue;
        }
        out.push(f.code[pc], pc as u32, true);
        pc += 1;
    }
    if sites == 0 {
        return None;
    }
    for (i, ins) in out.code.iter_mut().enumerate() {
        if out.own[i]
            && let Some(t) = target_mut(ins)
        {
            *t = at[*t as usize];
        }
    }
    if std::env::var_os("RVM_JIT_DEBUG").is_some() {
        eprintln!("spec: {} (#{}): {} calls inlined, {} -> {} instructions", crate::printer::to_string(f.name, false), f.id, sites, n, out.code.len());
        if std::env::var("RVM_JIT_DEBUG").as_deref() == Ok("2") {
            for (i, ins) in out.code.iter().enumerate() {
                let g = out.origin[i];
                eprintln!("  {:4} {:5}{} {:?}", i, g & !FLAGS, if g & BAIL != 0 { "*" } else if g & INLINED != 0 { "+" } else { " " }, ins);
            }
        }
    }
    // The miss counter lives as long as the code (a word per compile,
    // at most ROUNDS + 1 compiles per function).
    let misses: &'static AtomicU32 = Box::leak(Box::new(AtomicU32::new(0)));
    rounds().entry(f.id).or_default().1 = misses as *const _ as usize;
    Some(Src { code: Box::leak(out.code.into_boxed_slice()), origin: out.origin.into(), at: at.into(), misses })
}

/// Bail out of inlined code that raised: the frame goes on at the call
/// whose inlined code it was, `pc` with the BAIL flag; returns that pc.
/// Guard misses (`I::BailCount`) after which a function is compiled
/// again, from the frame that is live then.
pub const MISSES: u32 = 512;
/// Times a function is compiled again; then it keeps its own code.
const ROUNDS: u8 = 3;

/// Per function: times compiled again, and the miss counter of its
/// current tier-2 code (0: none).
fn rounds() -> std::sync::MutexGuard<'static, FxHashMap<u32, (u8, usize)>> {
    static R: std::sync::OnceLock<Mutex<FxHashMap<u32, (u8, usize)>>> = std::sync::OnceLock::new();
    R.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// The tier-2 code of function `id` whose miss counter is `misses` has
/// missed MISSES times: drop it, so that the function runs interpreted,
/// counts up again and is compiled from the frame that is live then
/// (code already running finishes as it is; machine code is never freed).
/// The guards were right once and are wrong now: the program changed
/// phase (another closure flows to the call).
pub extern "C" fn respec(id: u32, misses: u64) {
    let mut r = rounds();
    let Some(e) = r.get_mut(&id) else { return };
    if e.1 != misses as usize {
        return;
    }
    e.1 = 0;
    e.0 += 1;
    let f = code::full(id);
    f.native.store(std::ptr::null_mut(), Release);
    f.native_body.store(std::ptr::null_mut(), Release);
    f.counter.store(0, Relaxed);
}

pub fn bail_pc(pc: u64) -> Option<usize> {
    (pc & BAIL as u64 != 0).then_some((pc & RA_PC_MASK) as usize)
}

/// What a call calls.
#[derive(Clone, Copy)]
enum Target {
    /// A closure of this code (slot 0 predicted to be it).
    Closure(&'static Func, Value),
    /// A known function (`CallK`).
    Known(&'static Func),
    /// A primitive object.
    Prim(u16, Value),
}

/// Where the value of inlined code goes.
#[derive(Clone, Copy)]
enum Exit {
    /// To slot `d` (None: dropped), then on. `call`: the slot of the
    /// original call, from where a tail call can be made for real.
    Val { d: Option<S>, call: Option<S> },
    /// The frame returns it (the original call was a tail call).
    Ret,
}

/// One function's code as the inliner reads it.
struct Body {
    f: &'static Func,
    /// Predicted values of slots written at most once.
    known: FxHashMap<S, Value>,
    /// Writes per body slot (saturating at 2); slots from `nslots` on are
    /// call frames (many writes).
    writes: Vec<u8>,
    /// Pcs a branch goes to.
    targets: FxHashSet<usize>,
}

impl Body {
    /// The function itself: `frame` gives the live slots' values.
    fn own(f: &'static Func, frame: &dyn Fn(S) -> Option<Value>) -> Body {
        let mut b = Body { f, known: FxHashMap::default(), writes: vec![0; f.nslots as usize], targets: FxHashSet::default() };
        let pcs: Vec<usize> = (0..f.code.len()).collect();
        b.scan(&pcs);
        b.propagate(&pcs);
        for s in 0..f.nslots as S {
            if !b.many(s)
                && let Some(v) = frame(s)
            {
                b.known.insert(s, v);
            }
        }
        b
    }

    /// A callee clause (its pcs `pcs`), slot 0 and arguments predicted.
    fn callee(f: &'static Func, pcs: &[usize], slot0: Option<Value>, args: &[Option<Value>]) -> Body {
        let mut b = Body { f, known: FxHashMap::default(), writes: vec![0; f.nslots as usize], targets: FxHashSet::default() };
        for (i, v) in std::iter::once(slot0).chain(args.iter().copied()).enumerate() {
            if let Some(w) = b.writes.get_mut(i) {
                *w = 1;
            }
            if let Some(v) = v {
                b.known.insert(i as S, v);
            }
        }
        b.scan(pcs);
        b.propagate(pcs);
        b
    }

    fn scan(&mut self, pcs: &[usize]) {
        for &pc in pcs {
            let ins = &self.f.code[pc];
            writes(ins, self.f, &mut |s| {
                if let Some(w) = self.writes.get_mut(s as usize) {
                    *w = (*w + 1).min(2);
                }
            });
            if let Some(t) = target(ins) {
                self.targets.insert(t);
            }
            if let I::Switch { table, .. } = *ins {
                self.targets.extend(self.f.tables[table as usize].iter().map(|&t| t as usize));
            }
        }
    }

    /// Values of slots written once, from the instruction writing them.
    fn propagate(&mut self, pcs: &[usize]) {
        for &pc in pcs {
            let ins = &self.f.code[pc];
            let mut d = None;
            writes(ins, self.f, &mut |s| d = Some(s));
            if let Some(d) = d
                && self.writes.get(d as usize) == Some(&1)
                && let Some(v) = self.eval(ins, pc, 0)
            {
                self.known.insert(d, v);
            }
        }
    }

    fn many(&self, s: S) -> bool {
        self.writes.get(s as usize).is_none_or(|&w| w > 1)
    }

    /// What slot `s` holds at `pc`, if the code shows it.
    fn predict(&self, s: S, pc: usize, depth: u32) -> Option<Value> {
        if depth > 8 {
            return None;
        }
        if !self.many(s)
            && let Some(&v) = self.known.get(&s)
        {
            return Some(v);
        }
        // The instruction that last wrote `s` in the straight-line code
        // before `pc`.
        let mut q = pc;
        while q > 0 && !self.targets.contains(&q) {
            q -= 1;
            let ins = &self.f.code[q];
            if !plain(ins) {
                break;
            }
            let mut hit = false;
            writes(ins, self.f, &mut |d| hit |= d == s);
            if hit {
                return self.eval(ins, q, depth + 1);
            }
        }
        None
    }

    /// The value instruction `ins` at `pc` writes, if the code shows it.
    fn eval(&self, ins: &I, pc: usize, depth: u32) -> Option<Value> {
        match *ins {
            I::Mov(_, a) => self.predict(a, pc, depth),
            I::Const(_, v) => Some(v),
            I::OpI { op: OI::FreeRef, a, imm, .. } => {
                let c = self.predict(a, pc, depth)?;
                let i = 1 + imm as usize;
                (o::is_closure(c) && i < o::len_of(c)).then(|| o::get(c, i))
            }
            I::Op1 { op: O1::VarRef | O1::VarRefChecked, a, .. } => {
                let b = self.predict(a, pc, depth)?;
                o::is_variable(b).then(|| o::get(b, 0)).filter(|&v| v != o::UNDEFINED)
            }
            _ => None,
        }
    }

    /// What the call `ins` at `pc` calls, if the code shows it and it can
    /// be inlined.
    fn callee_of(&self, ins: &I, pc: usize) -> Option<Target> {
        let (fs, nargs) = match *ins {
            I::CallK { func, .. } | I::TailCallK { func, .. } => {
                code::try_get(func)?;
                return Some(Target::Known(code::full(func)));
            }
            I::Call { f, nargs } | I::TailCall { f, nargs } => (f, nargs as usize),
            _ => return None,
        };
        let p = self.predict(fs, pc, 0).or_else(|| hinted(self.f, pc))?;
        if o::is_closure(p) {
            let id = o::closure_code(p);
            code::try_get(id)?;
            return Some(Target::Closure(code::full(id), p));
        }
        if o::is(p, o::T_PRIM) && o::header(p) & o::F_RO != 0 {
            let id = o::prim_id(p);
            let pd = &runtime::registry().prims[id as usize];
            if pd.flags & PURE != 0 && pd.flags & CONTROL == 0 && nargs >= pd.min && nargs <= pd.max {
                return Some(Target::Prim(id, p));
            }
        }
        None
    }
}

/// The procedure a hinted call (a top-level binding) calls now.
fn hinted(f: &Func, pc: usize) -> Option<Value> {
    let hs = &f.call_hints;
    let hint = hs[hs.binary_search_by_key(&(pc as u32), |&(p, _)| p).ok()?].1;
    if o::is(hint, o::T_PRIM) {
        return Some(hint);
    }
    let var = o::get(hint, 0);
    o::is_variable(var).then(|| o::get(var, 0))
}

/// Tier-2 code being built.
struct Out {
    code: Vec<I>,
    origin: Vec<u32>,
    /// The instruction is the function's own (its targets are own pcs).
    own: Vec<bool>,
    /// The call being inlined, where its frame setup starts (the pc an
    /// error in its inlined code bails to), and the instruction after it
    /// that takes its value.
    site: u32,
    bail_at: u32,
    recv: Option<I>,
    /// Jumps to the site's bail block.
    bails: Vec<usize>,
    /// Functions being inlined (no recursion).
    stack: Vec<u32>,
    /// Slots inlined code may use.
    limit: usize,
}

struct Mark {
    len: usize,
    bails: usize,
    stack: usize,
}

/// A call's frame setup right before it: the slots its procedure and
/// arguments come from.
struct Setup {
    /// First pc of the setup (the call's pc when there is none).
    start: usize,
    /// Per frame slot 0..=nargs: where the value is (in the caller's
    /// numbering), and the pc of the `Mov` that put it in the frame when
    /// it was moved from there.
    src: Vec<(S, Option<usize>)>,
}

impl Out {
    fn push(&mut self, ins: I, origin: u32, own: bool) -> usize {
        self.code.push(ins);
        self.origin.push(origin);
        self.own.push(own);
        self.code.len() - 1
    }
    fn region(&mut self, ins: I) -> usize {
        self.push(ins, self.bail_at | BAIL, false)
    }
    fn to_bail(&mut self, ins: I) {
        let j = self.region(ins);
        self.bails.push(j);
    }
    fn mark(&self) -> Mark {
        Mark { len: self.code.len(), bails: self.bails.len(), stack: self.stack.len() }
    }
    fn reset(&mut self, m: Mark) {
        self.code.truncate(m.len);
        self.origin.truncate(m.len);
        self.own.truncate(m.len);
        self.bails.truncate(m.bails);
        self.stack.truncate(m.stack);
    }
    fn patch(&mut self, jumps: &[usize], to: usize) {
        for &j in jumps {
            *target_mut(&mut self.code[j]).unwrap() = to as u32;
        }
    }

    /// Inline the call at `pc` of the function, whose own code from
    /// `at[q]` on was emitted for each earlier pc q: (pc after it, first
    /// pc of the site, where its value-taking instruction went).
    fn site(&mut self, base: &Body, pc: usize, at: &[u32]) -> Option<(usize, usize, Option<usize>)> {
        let f = base.f;
        let ins = f.code[pc];
        let (fs, n, tail) = match ins {
            I::Call { f, nargs } => (f, nargs, false),
            I::TailCall { f, nargs } => (f, nargs, true),
            _ => return None,
        };
        let (recv, d) = if tail {
            (None, None)
        } else {
            let r = *f.code.get(pc + 1)?;
            (Some(r), value_slot(f, &r, fs)?)
        };
        let target = base.callee_of(&ins, pc)?;
        let setup = setup(base, pc, &|s| s);
        // The setup becomes part of the site: take back its own code.
        let pm = setup.start;
        let begin = at[pm] as usize;
        let taken: Vec<(I, u32, bool)> = (begin..self.code.len()).map(|j| (self.code[j], self.origin[j], self.own[j])).collect();
        self.code.truncate(begin);
        self.origin.truncate(begin);
        self.own.truncate(begin);
        let m = self.mark();
        self.site = pc as u32;
        self.bail_at = pm as u32;
        self.recv = recv;
        self.bails.clear();
        let exit = if tail { Exit::Ret } else { Exit::Val { d, call: Some(fs) } };
        let conts = (|| -> Option<Vec<usize>> {
            // The setup, but the moves the callee reads through.
            let skip: Vec<usize> = setup.src.iter().filter_map(|s| s.1).collect();
            for q in pm..pc {
                if !skip.contains(&q) {
                    self.region(f.code[q]);
                }
            }
            let src: Vec<S> = setup.src.iter().map(|s| s.0).collect();
            match target {
                Target::Closure(g, p) => {
                    self.to_bail(I::BrCode { neg: true, a: src[0], t: 0, code: o::closure_code(p) });
                    let args: Vec<Option<Value>> = (1..=n).map(|i| base.predict(fs + i, pc, 0)).collect();
                    // Above the frame: the frame being set up stays for
                    // the bail block.
                    self.inline(g, Some(p), f.frame_len as usize, &src, &args, exit)
                }
                Target::Prim(id, p) => {
                    self.to_bail(I::BrConst { neg: true, a: src[0], t: 0, c: p });
                    self.prim(id, &src, fs, exit)
                }
                Target::Known(_) => None,
            }
        })();
        let ok = conts.is_some() && self.code.len() - m.len <= MAX_SITE;
        if !ok {
            self.reset(m);
            for (i, g, o) in taken {
                self.push(i, g, o);
            }
            return None;
        }
        let conts = conts.unwrap();
        let bail = self.code.len();
        self.push(I::BailCount, pm as u32, true);
        for q in pm..pc {
            self.push(f.code[q], q as u32, true);
        }
        self.push(ins, pc as u32, true);
        let bails = std::mem::take(&mut self.bails);
        self.patch(&bails, bail);
        let recv_at = recv.map(|r| self.push(r, pc as u32 + 1, true));
        let cont = self.code.len();
        self.patch(&conts, cont);
        Some((pc + if tail { 1 } else { 2 }, pm, recv_at))
    }

    /// A call of primitive `id` (already guarded) with the arguments at
    /// `frame[1..]`: its value to `exit` (`scratch`: a free slot).
    fn prim(&mut self, id: u16, frame: &[S], scratch: S, exit: Exit) -> Option<Vec<usize>> {
        let pd = &runtime::registry().prims[id as usize];
        let n = (frame.len() - 1) as u16;
        let d = match exit {
            Exit::Val { d: Some(d), .. } => d,
            _ => scratch,
        };
        if super::has_fast(id, n) {
            self.to_bail(I::PrimFast { d, id, a: frame[1], b: frame[n as usize], two: n == 2, t: 0 });
        } else if pd.flags & (GENERIC | BLOCKS) == 0 && frame.iter().enumerate().all(|(i, &s)| i == 0 || s == frame[1] + i as S - 1) {
            let f = if n == 0 { scratch } else { frame[1] - 1 };
            self.region(I::PrimCall { d, id, f, nargs: n });
        } else {
            return None;
        }
        Some(match exit {
            Exit::Val { .. } => vec![self.region(I::Jmp(0))],
            Exit::Ret => {
                self.region(I::Ret1(d));
                Vec::new()
            }
        })
    }

    /// Inline the clause of `g` for `src.len() - 1` arguments: its slot
    /// `j` is tier-2 slot `k + j`, but a procedure or argument slot it
    /// never writes reads `src[j]`, where the value is. Returns the jumps
    /// to the code after it. Leaves nothing behind when it fails.
    fn inline(&mut self, g: &'static Func, slot0: Option<Value>, k: usize, src: &[S], args: &[Option<Value>], exit: Exit) -> Option<Vec<usize>> {
        let m = self.mark();
        let r = self.inline_clause(g, slot0, k, src, args, exit);
        if r.is_none() {
            self.reset(m);
        }
        r
    }

    fn inline_clause(&mut self, g: &'static Func, slot0: Option<Value>, k: usize, src: &[S], args: &[Option<Value>], exit: Exit) -> Option<Vec<usize>> {
        let nargs = (src.len() - 1) as u16;
        if self.stack.len() > MAX_DEPTH || self.stack.contains(&g.id) || k + g.frame_len as usize > self.limit {
            return None;
        }
        let pcs = reachable(g, clause(g, nargs)?)?;
        let body = Body::callee(g, &pcs, slot0, args);
        let mut ren: Vec<S> = (0..g.frame_len as usize).map(|j| (k + j) as S).collect();
        for (j, &s) in src.iter().enumerate() {
            if body.many(j as S) {
                // Written: its own slot, from where the value is.
                if s != ren[j] {
                    self.region(I::Mov(ren[j], s));
                }
            } else {
                ren[j] = s;
            }
        }
        // Slots that only ever hold objects this code allocates: stores
        // into them are not visible outside.
        let mut fresh = vec![0u8; g.frame_len as usize];
        for &pc in &pcs {
            let ins = &g.code[pc];
            let a = allocates(ins);
            writes(ins, g, &mut |s| {
                if let Some(x) = fresh.get_mut(s as usize) {
                    *x |= if a { 1 } else { 2 };
                }
            });
        }
        let is_fresh = |s: S| fresh.get(s as usize) == Some(&1);
        self.stack.push(g.id);
        let mut map: FxHashMap<usize, usize> = FxHashMap::default();
        // (tier-2 jump, pc of g it goes to)
        let mut fix: Vec<(usize, usize)> = Vec::new();
        let mut conts: Vec<usize> = Vec::new();
        let mut taken: Option<usize> = None;
        let r = |s: S| ren[s as usize];
        for &pc in &pcs {
            map.insert(pc, self.code.len());
            if taken == Some(pc) {
                // The value-taking instruction of an inlined call.
                continue;
            }
            let ins = g.code[pc];
            match ins {
                I::Enter => {}
                I::Ret1(s) => match exit {
                    Exit::Val { d, .. } => {
                        if let Some(d) = d.filter(|&d| d != r(s)) {
                            self.region(I::Mov(d, r(s)));
                        }
                        conts.push(self.region(I::Jmp(0)));
                    }
                    Exit::Ret => {
                        self.region(I::Ret1(r(s)));
                    }
                },
                I::Call { f: fs, .. } | I::CallK { f: fs, .. } => {
                    let d = value_slot(g, g.code.get(pc + 1)?, fs)?.map(r);
                    taken = Some(pc + 1);
                    let c = self.call(&body, pc, k, &ren, &map, Exit::Val { d, call: None })?;
                    let here = self.code.len();
                    self.patch(&c, here);
                }
                I::TailCall { f: fs, nargs: n } | I::TailCallK { f: fs, nargs: n, .. } => match self.call(&body, pc, k, &ren, &map, exit) {
                    Some(c) => conts.extend(c),
                    None => {
                        let frame: Vec<S> = (0..=n).map(|i| r(fs + i)).collect();
                        self.commit(ins, &frame, k + g.frame_len as usize, exit, &mut conts)?;
                    }
                },
                // Error paths and multiple values: the original call
                // does them.
                I::Throw { .. } | I::Unreachable | I::Ret { .. } => self.to_bail(I::Jmp(0)),
                I::Switch { a, table } => {
                    let tab = &g.tables[table as usize];
                    for (i, &t) in tab.iter().enumerate() {
                        let j = if i + 1 < tab.len() {
                            self.region(I::BrImm { op: BImm::U64Eq, neg: false, a: r(a), t: 0, imm: i as i32 })
                        } else {
                            self.region(I::Jmp(0))
                        };
                        fix.push((j, t as usize));
                    }
                }
                I::Set2 { a, .. } | I::Set3 { a, .. } | I::SetI { a, .. } | I::SetCode { c: a, .. } => {
                    if !is_fresh(a) {
                        return None;
                    }
                    self.region(rename(ins, &ren)?);
                }
                I::PrimCall { id, .. } => {
                    let fl = runtime::registry().prims[id as usize].flags;
                    if fl & PURE == 0 || fl & (BLOCKS | CONTROL) != 0 {
                        return None;
                    }
                    self.region(rename(ins, &ren)?);
                }
                I::Mov(..)
                | I::Const(..)
                | I::Raw(..)
                | I::Code(..)
                | I::Jmp(_)
                | I::Br1 { .. }
                | I::BrFalse { .. }
                | I::Br2 { .. }
                | I::BrEq { .. }
                | I::BrLt { .. }
                | I::BrNumEq { .. }
                | I::BrConst { .. }
                | I::BrCode { .. }
                | I::BrImm { .. }
                | I::BrCmpI { .. }
                | I::Add { .. }
                | I::Sub { .. }
                | I::AddImm { .. }
                | I::SubImm { .. }
                | I::Op1 { .. }
                | I::Op2 { .. }
                | I::OpI { .. }
                | I::MakeClosure { .. }
                | I::MakePairEnv { .. }
                | I::PrimFast { .. } => {
                    let j = self.region(rename(ins, &ren)?);
                    if let Some(t) = target(&ins) {
                        fix.push((j, t));
                    }
                }
                I::Loop(_)
                | I::Decode
                | I::Arity { .. }
                | I::ArityKw { .. }
                | I::Recv1 { .. }
                | I::Recv { .. }
                | I::Prompt { .. }
                | I::Unwind
                | I::Wind { .. }
                | I::PushFluid { .. }
                | I::PopFluid
                | I::BailCount => return None,
            }
        }
        for (j, t) in fix {
            *target_mut(&mut self.code[j]).unwrap() = *map.get(&t)? as u32;
        }
        self.stack.pop();
        Some(conts)
    }

    /// Inline the call at `pc` of `body`, whose slot `j` is at `ren[j]`
    /// and whose frame starts at `k` (`map`: where its pcs went so far):
    /// guard, then the callee, in the callee's own frame. The moves that
    /// set up the callee's frame and that it reads through become no-ops.
    fn call(&mut self, body: &Body, pc: usize, k: usize, ren: &[S], map: &FxHashMap<usize, usize>, exit: Exit) -> Option<Vec<usize>> {
        let ins = body.f.code[pc];
        let (cs, n) = match ins {
            I::Call { f, nargs } | I::CallK { f, nargs, .. } | I::TailCall { f, nargs } | I::TailCallK { f, nargs, .. } => (f, nargs),
            _ => return None,
        };
        let fs = (k + cs as usize) as S;
        let target = body.callee_of(&ins, pc)?;
        let args: Vec<Option<Value>> = (1..=n).map(|i| body.predict(cs + i, pc, 0)).collect();
        let m = self.mark();
        let st = setup(body, pc, &|s| ren[s as usize]);
        let src: Vec<S> = st.src.iter().map(|s| s.0).collect();
        let r = (|| match target {
            Target::Closure(g, p) => {
                self.to_bail(I::BrCode { neg: true, a: src[0], t: 0, code: o::closure_code(p) });
                self.inline(g, Some(p), fs as usize, &src, &args, exit)
            }
            Target::Known(g) => self.inline(g, None, fs as usize, &src, &args, exit),
            Target::Prim(id, p) => {
                self.to_bail(I::BrConst { neg: true, a: src[0], t: 0, c: p });
                self.prim(id, &src, fs, exit)
            }
        })();
        match r {
            None => self.reset(m),
            Some(_) => {
                for q in st.src.iter().filter_map(|s| s.1) {
                    let j = map[&q];
                    self.code[j] = I::Jmp(j as u32 + 1);
                }
            }
        }
        r
    }

    /// A tail call from inlined code that stays a call (its procedure and
    /// arguments at `frame`; free slots from `top`): made from the
    /// original call's slot, or as the frame's own tail call; from
    /// inside an inlined non-tail call, the original call runs instead.
    fn commit(&mut self, ins: I, frame: &[S], top: usize, exit: Exit, conts: &mut Vec<usize>) -> Option<()> {
        let origin = self.site | INLINED;
        let n = (frame.len() - 1) as u16;
        match exit {
            Exit::Val { call: Some(cf), .. } => {
                // The original call's frame is free: nothing reads it
                // after this.
                self.moves(cf, frame, top)?;
                let call = match ins {
                    I::TailCallK { func, .. } => I::CallK { f: cf, nargs: n, func },
                    _ => I::Call { f: cf, nargs: n },
                };
                self.push(call, origin, false);
                let r = self.recv.expect("a non-tail site has its value-taking instruction");
                self.push(r, (self.site + 1) | INLINED, false);
                conts.push(self.region(I::Jmp(0)));
            }
            Exit::Val { call: None, .. } => self.to_bail(I::Jmp(0)),
            Exit::Ret => {
                let fs = if frame.iter().enumerate().all(|(i, &s)| s == frame[0] + i as S) {
                    frame[0]
                } else {
                    if top + frame.len() > self.limit {
                        return None;
                    }
                    self.moves(top as S, frame, top + frame.len())?;
                    top as S
                };
                let tc = match ins {
                    I::TailCallK { func, .. } => I::TailCallK { f: fs, nargs: n, func },
                    _ => I::TailCall { f: fs, nargs: n },
                };
                self.push(tc, origin, false);
            }
        }
        Some(())
    }

    /// Move the values at `frame` to `to..`, through free slots from
    /// `top` where they overlap.
    fn moves(&mut self, to: S, frame: &[S], top: usize) -> Option<()> {
        if (to as usize..to as usize + frame.len()).any(|d| frame.contains(&(d as S)) && frame[d - to as usize] != d as S) {
            if top + frame.len() > self.limit {
                return None;
            }
            for (i, &s) in frame.iter().enumerate() {
                self.region(I::Mov((top + i) as S, s));
            }
            for i in 0..frame.len() {
                self.region(I::Mov(to + i as S, (top + i) as S));
            }
        } else {
            for (i, &s) in frame.iter().enumerate() {
                if s != to + i as S {
                    self.region(I::Mov(to + i as S, s));
                }
            }
        }
        Some(())
    }
}

/// The frame setup of the call at `pc` of `body` (`ren`: tier-2 slot of
/// each of its slots): the instructions right before it that only write
/// the call's frame, and for each frame slot, where its value comes from.
fn setup(body: &Body, pc: usize, ren: &dyn Fn(S) -> S) -> Setup {
    let f = body.f;
    let (cs, n) = match f.code[pc] {
        I::Call { f, nargs } | I::CallK { f, nargs, .. } | I::TailCall { f, nargs } | I::TailCallK { f, nargs, .. } => (f, nargs),
        _ => unreachable!(),
    };
    let in_frame = |s: S| s >= cs && s <= cs + n;
    let mut start = pc;
    while start > 0 && !body.targets.contains(&start) {
        let ins = &f.code[start - 1];
        let mut ok = matches!(
            ins,
            I::Mov(..) | I::Const(..) | I::Raw(..) | I::Code(..) | I::Op1 { .. } | I::Op2 { .. } | I::OpI { .. } | I::Add { .. } | I::Sub { .. } | I::AddImm { .. } | I::SubImm { .. }
        );
        writes(ins, f, &mut |d| ok &= in_frame(d));
        if !ok {
            break;
        }
        start -= 1;
    }
    let mut src: Vec<(S, Option<usize>)> = (0..=n).map(|i| (ren(cs + i), None)).collect();
    for q in start..pc {
        match f.code[q] {
            I::Mov(d, x) if in_frame(d) && !in_frame(x) => src[(d - cs) as usize] = (ren(x), Some(q)),
            ins => writes(&ins, f, &mut |d| src[(d - cs) as usize] = (ren(d), None)),
        }
    }
    Setup { start, src }
}

/// Where `r`, after a call at slot `fs`, puts the one value it takes
/// (Some(None): it drops it); None if it takes other than one value.
fn value_slot(f: &Func, r: &I, fs: S) -> Option<Option<S>> {
    match *r {
        I::Recv1 { f: rf, d } if rf == fs => Some(Some(d)),
        I::Recv { f: rf, rest: DROP_REST, list } if rf == fs => match *f.lists[list as usize] {
            [] => Some(None),
            [d] => Some(Some(d)),
            _ => None,
        },
        _ => None,
    }
}

/// The first pc of the clause of `g` that takes `nargs` arguments with
/// no optional or rest parameters to fill.
fn clause(g: &Func, nargs: u16) -> Option<usize> {
    let mut pc = 0;
    loop {
        match *g.code.get(pc)? {
            I::Arity { req, opt, rest, alt } => {
                if req == nargs && opt == 0 && !rest {
                    return Some(pc + 1);
                }
                let fits = nargs >= req && (rest || nargs <= req + opt);
                if fits || alt == NO_ALT {
                    return None;
                }
                pc = alt as usize;
            }
            _ => return None,
        }
    }
}

/// The pcs reachable from `start`, in order; None for a loop or too much
/// code.
fn reachable(g: &Func, start: usize) -> Option<Vec<usize>> {
    let mut seen = FxHashSet::default();
    let mut todo = vec![start];
    while let Some(pc) = todo.pop() {
        if !seen.insert(pc) {
            continue;
        }
        let ins = g.code.get(pc)?;
        if seen.len() > MAX_SITE || matches!(ins, I::Loop(_)) {
            return None;
        }
        if let Some(t) = target(ins) {
            if t <= pc {
                return None;
            }
            todo.push(t);
        }
        if let I::Switch { table, .. } = *ins {
            for &t in g.tables[table as usize].iter() {
                if t as usize <= pc {
                    return None;
                }
                todo.push(t as usize);
            }
        }
        let ends = matches!(ins, I::Jmp(_) | I::Ret1(_) | I::Ret { .. } | I::TailCall { .. } | I::TailCallK { .. } | I::Throw { .. } | I::Unreachable | I::Switch { .. });
        if !ends {
            todo.push(pc + 1);
        }
    }
    let mut v: Vec<usize> = seen.into_iter().collect();
    v.sort_unstable();
    Some(v)
}

/// Whether `ins` only computes into slots (the backward scan of
/// `predict` goes on past it).
fn plain(ins: &I) -> bool {
    matches!(
        ins,
        I::Mov(..)
            | I::Const(..)
            | I::Raw(..)
            | I::Code(..)
            | I::Add { .. }
            | I::Sub { .. }
            | I::AddImm { .. }
            | I::SubImm { .. }
            | I::Op1 { .. }
            | I::Op2 { .. }
            | I::OpI { .. }
            | I::MakeClosure { .. }
            | I::MakePairEnv { .. }
            | I::SetCode { .. }
            | I::Set2 { .. }
            | I::Set3 { .. }
            | I::SetI { .. }
            | I::PrimCall { .. }
    )
}

/// Whether `ins` makes a new object in its result slot.
fn allocates(ins: &I) -> bool {
    matches!(
        ins,
        I::Op2 { op: O2::Cons | O2::MakeVector, .. }
            | I::Op1 { op: O1::BoxNew | O1::AllocVector, .. }
            | I::OpI { op: OI::MakeVectorImm | OI::AllocStruct, .. }
            | I::MakeClosure { .. }
            | I::MakePairEnv { .. }
    )
}

/// The slots `ins` writes (calls aside: they write their frame).
fn writes(ins: &I, f: &Func, w: &mut dyn FnMut(S)) {
    match *ins {
        I::Mov(d, _)
        | I::Const(d, _)
        | I::Raw(d, _)
        | I::Code(d, _)
        | I::Recv1 { d, .. }
        | I::Add { d, .. }
        | I::Sub { d, .. }
        | I::AddImm { d, .. }
        | I::SubImm { d, .. }
        | I::Op1 { d, .. }
        | I::Op2 { d, .. }
        | I::OpI { d, .. }
        | I::MakeClosure { d, .. }
        | I::MakePairEnv { d }
        | I::PrimCall { d, .. }
        | I::PrimFast { d, .. } => w(d),
        I::Recv { rest, list, .. } => {
            for &d in f.lists[list as usize].iter() {
                w(d);
            }
            if rest < DROP_REST {
                w(rest);
            }
        }
        I::Arity { req, opt, rest, .. } => {
            for s in req + 1..=req + opt + rest as u16 {
                w(s);
            }
        }
        I::ArityKw { req, opt, rest, kw, .. } => {
            for s in req + 1..=req + opt {
                w(s);
            }
            let k = &f.kwargs[kw as usize];
            for &(_, s) in k.keys.iter() {
                w(s);
            }
            if rest {
                w(k.rest_slot);
            }
        }
        _ => {}
    }
}

/// The pc a branch or jump of `ins` goes to.
fn target(ins: &I) -> Option<usize> {
    let mut i = *ins;
    target_mut(&mut i).map(|t| *t as usize)
}

fn target_mut(ins: &mut I) -> Option<&mut u32> {
    match ins {
        I::Jmp(t)
        | I::Loop(t)
        | I::Br1 { t, .. }
        | I::BrFalse { t, .. }
        | I::Br2 { t, .. }
        | I::BrEq { t, .. }
        | I::BrLt { t, .. }
        | I::BrNumEq { t, .. }
        | I::BrConst { t, .. }
        | I::BrCode { t, .. }
        | I::BrImm { t, .. }
        | I::BrCmpI { t, .. }
        | I::PrimFast { t, .. } => Some(t),
        I::Arity { alt, .. } | I::ArityKw { alt, .. } if *alt != NO_ALT => Some(alt),
        _ => None,
    }
}

/// `ins` with each slot `s` renamed `ren[s]`; None when the arguments
/// of a primitive call would not stay in a row.
fn rename(ins: I, ren: &[S]) -> Option<I> {
    let r = |s: S| ren[s as usize];
    let row = |f: S, n: u16| (1..=n).all(|i| r(f + i) == r(f) + i);
    Some(match ins {
        I::Mov(d, a) => I::Mov(r(d), r(a)),
        I::Const(d, v) => I::Const(r(d), v),
        I::Raw(d, v) => I::Raw(r(d), v),
        I::Code(d, v) => I::Code(r(d), v),
        I::Br1 { op, neg, a, t } => I::Br1 { op, neg, a: r(a), t },
        I::BrFalse { neg, a, t } => I::BrFalse { neg, a: r(a), t },
        I::Br2 { op, neg, a, b, t } => I::Br2 { op, neg, a: r(a), b: r(b), t },
        I::BrEq { neg, a, b, t } => I::BrEq { neg, a: r(a), b: r(b), t },
        I::BrLt { neg, a, b, t } => I::BrLt { neg, a: r(a), b: r(b), t },
        I::BrNumEq { neg, a, b, t } => I::BrNumEq { neg, a: r(a), b: r(b), t },
        I::BrConst { neg, a, t, c } => I::BrConst { neg, a: r(a), t, c },
        I::BrCode { neg, a, t, code } => I::BrCode { neg, a: r(a), t, code },
        I::BrImm { op, neg, a, t, imm } => I::BrImm { op, neg, a: r(a), t, imm },
        I::BrCmpI { op, neg, a, t, imm } => I::BrCmpI { op, neg, a: r(a), t, imm },
        I::Add { d, a, b } => I::Add { d: r(d), a: r(a), b: r(b) },
        I::Sub { d, a, b } => I::Sub { d: r(d), a: r(a), b: r(b) },
        I::AddImm { d, a, imm } => I::AddImm { d: r(d), a: r(a), imm },
        I::SubImm { d, a, imm } => I::SubImm { d: r(d), a: r(a), imm },
        I::Op1 { op, d, a } => I::Op1 { op, d: r(d), a: r(a) },
        I::Op2 { op, d, a, b } => I::Op2 { op, d: r(d), a: r(a), b: r(b) },
        I::OpI { op, d, a, imm } => I::OpI { op, d: r(d), a: r(a), imm },
        I::Set2 { op, a, b } => I::Set2 { op, a: r(a), b: r(b) },
        I::Set3 { op, a, b, c } => I::Set3 { op, a: r(a), b: r(b), c: r(c) },
        I::SetI { op, a, b, imm } => I::SetI { op, a: r(a), b: r(b), imm },
        I::MakeClosure { d, nfree } => I::MakeClosure { d: r(d), nfree },
        I::SetCode { c, code } => I::SetCode { c: r(c), code: r(code) },
        I::MakePairEnv { d } => I::MakePairEnv { d: r(d) },
        I::PrimCall { d, id, f, nargs } if row(f, nargs) => I::PrimCall { d: r(d), id, f: r(f), nargs },
        I::PrimFast { d, id, a, b, two, t } => I::PrimFast { d: r(d), id, a: r(a), b: r(b), two, t },
        I::Jmp(t) => I::Jmp(t),
        _ => return None,
    })
}
