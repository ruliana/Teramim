//! Baseline JIT (plugin, section 9): Cranelift code that runs on the VM's
//! own frames.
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
//! the GC scans native and interpreted frames alike. Every value lives in
//! its frame slot across calls and polls.

mod codegen;
mod helpers;
mod stencil;

use crate::code;
use crate::interp::thread::Thread;
use std::sync::atomic::Ordering::{Relaxed, Release};
use std::sync::{Mutex, OnceLock};

pub const RETURN: u32 = 0;
pub const TAILCALL: u32 = 1;
pub const UNWIND: u32 = 2;
pub const ERROR: u32 = 3;
pub const FATAL: u32 = 4;

pub type Entry = unsafe extern "C" fn(*mut Thread, usize, usize, u32) -> u32;

struct Config {
    enabled: bool,
    /// `RVM_JIT=stencil`: the copy-and-patch tier instead of Cranelift.
    stencil: bool,
    threshold: u32,
}

fn config() -> &'static Config {
    static C: OnceLock<Config> = OnceLock::new();
    C.get_or_init(|| {
        let enabled = std::env::var("RVM_JIT").map(|v| v != "0").unwrap_or(true);
        let stencil = std::env::var("RVM_JIT").is_ok_and(|v| v == "stencil");
        let threshold = std::env::var("RVM_JIT_THRESHOLD")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(1000u32)
            .max(1);
        Config { enabled, stencil, threshold }
    })
}

/// Whether tiering up is on (`RVM_JIT=0` turns it off).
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

/// Number of functions compiled so far.
pub fn compiled() -> usize {
    COMPILED.load(Relaxed)
}

static JIT_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// "N functions, T ms" spent compiling (printed under RVM_GC_STATS).
pub fn stats() -> String {
    let mut s = format!("{} functions, {} ms compiling", compiled(), JIT_NS.load(Relaxed) / 1_000_000);
    if config().stencil {
        s += &format!(", {} us, {} bytes of stencil code, {} refused", JIT_NS.load(Relaxed) / 1000, stencil::code_bytes(), REFUSED.load(Relaxed));
    }
    s
}

static REFUSED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The compiler of `RVM_JIT_SYNC=1` (the calling thread compiles).
static JIT: OnceLock<Mutex<codegen::Jit>> = OnceLock::new();

/// Request compilation of function `id`. By default the request goes to
/// the background compiler threads and the caller keeps interpreting;
/// the native entry is published when ready (calls and loop heads pick
/// it up). `RVM_JIT_SYNC=1` compiles on the calling thread. A compiler
/// reads only the immutable `Func` and the constants it embeds (which
/// never move), so it needs no mutator.
pub fn compile(id: u32) {
    static SYNC: OnceLock<bool> = OnceLock::new();
    // The deterministic scheduler: compiled code appears at the same
    // point of every run.
    if *SYNC.get_or_init(|| std::env::var_os("RVM_JIT_SYNC").is_some() || crate::interp::det::on()) {
        let jit = JIT.get_or_init(|| Mutex::new(codegen::Jit::new()));
        return compile_now(&mut jit.lock().unwrap(), id);
    }
    let mut q = QUEUE.lock().unwrap();
    q.pending.push(id);
    if q.idle == 0 && q.workers < workers() {
        q.workers += 1;
        crate::runtime::asyncs::helper_thread("jit", worker).expect("jit thread");
    } else {
        QUEUE_CV.notify_one();
    }
}

/// Compiler threads: a second one starts when a request finds the first
/// busy. One function of thousands of instructions takes a third of a
/// second, and everything that got hot meanwhile waited behind it.
fn workers() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| std::env::var("RVM_JIT_THREADS").ok().and_then(|s| s.parse().ok()).unwrap_or(2).max(1))
}

pub struct Queue {
    pending: Vec<u32>,
    workers: usize,
    idle: usize,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue { pending: Vec::new(), workers: 0, idle: 0 });
static QUEUE_CV: std::sync::Condvar = std::sync::Condvar::new();
/// Held (shared) while a function is compiled.
static COMPILING: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// A compiler thread, with a compiler of its own: takes the hottest
/// pending function each time.
fn worker() {
    let mut jit = codegen::Jit::new();
    loop {
        let id = {
            let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            while q.pending.is_empty() {
                q.idle += 1;
                q = QUEUE_CV.wait(q).unwrap_or_else(|e| e.into_inner());
                q.idle -= 1;
            }
            let heat = |&id: &u32| code::get(id).counter.load(Relaxed);
            let i = (0..q.pending.len()).max_by_key(|&i| heat(&q.pending[i])).unwrap();
            q.pending.swap_remove(i)
        };
        let _busy = COMPILING.read().unwrap_or_else(|e| e.into_inner());
        compile_now(&mut jit, id);
        // Compiling one function allocates up to tens of MB, all freed at
        // the end; kept for reuse, it stayed resident for the rest of the
        // run (slatex 213 -> 163 MB, compiler 473 -> 374 MB).
        crate::release_free_memory();
    }
}

/// The compilers held still (across `fork`: the child gets them between
/// two functions).
pub struct Paused(std::sync::MutexGuard<'static, Queue>, #[allow(dead_code)] std::sync::RwLockWriteGuard<'static, ()>);

pub fn pause() -> Paused {
    let still = COMPILING.write().unwrap_or_else(|e| e.into_inner());
    Paused(QUEUE.lock().unwrap_or_else(|e| e.into_inner()), still)
}

impl Paused {
    /// In a forked child the compiler threads are gone: the next request
    /// starts one. The locks and the condition variable still name them
    /// as waiters, and waking such a waiter fails (on macOS it traps in
    /// libdispatch), so they start over, and the guards are never dropped.
    pub fn child(mut self) {
        let pending = std::mem::take(&mut self.0.pending);
        std::mem::forget(self);
        // SAFETY: the child has one thread; these statics are plain memory,
        // and nothing else refers to them.
        unsafe {
            reset(&raw const QUEUE, Mutex::new(Queue { pending, workers: 0, idle: 0 }));
            reset(&raw const QUEUE_CV, std::sync::Condvar::new());
            reset(&raw const COMPILING, std::sync::RwLock::new(()));
        }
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
fn compile_now(j: &mut codegen::Jit, id: u32) {
    let f = code::full(id);
    if !f.native.load(Relaxed).is_null() {
        return;
    }
    let t0 = std::time::Instant::now();
    let r = if config().stencil {
        stencil::compile(f)
    } else {
        let r = j.compile(f);
        if f.code.len() > 500 {
            j.trim();
        }
        r
    };
    let dt = t0.elapsed().as_nanos() as u64;
    JIT_NS.fetch_add(dt, Relaxed);
    if std::env::var_os("RVM_JIT_TIMES").is_some() {
        eprintln!("[jit] {} instrs {} us", f.code.len(), dt / 1000);
    }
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
