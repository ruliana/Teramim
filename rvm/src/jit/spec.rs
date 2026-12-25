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
//! Inlined code makes no call it could not inline (a tail call excepted,
//! below) and polls no safepoint, so it may stop at any point. While it
//! has stored nothing others can see, the original call runs instead: a
//! failed guard jumps to the bail block, and an error (its pc carries
//! BAIL) makes the interpreter go on in the frame at the call (`bail`),
//! which then raises the error, or calls a GOOPS method, as the plain
//! code does. After such a store the call cannot run again: a failure is
//! a deoptimization point (DEOPT), where `materialize` turns the inlined
//! calls into real frames and the interpreter goes on inside the
//! innermost one. A call it cannot inline becomes such a failure, as an
//! uncommon path (a cache to fill, an error to report), unless inlined
//! code already left there once (the path is common). A tail call the
//! inliner cannot inline is made for real from the call site, with the
//! frame as the original call would leave it (the caller's tail call
//! drops its frame from backtraces anyway).
//!
//! A call site inlines up to VARIANTS procedures it has seen, newest
//! first (`variants`): a variant whose guards fail before any store
//! starts the next one, the last one's failures go to the bail block,
//! and a procedure that cannot be inlined is called for real.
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
use crate::object::{self as o, FALSE, Value};
use crate::runtime::{self, BLOCKS, CONTROL, GENERIC, PURE};
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU32, AtomicU64};
use std::sync::atomic::Ordering::{Relaxed, Release};

/// RVM_JIT_DEBUG=3: why tier 2 did not inline a call.
macro_rules! why {
    ($g:expr, $pc:expr, $($m:tt)*) => {
        if std::env::var("RVM_JIT_DEBUG").as_deref() == Ok("3") {
            eprintln!("spec: not inlined: {} (#{}) pc {}: {}", crate::printer::to_string($g.name, false), $g.id, $pc, format!($($m)*));
        }
    };
}

/// Origin flag: inlined code. An error there bails (`bail`).
pub const BAIL: u32 = 1 << 31;
/// Origin flag: a call made from inlined code (the function's call
/// hints do not apply).
pub const INLINED: u32 = 1 << 30;
/// Origin flag (with BAIL): inlined code after a side effect, where the
/// original call can no longer run instead; the low bits index the
/// deoptimization table (`materialize`).
pub const DEOPT: u32 = 1 << 29;
pub const FLAGS: u32 = BAIL | INLINED | DEOPT;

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
    if f.code.len() > MAX_BASE || code::is_lazy(f) || rounds().get(&f.id).is_some_and(|e| e.rounds >= ROUNDS || e.compiles >= COMPILES) {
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
        stack: vec![(f.id, None)],
        limit: f.frame_len as usize + MAX_EXTENT,
        levels: Vec::new(),
        dirty: false,
        cur: 0,
        deopts: Vec::new(),
        djumps: Vec::new(),
        novel: false,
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
    // Publish the deoptimization points: global indices in the origins.
    if !out.deopts.is_empty() {
        let mut d = deopts();
        let first = d.len() as u32;
        if (first as usize + out.deopts.len()) as u64 > RA_PC_MASK {
            return None;
        }
        d.extend(out.deopts);
        for g in out.origin.iter_mut() {
            if *g & DEOPT != 0 {
                *g += first;
            }
        }
    }
    // The miss counter lives as long as the code (a word per compile,
    // at most COMPILES per function).
    let misses: &'static AtomicU32 = Box::leak(Box::new(AtomicU32::new(0)));
    let mut r = rounds();
    let e = r.entry(f.id).or_insert(Round { rounds: 0, compiles: 0, misses: 0, deopted: false });
    if e.compiles > 0 && !out.novel && !e.deopted {
        e.rounds += 1;
    }
    e.compiles += 1;
    e.misses = misses as *const _ as usize;
    e.deopted = false;
    drop(r);
    let code: &'static [I] = Box::leak(out.code.into_boxed_slice());
    PUBLISHED.fetch_add(1, Release);
    Some(Src { code, origin: out.origin.into(), at: at.into(), misses })
}

/// Tier-2 code built so far: `build` releases it, `ins` acquires.
static PUBLISHED: AtomicU32 = AtomicU32::new(0);

/// Instruction `*p` of a function's code, read by a helper that machine
/// code called: tier-2 code may come from another thread, and machine
/// code reaches it through loads that order nothing (`PUBLISHED`).
#[inline(always)]
pub unsafe fn ins(p: *const I) -> I {
    PUBLISHED.load(std::sync::atomic::Ordering::Acquire);
    unsafe { *p }
}

/// Bail out of inlined code that raised: the frame goes on at the call
/// whose inlined code it was, `pc` with the BAIL flag; returns that pc.
/// Guard misses (`I::BailCount`) after which a function is compiled
/// again, from the frame that is live then.
pub const MISSES: u32 = 512;
/// Times a function is compiled again with nothing new to inline (its
/// guards miss in ways variants do not tell apart); then it keeps its
/// own code.
const ROUNDS: u8 = 3;
/// Tier-2 compiles of one function in all (machine code is never freed).
const COMPILES: u16 = 16;

/// A function's tier-2 history.
struct Round {
    /// Compiles that found no procedure of a new shape at a call site.
    rounds: u8,
    compiles: u16,
    /// The miss counter of its current tier-2 code (0: none).
    misses: usize,
    /// Its current tier-2 code deoptimized: compiled again, it leaves
    /// out what it left at (`left`), which is new.
    deopted: bool,
}

fn rounds() -> std::sync::MutexGuard<'static, FxHashMap<u32, Round>> {
    static R: std::sync::OnceLock<Mutex<FxHashMap<u32, Round>>> = std::sync::OnceLock::new();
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
    if e.misses != misses as usize {
        return;
    }
    e.misses = 0;
    if std::env::var("RVM_JIT_DEBUG").as_deref() == Ok("3") {
        eprintln!("spec: respec #{}: rounds {} compiles {}", id, e.rounds, e.compiles);
    }
    let f = code::full(id);
    f.native.store(std::ptr::null_mut(), Release);
    f.native_body.store(std::ptr::null_mut(), Release);
    f.counter.store(0, Relaxed);
}

/// How the frame goes on after inlined code stopped at `pc` (an error,
/// or a guard that failed after a side effect).
pub enum Bail {
    /// At this pc of the function: the original call runs instead.
    Rerun(usize),
    /// Rebuild the frames of the inlined calls: `materialize(idx)`.
    Deopt(usize),
}

pub fn bail(pc: u64) -> Option<Bail> {
    if pc & BAIL as u64 == 0 {
        None
    } else if pc & DEOPT as u64 != 0 {
        Some(Bail::Deopt((pc & RA_PC_MASK) as usize))
    } else {
        Some(Bail::Rerun((pc & RA_PC_MASK) as usize))
    }
}

/// An inlined call, as a real frame: function `func` at `pos` words
/// above the frame of the function that inlined it, its slot j in tier-2
/// slot `ren[j]`; `ra`: its header (None: the header there stays, the
/// frame took the place of the one below by a tail call), `replaces`:
/// it took its caller's place (an inlined tail call).
struct Level {
    func: u32,
    ren: Box<[S]>,
    pos: u32,
    ra: Option<(u32, u32)>,
    replaces: bool,
}

/// A point in inlined code after a side effect: the live inlined frames,
/// outermost first, and the pc of the innermost one to go on at.
struct Deopt {
    /// The function whose tier-2 code it is.
    base: u32,
    frames: Box<[Arc<Level>]>,
    pc: u32,
}

/// Where deoptimized code went on: (function id, pc).
fn gone() -> std::sync::MutexGuard<'static, FxHashSet<(u32, u32)>> {
    static G: std::sync::OnceLock<Mutex<FxHashSet<(u32, u32)>>> = std::sync::OnceLock::new();
    G.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Inlined code left at pc `pc` of function `id` (a deoptimization).
fn left(id: u32, pc: u32) -> bool {
    gone().contains(&(id, pc))
}

fn deopts() -> std::sync::MutexGuard<'static, Vec<Deopt>> {
    static D: std::sync::OnceLock<Mutex<Vec<Deopt>>> = std::sync::OnceLock::new();
    D.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Write the frames of deoptimization point `idx` above the frame at
/// `fp` of the stack `st`: (frame, function, pc) the interpreter goes on
/// at. The inlined code made no call and polled no safepoint, so every
/// value is still in its tier-2 slot; a slot the innermost pc does not
/// use yet holds what was there (stack maps never name it live).
///
/// # Safety
/// `st[fp..]` is the frame tier-2 code stopped in, with MAX_EXTENT slots
/// above it in the stack.
pub unsafe fn materialize(idx: usize, st: *mut u64, fp: usize) -> (usize, u32, usize) {
    let (base, frames, pc) = {
        let d = deopts();
        (d[idx].base, d[idx].frames.clone(), d[idx].pc)
    };
    if let Some(e) = rounds().get_mut(&base) {
        e.deopted = true;
    }
    // Read all first: the real frames overlap the tier-2 slots.
    let vals: Vec<Vec<u64>> = frames.iter().map(|l| l.ren.iter().map(|&s| unsafe { *st.add(fp + s as usize) }).collect()).collect();
    let mut prev = 0;
    for (l, v) in frames.iter().zip(&vals) {
        let nfp = fp + l.pos as usize;
        if let Some((f, p)) = l.ra {
            unsafe {
                *st.add(nfp - 2) = (l.pos - prev) as u64;
                *st.add(nfp - 1) = ra(f, p);
            }
        }
        unsafe { std::ptr::copy_nonoverlapping(v.as_ptr(), st.add(nfp), v.len()) };
        prev = l.pos;
    }
    let last = frames.last().expect("a deoptimization point has a frame");
    gone().insert((last.func, pc));
    if std::env::var("RVM_JIT_DEBUG").as_deref() == Ok("3") {
        eprintln!("spec: deopt {}: {} frames, on in #{} at pc {}", idx, frames.len(), last.func, pc);
    }
    (fp + last.pos as usize, last.func, pc as usize)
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
    /// A GOOPS generic (an applicable struct whose procedure is a
    /// dispatcher): a site inlines the methods it cached (`Method`).
    Generic(Value),
    /// A method the dispatcher `d` of generic `g` cached for arguments
    /// whose first `k` classes are `classes`.
    Method { g: Value, d: Value, m: Value, f: &'static Func, classes: [Value; 4], k: u8 },
}

impl Target {
    fn value(self) -> Value {
        match self {
            Target::Closure(_, p) | Target::Prim(_, p) | Target::Generic(p) | Target::Method { g: p, .. } => p,
            Target::Known(_) => FALSE,
        }
    }
}

/// Procedures a call site inlines at once.
const VARIANTS: usize = 4;

/// The procedures tier 2 saw at call sites (function id, pc), newest
/// first, FALSE where none. The words are weak: a closure can hold all of
/// a program's data, and the code compiled for it checks its shape only.
fn seen() -> std::sync::MutexGuard<'static, FxHashMap<(u32, u32), &'static [AtomicU64]>> {
    static R: std::sync::OnceLock<Mutex<FxHashMap<(u32, u32), &'static [AtomicU64]>>> = std::sync::OnceLock::new();
    R.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// What the call at `pc` of `f` may call: `now`, what the frame shows,
/// then the procedures inlined there before that differ from it in
/// shape (another pipeline through a shared loop); and whether `now`
/// is of a new shape there.
fn variants(f: &Func, pc: usize, now: Target) -> (Vec<Target>, bool) {
    let mut v = vec![now];
    let Some(w) = seen().get(&(f.id, pc as u32)).copied() else { return (v, true) };
    let mut shapes = vec![shape(now.value(), 0)];
    let mut novel = true;
    for a in w {
        let p = Value(a.load(Relaxed));
        let sh = shape(p, 0);
        if sh == shapes[0] {
            novel = false;
        }
        if p == FALSE || shapes.contains(&sh) || v.len() == VARIANTS {
            continue;
        }
        let t = if o::is_closure(p) {
            code::try_get(o::closure_code(p)).map(|_| Target::Closure(code::full(o::closure_code(p)), p))
        } else if o::is_struct(p) {
            Some(Target::Generic(p))
        } else {
            Some(Target::Prim(o::prim_id(p), p))
        };
        if let Some(t) = t {
            shapes.push(sh);
            v.push(t);
        }
    }
    (v, novel)
}

/// `vs` with each generic replaced by the methods its dispatcher cached
/// for `nargs` arguments (none: it stays, as a call made for real).
fn methods(vs: Vec<Target>, nargs: usize) -> Vec<Target> {
    let mut out = Vec::new();
    for t in vs {
        let Target::Generic(g) = t else {
            out.push(t);
            continue;
        };
        let Some((d, ms)) = runtime::goops::cached_methods(g, nargs) else {
            out.push(t);
            continue;
        };
        for (m, cs) in ms {
            if out.len() == VARIANTS {
                break;
            }
            if o::is_closure(m) && cs.len() <= 4 && code::try_get(o::closure_code(m)).is_some() {
                let mut classes = [FALSE; 4];
                classes[..cs.len()].copy_from_slice(&cs);
                out.push(Target::Method { g, d, m, f: code::full(o::closure_code(m)), classes, k: cs.len() as u8 });
            }
        }
    }
    out.truncate(VARIANTS);
    out
}

/// Remember the procedures inlined at `pc` of function `id`.
fn remember(id: u32, pc: usize, ps: &[Value]) {
    let mut s = seen();
    let w = *s.entry((id, pc as u32)).or_insert_with(|| o::weak::weak_words(VARIANTS));
    for i in 0..VARIANTS {
        let p = ps.get(i).copied().unwrap_or(FALSE);
        o::set_root_word(&w[i], p);
    }
}

/// What guards on a procedure check: its code, and that of the
/// procedures its free variables hold, two deep.
fn shape(p: Value, depth: u32) -> Vec<u64> {
    if !o::is_closure(p) {
        return vec![p.0];
    }
    let mut v = vec![o::closure_code(p) as u64];
    if depth < 2 {
        for i in 1..o::len_of(p).min(9) {
            let x = o::get(p, i);
            if o::is_closure(x) || o::is(x, o::T_PRIM) {
                v.extend(shape(x, depth + 1));
            } else {
                v.push(0);
            }
        }
    }
    v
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
        if o::is_struct(p) && o::header(p) & o::F_APPLICABLE != 0 {
            return Some(Target::Generic(p));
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
    /// The functions being inlined (no recursion), each with its closure
    /// if that is known.
    stack: Vec<(u32, Option<Value>)>,
    /// Slots inlined code may use.
    limit: usize,
    /// The inlined calls being emitted, as frames (`Level`).
    levels: Vec<Arc<Level>>,
    /// A side effect may have happened in the site's code so far.
    dirty: bool,
    /// The pc of the innermost inlined function a failure there goes on
    /// at, once dirty.
    cur: u32,
    /// This function's deoptimization points (indices from 0 until
    /// `build` publishes them).
    deopts: Vec<Deopt>,
    /// Jumps to a deoptimization point: (jump, point).
    djumps: Vec<(usize, u32)>,
    /// A call site sees a procedure of a shape it did not inline before.
    novel: bool,
}

struct Mark {
    len: usize,
    bails: usize,
    stack: usize,
    levels: usize,
    dirty: bool,
    deopts: usize,
    djumps: usize,
}

/// Where an inlined call's frame would be (`Level`).
#[derive(Clone, Copy)]
struct Frame {
    pos: u32,
    ra: Option<(u32, u32)>,
    replaces: bool,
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
    /// Inlined code at the current point: an error there bails.
    fn region(&mut self, ins: I) -> usize {
        let o = self.here(self.cur);
        self.push(ins, o, false)
    }
    /// The origin of inlined code that would go on at pc `at` of the
    /// innermost inlined function: the original call while no side
    /// effect can have happened, else a deoptimization point.
    fn here(&mut self, at: u32) -> u32 {
        if !self.dirty || self.levels.is_empty() {
            return self.bail_at | BAIL;
        }
        let mut frames: Vec<Arc<Level>> = Vec::with_capacity(self.levels.len());
        for l in &self.levels {
            if l.replaces {
                frames.pop();
            }
            frames.push(l.clone());
        }
        let same = self.deopts.last().is_some_and(|d| d.pc == at && d.frames.len() == frames.len() && d.frames.iter().zip(&frames).all(|(a, b)| Arc::ptr_eq(a, b)));
        if !same {
            self.deopts.push(Deopt { base: self.stack[0].0, frames: frames.into(), pc: at });
        }
        BAIL | DEOPT | (self.deopts.len() - 1) as u32
    }
    /// A jump (or branch) taken when inlined code cannot go on: to the
    /// site's bail block, or once dirty, to the deoptimization point at
    /// pc `at` of the innermost inlined function.
    fn fail(&mut self, ins: I, at: u32) {
        let o = self.here(at);
        let j = self.push(ins, o, false);
        if o & DEOPT != 0 {
            self.djumps.push((j, o & !FLAGS));
        } else {
            self.bails.push(j);
        }
    }
    /// Inlined code stops at pc `at` of the innermost inlined function
    /// (a call it does not make, an error, several values): the real
    /// frames go on there (a deoptimization point, even before a store),
    /// so that the next compile knows the path is taken (`left`) instead
    /// of the whole call running again each time.
    fn trap(&mut self, at: u32) {
        let dirty = std::mem::replace(&mut self.dirty, true);
        self.fail(I::Jmp(0), at);
        self.dirty = dirty;
    }
    /// Guards that the call at `at` with frame `src` calls method `t`:
    /// with `full`, that the callee is its generic and the generic's
    /// dispatcher is the one it came from (failures returned: they skip
    /// the generic's other methods), then the classes of the first `kk`
    /// arguments into slots `base..`; then that the classes are the
    /// method's. What they compare with goes to `held`.
    #[allow(clippy::too_many_arguments)]
    fn method_guards(&mut self, t: &Target, src: &[S], base: S, kk: usize, full: bool, at: u32, held: &mut Vec<Value>) -> Vec<usize> {
        let Target::Method { g, d, m, classes, k, .. } = *t else { unreachable!() };
        let mut skip = Vec::new();
        if full {
            let n = self.bails.len();
            self.fail(I::BrConst { neg: true, a: src[0], t: 0, c: g }, at);
            self.region(I::OpI { op: OI::StructRefImm, d: base, a: src[0], imm: 0 });
            self.fail(I::BrConst { neg: true, a: base, t: 0, c: d }, at);
            skip = self.bails.split_off(n);
            for i in 0..kk {
                self.region(I::Op1 { op: O1::ClassOf, d: base + i as S, a: src[1 + i] });
            }
            held.push(d);
        }
        for (i, &c) in classes[..k as usize].iter().enumerate() {
            self.fail(I::BrConst { neg: true, a: base + i as S, t: 0, c }, at);
        }
        held.push(m);
        held.extend_from_slice(&classes[..k as usize]);
        skip
    }
    fn mark(&self) -> Mark {
        Mark {
            len: self.code.len(),
            bails: self.bails.len(),
            stack: self.stack.len(),
            levels: self.levels.len(),
            dirty: self.dirty,
            deopts: self.deopts.len(),
            djumps: self.djumps.len(),
        }
    }
    fn reset(&mut self, m: Mark) {
        self.code.truncate(m.len);
        self.origin.truncate(m.len);
        self.own.truncate(m.len);
        self.bails.truncate(m.bails);
        self.stack.truncate(m.stack);
        self.levels.truncate(m.levels);
        self.dirty = m.dirty;
        self.deopts.truncate(m.deopts);
        self.djumps.truncate(m.djumps);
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
        let Some(target) = base.callee_of(&ins, pc) else { why!(f, pc, "callee not known or not inlinable: {:?}", base.predict(fs, pc, 0).map(|v| crate::printer::to_string(v, true))); return None };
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
        self.levels.clear();
        self.dirty = false;
        self.cur = pm as u32;
        self.djumps.clear();
        let exit = if tail { Exit::Ret } else { Exit::Val { d, call: Some(fs) } };
        // Variants that call for real: to the bail block past its count.
        let mut plains: Vec<usize> = Vec::new();
        let conts = (|| -> Option<Vec<usize>> {
            // The setup, but the moves the callee reads through.
            let skip: Vec<usize> = setup.src.iter().filter_map(|s| s.1).collect();
            for q in pm..pc {
                if !skip.contains(&q) {
                    self.region(f.code[q]);
                }
            }
            let src: Vec<S> = setup.src.iter().map(|s| s.0).collect();
            let args: Vec<Option<Value>> = (1..=n).map(|i| base.predict(fs + i, pc, 0)).collect();
            // As a real frame: at the call's slot, returning to the
            // instruction after it; a tail call's takes the place of
            // this one.
            let frame = if tail { Frame { pos: 0, ra: None, replaces: true } } else { Frame { pos: fs as u32, ra: Some((f.id, pc as u32 + 1)), replaces: false } };
            // One variant per procedure seen here, newest first: while
            // nothing was stored, a variant that cannot go on starts the
            // next one; the last one's failures go to the bail block.
            let mut conts = Vec::new();
            let mut fell: Vec<usize> = Vec::new();
            let mut kept = Vec::new();
            let mut inlined = 0;
            let (vs, novel) = variants(f, pc, target);
            self.novel |= novel;
            let mut held = Vec::new();
            let ts = methods(vs, n as usize);
            // Methods of one generic in a row share its guards: the
            // generic and its dispatcher, checked once (a miss skips the
            // group), and the classes of its arguments, loaded once into
            // slots above the frame that the inlined code leaves alone.
            let mut group: Option<(Value, Value, usize, Vec<usize>)> = None;
            let base = f.frame_len as S;
            for (ti, &t) in ts.iter().enumerate() {
                let shared = match (t, &group) {
                    (Target::Method { g, d, .. }, Some((gg, dd, kk, _))) if g == *gg && d == *dd => Some(*kk),
                    _ => None,
                };
                if shared.is_none()
                    && let Some((_, _, _, skip)) = group.take()
                {
                    fell.extend(skip);
                }
                // Classes loaded for this generic's methods.
                let kk = shared.unwrap_or_else(|| match t {
                    Target::Method { g, .. } => ts[ti..].iter().map(|u| if let Target::Method { g: h, k, .. } = *u && h == g { k as usize } else { 0 }).max().unwrap_or(0),
                    _ => 0,
                });
                let prev = std::mem::take(&mut fell);
                let vm = self.mark();
                self.levels.clear();
                self.dirty = false;
                self.cur = pm as u32;
                let start = self.code.len();
                let mut skip = Vec::new();
                let c = match t {
                    Target::Closure(g, p) => {
                        self.fail(I::BrCode { neg: true, a: src[0], t: 0, code: o::closure_code(p) }, pm as u32);
                        // Above the frame: the frame being set up stays
                        // for the bail block.
                        self.inline(g, Some(p), f.frame_len as usize, &src, &args, exit, frame)
                    }
                    Target::Prim(id, p) => {
                        self.fail(I::BrConst { neg: true, a: src[0], t: 0, c: p }, pm as u32);
                        self.prim(id, &src, fs, exit)
                    }
                    Target::Method { m, f: mf, .. } => {
                        skip = self.method_guards(&t, &src, base, kk, shared.is_none(), pm as u32, &mut held);
                        // The method in the callee's slot 0, above the
                        // classes.
                        let ms = base + kk as S;
                        self.region(I::Const(ms, m));
                        let mut msrc = src.clone();
                        msrc[0] = ms;
                        self.inline(mf, Some(m), ms as usize, &msrc, &args, exit, frame)
                    }
                    Target::Known(_) | Target::Generic(_) => None,
                };
                match c {
                    Some(c) if self.code.len() - start <= MAX_SITE => {
                        conts.extend(c);
                        inlined += 1;
                    }
                    _ => {
                        // Not inlined: this procedure is called for
                        // real, without counting a miss.
                        self.reset(vm);
                        self.levels.clear();
                        self.dirty = false;
                        match t {
                            Target::Closure(_, p) => self.fail(I::BrCode { neg: true, a: src[0], t: 0, code: o::closure_code(p) }, pm as u32),
                            Target::Prim(_, p) | Target::Generic(p) => self.fail(I::BrConst { neg: true, a: src[0], t: 0, c: p }, pm as u32),
                            Target::Method { .. } => skip = self.method_guards(&t, &src, base, kk, shared.is_none(), pm as u32, &mut held),
                            Target::Known(_) => {}
                        }
                        plains.push(self.region(I::Jmp(0)));
                    }
                }
                self.patch(&prev, start);
                fell = std::mem::take(&mut self.bails);
                if let Target::Method { g, d, .. } = t {
                    match &mut group {
                        Some(gr) => gr.3.extend(skip),
                        None => group = Some((g, d, kk, skip)),
                    }
                }
                kept.push(t.value());
            }
            if let Some((_, _, _, skip)) = group.take() {
                fell.extend(skip);
            }
            // Also when nothing was inlined: what was tried is not new
            // to the next compile.
            kept.dedup();
            remember(f.id, pc, &kept);
            if inlined == 0 {
                return None;
            }
            self.bails = fell;
            // What the guards compare with and the inlined code reads
            // stays alive with the code (machine code is never freed).
            if !held.is_empty() {
                o::root_words(&held);
            }
            if std::env::var("RVM_JIT_DEBUG").as_deref() == Ok("3") {
                eprintln!("spec: {} (#{}) pc {}: {} variants, {} inlined: {:?}", crate::printer::to_string(f.name, false), f.id, pc, kept.len(), inlined, kept.iter().map(|&p| if o::is_closure(p) { o::closure_code(p) as i64 } else { -1 }).collect::<Vec<_>>());
            }
            Some(conts)
        })();
        let ok = conts.is_some();
        if !ok {
            why!(f, pc, "callee not inlined");
            self.reset(m);
            for (i, g, o) in taken {
                self.push(i, g, o);
            }
            return None;
        }
        let conts = conts.unwrap();
        // Deoptimization points: count the miss, then leave through the
        // error exit, which `materialize`s the frames.
        let mut djumps = std::mem::take(&mut self.djumps);
        djumps.sort_by_key(|&(_, d)| d);
        let mut last = None;
        for (j, d) in djumps {
            if last.is_none_or(|(ld, _)| ld != d) {
                let at = self.push(I::BailCount, pm as u32, true);
                self.push(I::Unreachable, BAIL | DEOPT | d, false);
                last = Some((d, at));
            }
            *target_mut(&mut self.code[j]).unwrap() = last.unwrap().1 as u32;
        }
        let bail = self.code.len();
        self.push(I::BailCount, pm as u32, true);
        for q in pm..pc {
            self.push(f.code[q], q as u32, true);
        }
        self.push(ins, pc as u32, true);
        let bails = std::mem::take(&mut self.bails);
        self.patch(&bails, bail);
        self.patch(&plains, bail + 1);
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
            self.fail(I::PrimFast { d, id, a: frame[1], b: frame[n as usize], two: n == 2, t: 0 }, self.cur);
        } else if pd.flags & (GENERIC | BLOCKS) == 0 {
            // The arguments in a row: where they are, else moved to the
            // call's frame (`scratch`).
            let f = if n > 0 && frame.iter().enumerate().all(|(i, &s)| i == 0 || s == frame[1] + i as S - 1) {
                frame[1] - 1
            } else {
                let row = scratch + 1..=scratch + n as S;
                if scratch as usize + n as usize >= self.limit || frame.iter().enumerate().skip(1).any(|(i, s)| row.contains(s) && *s != scratch + i as S) {
                    return None;
                }
                for (i, &s) in frame.iter().enumerate().skip(1) {
                    if s != scratch + i as S {
                        self.region(I::Mov(scratch + i as S, s));
                    }
                }
                scratch
            };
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
    fn inline(&mut self, g: &'static Func, slot0: Option<Value>, k: usize, src: &[S], args: &[Option<Value>], exit: Exit, frame: Frame) -> Option<Vec<usize>> {
        let m = self.mark();
        let saved = self.cur;
        let r = self.inline_clause(g, slot0, k, src, args, exit, frame);
        self.cur = saved;
        if r.is_none() {
            self.reset(m);
        }
        r
    }

    fn inline_clause(&mut self, g: &'static Func, slot0: Option<Value>, k: usize, src: &[S], args: &[Option<Value>], exit: Exit, frame: Frame) -> Option<Vec<usize>> {
        let nargs = (src.len() - 1) as u16;
        // The same code in another closure is no recursion: `(mapping f)'
        // and `(mapping g)' in one pipeline.
        let recursive = self.stack.iter().any(|&(id, p)| id == g.id && p.zip(slot0).is_none_or(|(p, q)| p == q));
        if self.stack.len() > MAX_DEPTH || recursive || k + g.frame_len as usize > self.limit {
            why!(g, 0, "depth {}, recursive {}, slots {}", self.stack.len(), recursive, k + g.frame_len as usize);
            return None;
        }
        let Some(c0) = clause(g, nargs) else { why!(g, 0, "no clause for {} arguments", nargs); return None };
        let Some(pcs) = reachable(g, c0) else { why!(g, c0, "a loop, or too large"); return None };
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
        self.stack.push((g.id, slot0));
        self.levels.push(Arc::new(Level { func: g.id, ren: ren.clone().into(), pos: frame.pos, ra: frame.ra, replaces: frame.replaces }));
        let mut map: FxHashMap<usize, usize> = FxHashMap::default();
        // (tier-2 jump, pc of g it goes to)
        let mut fix: Vec<(usize, usize)> = Vec::new();
        let mut conts: Vec<usize> = Vec::new();
        let mut taken: Option<usize> = None;
        let r = |s: S| ren[s as usize];
        // A failure in a call or its setup goes on at the setup's start:
        // the setup moves the callee reads through are not made.
        let mut resume: FxHashMap<usize, usize> = FxHashMap::default();
        for &pc in &pcs {
            if matches!(g.code[pc], I::Call { .. } | I::CallK { .. } | I::TailCall { .. } | I::TailCallK { .. }) {
                let st = setup(&body, pc, &|s| ren[s as usize]);
                for q in st.start..=pc {
                    resume.insert(q, st.start);
                }
            }
        }
        for &pc in &pcs {
            map.insert(pc, self.code.len());
            if taken == Some(pc) {
                // The value-taking instruction of an inlined call.
                continue;
            }
            let ins = g.code[pc];
            self.cur = *resume.get(&pc).unwrap_or(&pc) as u32;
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
                    taken = Some(pc + 1);
                    let d = g.code.get(pc + 1).and_then(|x| value_slot(g, x, fs));
                    match d.and_then(|d| self.call(&body, pc, k, &ren, &map, Exit::Val { d: d.map(r), call: None })) {
                        Some(c) => {
                            let here = self.code.len();
                            self.patch(&c, here);
                        }
                        // A call that stays a call: an uncommon path (a
                        // cache to fill, an error to report) leaves the
                        // inlined code, which then makes it, unless
                        // inlined code left there before (the path is
                        // common). The code after it is reached only
                        // from elsewhere.
                        None if !left(g.id, self.cur) => self.trap(self.cur),
                        None => {
                            why!(g, pc, "a call it cannot inline");
                            return None;
                        }
                    }
                }
                I::TailCall { f: fs, nargs: n } | I::TailCallK { f: fs, nargs: n, .. } => match self.call(&body, pc, k, &ren, &map, exit) {
                    Some(c) => conts.extend(c),
                    None => {
                        let frame: Vec<S> = (0..=n).map(|i| r(fs + i)).collect();
                        if self.commit(ins, &frame, k + g.frame_len as usize, exit, &mut conts).is_none() {
                            why!(g, pc, "tail call out of reach");
                            return None;
                        }
                    }
                },
                // Error paths and multiple values: the original call
                // does them.
                I::Throw { .. } | I::Unreachable | I::Ret { .. } => self.trap(self.cur),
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
                I::Set2 { op: O2Set::FluidSet, .. } => return None,
                I::Set2 { a, .. } | I::Set3 { a, .. } | I::SetI { a, .. } | I::SetCode { c: a, .. } => {
                    // A store others can see: from here on a failure
                    // cannot run the original call again.
                    if !is_fresh(a) && !matches!(ins, I::Set2 { op: O2Set::CacheSet, .. }) {
                        self.dirty = true;
                    }
                    let Some(ri) = rename(ins, &ren) else { why!(g, pc, "{:?}", ins); return None };
                    self.region(ri);
                }
                I::PrimCall { id, .. } => {
                    let fl = runtime::registry().prims[id as usize].flags;
                    if fl & PURE == 0 || fl & (BLOCKS | CONTROL) != 0 {
                        why!(g, pc, "impure primitive");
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
                    let Some(ri) = rename(ins, &ren) else { why!(g, pc, "{:?}", ins); return None };
                    let j = self.region(ri);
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
                | I::PushState { .. }
                | I::PopFluid
                | I::BailCount => {
                    why!(g, pc, "{:?}", ins);
                    return None;
                }
            }
        }
        for (j, t) in fix {
            let Some(&tt) = map.get(&t) else { why!(g, t, "jump out of the clause"); return None };
            *target_mut(&mut self.code[j]).unwrap() = tt as u32;
        }
        self.stack.pop();
        self.levels.pop();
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
        // Once dirty, a failure here goes on at the call's setup in the
        // caller's code; the callee's frame is the caller's call slot
        // (a tail call's takes the caller's place).
        let saved = self.cur;
        self.cur = st.start as u32;
        let up = self.levels.last().expect("an inner call has an inlined caller").clone();
        let frame = if matches!(ins, I::TailCall { .. } | I::TailCallK { .. }) {
            Frame { pos: up.pos, ra: up.ra, replaces: true }
        } else {
            Frame { pos: up.pos + cs as u32, ra: Some((body.f.id, pc as u32 + 1)), replaces: false }
        };
        let r = (|| match target {
            Target::Closure(g, p) => {
                self.fail(I::BrCode { neg: true, a: src[0], t: 0, code: o::closure_code(p) }, st.start as u32);
                self.inline(g, Some(p), fs as usize, &src, &args, exit, frame)
            }
            Target::Known(g) => self.inline(g, None, fs as usize, &src, &args, exit, frame),
            Target::Prim(id, p) => {
                self.fail(I::BrConst { neg: true, a: src[0], t: 0, c: p }, st.start as u32);
                self.prim(id, &src, fs, exit)
            }
            // One method cached for this many arguments: inlined behind
            // its guards (several: the call stays).
            Target::Generic(_) => {
                let ms = methods(vec![target], n as usize);
                let [t @ Target::Method { m, f: mf, k, .. }] = ms[..] else { return None };
                let mut held = Vec::new();
                let skip = self.method_guards(&t, &src, fs, k as usize, true, st.start as u32, &mut held);
                self.bails.extend(skip);
                o::root_words(&held);
                let at = fs + k as S;
                self.region(I::Const(at, m));
                let mut msrc = src.clone();
                msrc[0] = at;
                self.inline(mf, Some(m), at as usize, &msrc, &args, exit, frame)
            }
            Target::Method { .. } => None,
        })();
        self.cur = saved;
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
            Exit::Val { call: None, .. } => self.fail(I::Jmp(0), self.cur),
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
        if !ends(ins) {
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
pub fn writes(ins: &I, f: &Func, w: &mut dyn FnMut(S)) {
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

/// The slots `ins` reads.
pub fn reads(ins: &I, f: &Func, r: &mut dyn FnMut(S)) {
    match *ins {
        I::Mov(_, a)
        | I::Ret1(a)
        | I::Br1 { a, .. }
        | I::BrFalse { a, .. }
        | I::BrConst { a, .. }
        | I::BrCode { a, .. }
        | I::BrImm { a, .. }
        | I::BrCmpI { a, .. }
        | I::Switch { a, .. }
        | I::AddImm { a, .. }
        | I::SubImm { a, .. }
        | I::Op1 { a, .. }
        | I::OpI { a, .. }
        | I::Prompt { tag: a, .. }
        | I::PushState { a }
        | I::PrimFast { a, two: false, .. } => r(a),
        I::Br2 { a, b, .. }
        | I::BrEq { a, b, .. }
        | I::BrLt { a, b, .. }
        | I::BrNumEq { a, b, .. }
        | I::Add { a, b, .. }
        | I::Sub { a, b, .. }
        | I::Op2 { a, b, .. }
        | I::Set2 { a, b, .. }
        | I::SetI { a, b, .. }
        | I::SetCode { c: a, code: b }
        | I::Wind { a, b }
        | I::PushFluid { a, b }
        | I::PrimFast { a, b, two: true, .. } => {
            r(a);
            r(b);
        }
        I::Set3 { a, b, c, .. } => {
            r(a);
            r(b);
            r(c);
        }
        I::Call { f, nargs } | I::CallK { f, nargs, .. } | I::TailCall { f, nargs } | I::TailCallK { f, nargs, .. } => (f..=f + nargs).for_each(r),
        I::PrimCall { f, nargs, .. } => (f + 1..=f + nargs).for_each(r),
        I::Recv1 { f, .. } => r(f),
        // (The values a call left, which the frame has.)
        I::Recv { f: fs, list, .. } => (fs..fs + f.lists[list as usize].len() as S).for_each(r),
        I::Ret { list } | I::Throw { list, .. } => f.lists[list as usize].iter().for_each(|&s| r(s)),
        I::Arity { req, opt, rest, .. } | I::ArityKw { req, opt, rest, .. } => (0..=req + opt + rest as S).for_each(r),
        I::Const(..)
        | I::Raw(..)
        | I::Code(..)
        | I::Jmp(_)
        | I::Loop(_)
        | I::Enter
        | I::Decode
        | I::MakeClosure { .. }
        | I::MakePairEnv { .. }
        | I::BailCount
        | I::Unwind
        | I::PopFluid
        | I::Unreachable => {}
    }
}

/// Whether nothing follows `ins` by falling through.
pub fn ends(ins: &I) -> bool {
    matches!(ins, I::Jmp(_) | I::Loop(_) | I::Ret1(_) | I::Ret { .. } | I::TailCall { .. } | I::TailCallK { .. } | I::Throw { .. } | I::Unreachable | I::Switch { .. })
}

/// The pc a branch or jump of `ins` goes to.
pub fn target(ins: &I) -> Option<usize> {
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
