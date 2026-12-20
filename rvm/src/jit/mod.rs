//! Baseline JIT (plugin, section 9): copy-and-patch code (`stencil`)
//! that runs on the VM's own frames. x86-64 only for now; elsewhere every
//! function stays interpreted.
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

#[cfg(target_arch = "x86_64")]
mod helpers;
#[cfg(target_arch = "x86_64")]
mod stencil;

use crate::code;
use crate::interp::thread::Thread;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::Ordering::{Relaxed, Release};

pub const RETURN: u32 = 0;
pub const TAILCALL: u32 = 1;
pub const UNWIND: u32 = 2;
pub const ERROR: u32 = 3;
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))] // used by the JIT (x86-64 only for now)
pub const FATAL: u32 = 4;

pub type Entry = unsafe extern "C" fn(*mut Thread, usize, usize, u32) -> u32;

struct Config {
    enabled: bool,
    threshold: u32,
}

fn config() -> &'static Config {
    static C: OnceLock<Config> = OnceLock::new();
    C.get_or_init(|| {
        let enabled = cfg!(target_arch = "x86_64") && std::env::var("RVM_JIT").map(|v| v != "0").unwrap_or(true);
        let threshold = std::env::var("RVM_JIT_THRESHOLD")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(1000u32)
            .max(1);
        Config { enabled, threshold }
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

static COMPILED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static REFUSED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static JIT_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Number of functions compiled so far.
pub fn compiled() -> usize {
    COMPILED.load(Relaxed)
}

/// What the JIT did (printed under RVM_GC_STATS).
pub fn stats() -> String {
    #[cfg(target_arch = "x86_64")]
    let bytes = stencil::code_bytes();
    #[cfg(not(target_arch = "x86_64"))]
    let bytes = 0;
    format!(
        "{} functions, {} us compiling, {} bytes of code, {} refused",
        compiled(),
        JIT_NS.load(Relaxed) / 1000,
        bytes,
        REFUSED.load(Relaxed)
    )
}

/// Held while a function is compiled (one at a time; also across `fork`).
static COMPILING: Mutex<()> = Mutex::new(());

/// Compile function `id` on this thread and publish its entry point
/// (calls and loop heads pick it up). The compiler reads only the
/// immutable `Func` and the constants it embeds (which never move).
pub fn compile(id: u32) {
    let _one = COMPILING.lock().unwrap_or_else(|e| e.into_inner());
    compile_now(id);
}

/// The compiler held still (across `fork`).
pub struct Paused(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

pub fn pause() -> Paused {
    Paused(COMPILING.lock().unwrap_or_else(|e| e.into_inner()))
}

impl Paused {
    /// In a forked child the lock may name parent threads as waiters, and
    /// waking such a waiter fails (on macOS it traps in libdispatch), so
    /// it starts over, and the guard is never dropped.
    pub fn child(self) {
        std::mem::forget(self);
        // SAFETY: the child has one thread; nothing else refers to it.
        unsafe { reset(&raw const COMPILING, Mutex::new(())) };
    }
}

/// Replace `*p` without running its destructor.
///
/// # Safety
/// No other thread uses `*p`.
pub unsafe fn reset<T>(p: *const T, v: T) {
    unsafe { std::ptr::write(p.cast_mut(), v) }
}

/// Compile function `id` and publish its entry point. Functions the JIT
/// cannot compile stay interpreted.
fn compile_now(id: u32) {
    let f = code::full(id);
    if !f.native.load(Relaxed).is_null() {
        return;
    }
    let t0 = std::time::Instant::now();
    #[cfg(target_arch = "x86_64")]
    let r = stencil::compile(f);
    #[cfg(not(target_arch = "x86_64"))]
    let r: Result<(*const u8, *const u8), String> = Err("no JIT on this architecture".into());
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
            if std::env::var("RVM_JIT_DEBUG").is_ok() {
                eprintln!("jit: function {} not compiled: {}", id, e);
            }
            // Never try again.
            f.counter.store(threshold().wrapping_add(1), Relaxed);
        }
    }
}
