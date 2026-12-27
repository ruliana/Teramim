//! Baseline JIT (plugin, section 9): copy-and-patch code (`stencil`)
//! that runs on the VM's own frames (x86-64 and AArch64).
//!
//! A compiled function has the signature
//! `extern "C" fn(t: *mut Thread, fp: usize, nargs: usize, entry_pc: u32) -> u32`.
//! It runs the frame at `fp`, entered at bytecode pc `entry_pc` (0 or a
//! loop head, see `Func::entries`), and returns a status:
//!
//! - `RETURN`: the frame returned `t.nret` values, left at `fp`.
//! - `TAILCALL`: the frame was replaced by a tail call to the procedure in
//!   slot 0 (or the known function `t.tail_func`) with `t.nargs` arguments.
//!   The caller dispatches it, so tail calls run in constant native stack.
//! - `UNWIND`: a control transfer (`t.unwind_*`) left this frame. Native
//!   activations pass it down until the interpreter activation that owns
//!   the target frame resumes it there.
//! - `ERROR`: `t.err` was raised in the frame `t.fp` at `t.pc`; the
//!   innermost interpreter activation raises it in Scheme.
//! - `FATAL`: `t.err` cannot be raised in Scheme; it ends the program.
//!
//! Frames are shared with the interpreter, slot for slot, so the
//! interpreter can resume any frame native code left (after an unwind) and
//! the GC scans native and interpreted frames alike.
//!
//! Compiling copies a stencil per instruction (microseconds per
//! function), so it happens on the thread that found the function hot.

mod helpers;
mod loops;
pub mod spec;
mod stencil;

use crate::code::{self, Func};
use crate::interp::thread::Thread;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::Ordering::{Relaxed, Release};

pub const RETURN: u32 = 0;
pub const TAILCALL: u32 = 1;
pub const UNWIND: u32 = 2;
pub const ERROR: u32 = 3;
pub const FATAL: u32 = 4;

pub type Entry = unsafe extern "C" fn(*mut Thread, usize, usize, u32) -> u32;

struct Config {
    enabled: bool,
    threshold: u32,
    /// Runs of plain code before tier 2 (`hot`): times `threshold`,
    /// for each 1000 instructions of the function.
    hot: u32,
    /// Tier 2 (`spec`); `RVM_SPEC=0` turns it off.
    spec: bool,
}

/// RVM_JIT_DEBUG, a level (docs/architecture.md, section 9; 0: not set).
fn debug() -> u32 {
    static D: OnceLock<u32> = OnceLock::new();
    *D.get_or_init(|| std::env::var("RVM_JIT_DEBUG").map_or(0, |v| v.parse().unwrap_or(1)))
}

fn config() -> &'static Config {
    static C: OnceLock<Config> = OnceLock::new();
    C.get_or_init(|| {
        let enabled = std::env::var("RVM_JIT").map(|v| v != "0").unwrap_or(true);
        let schedule = crate::interp::schedule::get();
        let threshold = schedule.jit.unwrap_or(1000).max(1);
        let spec = std::env::var("RVM_SPEC").map(|v| v != "0").unwrap_or(true);
        let hot = schedule.hot.unwrap_or(300);
        Config { enabled, threshold, hot, spec }
    })
}

/// Whether tiering up is on (`RVM_JIT=0` turns it off; always off where
/// there are no stencils).
#[inline]
pub fn enabled() -> bool {
    config().enabled
}

/// Counter value (calls plus loop back-edges) that triggers compilation.
#[inline]
pub fn threshold() -> u32 {
    config().threshold
}

/// Run native code `f` on the frame at `fp`.
#[inline(always)]
pub fn enter(f: *mut u8, t: &mut Thread, fp: usize, nargs: usize, entry_pc: u32) -> u32 {
    let f: Entry = unsafe { std::mem::transmute(f) };
    unsafe { f(t as *mut Thread, fp, nargs, entry_pc) }
}

/// The short form of primitive `id` for `nargs` (1 or 2) arguments `a`,
/// `b` (unused with one): its value, or None when it has none or the
/// arguments are not the kind it handles.
pub fn prim_fast(id: u16, nargs: u16, a: u64, b: u64) -> Option<u64> {
    if nargs != 1 && nargs != 2 {
        return None;
    }
    let f = stencil::fast_table()[2 * id as usize + nargs as usize - 1];
    if f == 0 {
        return None;
    }
    let f: extern "C" fn(u64, u64) -> u64 = unsafe { std::mem::transmute(f) };
    let r = f(a, if nargs == 2 { b } else { 0 });
    (r != 0).then_some(r)
}

static COMPILED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static REFUSED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static JIT_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Number of functions compiled so far.
pub fn compiled() -> usize {
    COMPILED.load(Relaxed)
}

/// What the JIT did (printed under RVM_GC_STATS).
pub fn stats() -> String {
    let bytes = stencil::code_bytes();
    format!(
        "{} functions, {} us compiling, {} bytes of code, {} refused",
        compiled(),
        JIT_NS.load(Relaxed) / 1000,
        bytes,
        REFUSED.load(Relaxed)
    )
}

/// Whether primitive `id` has a short form for `nargs` arguments.
pub fn has_fast(id: u16, nargs: u16) -> bool {
    (nargs == 1 || nargs == 2) && stencil::fast_table()[2 * id as usize + nargs as usize - 1] != 0
}

/// Held while a function is compiled (one at a time; also across `fork`).
static COMPILING: Mutex<()> = Mutex::new(());

/// Compile function `id` on this thread and publish its entry point
/// (calls and loop heads pick it up). The compiler reads only the
/// immutable `Func` and the constants it embeds (which never move), and
/// the frame that found the function hot: `frame` is its slot 0, stopped
/// at the safepoint poll at `poll`, whose live slots show the procedures
/// tier 2 inlines (`spec`).
pub fn tier_up(id: u32, frame: *const u64, poll: u32) {
    let _one = COMPILING.lock().unwrap_or_else(|e| e.into_inner());
    compile_now(id, frame, poll);
}

/// The compiler held still (across `fork`).
pub fn pause() -> Held<()> {
    Held::new(&COMPILING)
}

/// A lock held across `fork`, so that no thread that is gone has it in the
/// child.
pub struct Held<T: 'static>(&'static Mutex<T>, std::sync::MutexGuard<'static, T>);

impl<T: Default> Held<T> {
    pub fn new(m: &'static Mutex<T>) -> Held<T> {
        Held(m, m.lock().unwrap_or_else(|e| e.into_inner()))
    }
    /// In a forked child the lock may name parent threads as waiters, and
    /// waking such a waiter fails (on macOS it traps in libdispatch), so
    /// it starts over, and the guard is never dropped.
    pub fn child(self) {
        let Held(m, mut g) = self;
        let v = std::mem::take(&mut *g);
        std::mem::forget(g);
        // SAFETY: the child has one thread; nothing else refers to it.
        unsafe { reset(m, Mutex::new(v)) };
    }
}

/// Replace `*p` without running its destructor.
///
/// # Safety
/// No other thread uses `*p`.
pub unsafe fn reset<T>(p: *const T, v: T) {
    unsafe { std::ptr::write(p.cast_mut(), v) }
}

/// Calls and loop turns of the plain machine code of `f` after which tier 2
/// takes its place: as many more as the function is larger, for so grows
/// what it costs. Inlining takes three times the compile time and twice the
/// machine code: most functions that get warm never pay that back.
#[inline]
pub fn hot(f: &Func) -> u32 {
    let c = config();
    (c.threshold as u64 * c.hot as u64 * f.code.len() as u64 / 1000).clamp(1, u32::MAX as u64 / 2) as u32
}

/// The next poll in `f` finds that it ran enough for the next tier.
pub fn warm_up(f: &Func) {
    if f.native.load(Relaxed).is_null() {
        f.counter.store(threshold() - 1, Relaxed);
    } else {
        f.warm.store(hot(f), Relaxed);
    }
}

/// The plain code of function `id` ran `hot` times: compile it for tier 2,
/// from the frame at `frame` that stopped at the poll `poll`, unless
/// that was done.
pub fn tier_two(id: u32, frame: *const u64, poll: u32) {
    let _one = COMPILING.lock().unwrap_or_else(|e| e.into_inner());
    let f = code::full(id);
    if spec::may_inline(f) {
        compile(f, speculate(f, frame, poll));
        spec::tried(id);
    }
}

/// Compile function `id` and publish its entry point, first as plain code.
/// Functions the JIT cannot compile stay interpreted.
fn compile_now(id: u32, frame: *const u64, poll: u32) {
    let f = code::full(id);
    if !f.native.load(Relaxed).is_null() {
        return;
    }
    let plain = config().spec && spec::may_inline(f);
    compile(f, if plain { Some(stencil::Src { count: Some(&f.warm), ..stencil::Src::own(f) }) } else { speculate(f, frame, poll) });
}

fn speculate(f: &'static Func, frame: *const u64, poll: u32) -> Option<stencil::Src> {
    // SAFETY: the frame's live slots hold values (its poll map).
    config().spec.then(|| spec::build(f, poll, &|s| crate::object::Value(unsafe { *frame.add(s as usize) }))).flatten()
}

/// Compile `f`, from `src` if that can be compiled.
fn compile(f: &'static Func, src: Option<stencil::Src>) {
    let id = f.id;
    let t0 = std::time::Instant::now();
    let r = match src.map(|src| stencil::compile(f, &src)) {
        Some(Ok(r)) => Ok(r),
        Some(Err(e)) => {
            if debug() > 0 {
                eprintln!("jit: tier 2 of function {} not compiled: {}", id, e);
            }
            stencil::compile(f, &stencil::Src::own(f))
        }
        None => stencil::compile(f, &stencil::Src::own(f)),
    };
    let dt = t0.elapsed().as_nanos() as u64;
    JIT_NS.fetch_add(dt, Relaxed);
    match r {
        Ok((wrapper, body)) => {
            f.native_body.store(body as *mut u8, Release);
            f.native.store(wrapper as *mut u8, Release);
            COMPILED.fetch_add(1, Relaxed);
        }
        Err(e) => {
            REFUSED.fetch_add(1, Relaxed);
            if debug() > 0 {
                eprintln!("jit: function {} not compiled: {}", id, e);
            }
            // Never try again.
            f.counter.store(threshold().wrapping_add(1), Relaxed);
        }
    }
}
