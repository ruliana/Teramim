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
    threshold: u32,
}

fn config() -> &'static Config {
    static C: OnceLock<Config> = OnceLock::new();
    C.get_or_init(|| {
        let enabled = std::env::var("RVM_JIT").map(|v| v != "0").unwrap_or(true);
        let threshold = std::env::var("RVM_JIT_THRESHOLD")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(1000u32)
            .max(1);
        Config { enabled, threshold }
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
    format!("{} functions, {} ms compiling", compiled(), JIT_NS.load(Relaxed) / 1_000_000)
}

static JIT: OnceLock<Mutex<codegen::Jit>> = OnceLock::new();

/// Request compilation of function `id`. By default the request goes to a
/// background compiler thread and the caller keeps interpreting; the
/// native entry is published when ready (calls and loop heads pick it
/// up). `RVM_JIT_SYNC=1` compiles on the calling thread. The compiler
/// reads only the immutable `Func` and the constants it embeds (which
/// never move), so it needs no mutator.
pub fn compile(id: u32) {
    static SYNC: OnceLock<bool> = OnceLock::new();
    if *SYNC.get_or_init(|| std::env::var_os("RVM_JIT_SYNC").is_some()) {
        if id == WARM {
            return;
        }
        return compile_now(id);
    }
    let mut q = QUEUE.lock().unwrap();
    let tx = q.get_or_insert_with(|| {
        let (tx, rx) = std::sync::mpsc::channel::<u32>();
        std::thread::Builder::new()
            .name("jit".into())
            .spawn(move || {
                while let Ok(id) = rx.recv() {
                    if id == WARM {
                        warm_now();
                    } else {
                        compile_now(id);
                    }
                }
            })
            .expect("jit thread");
        tx
    });
    let _ = tx.send(id);
}

/// The requests the compiler thread takes; the thread starts with the
/// first one.
static QUEUE: Mutex<Option<std::sync::mpsc::Sender<u32>>> = Mutex::new(None);

/// Hold the compiler still (across `fork`: the child gets it between
/// two functions).
pub fn pause() -> Option<std::sync::MutexGuard<'static, codegen::Jit>> {
    JIT.get().map(|m| m.lock().unwrap_or_else(|e| e.into_inner()))
}

/// In a forked child the compiler thread is gone: the next request
/// starts one.
pub fn after_fork() {
    *QUEUE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

const WARM: u32 = u32::MAX;

/// Warm the compiler up while the program boots: the first compilation
/// costs 10 to 50 ms (Cranelift's own cold start), and until it ends
/// the first hot function of the program stays interpreted. Short
/// parallel programs lost a tenth of their run to it.
pub fn warm() {
    if enabled() {
        compile(WARM);
    }
}

/// Compile one mid-sized boot function and throw the code away.
fn warm_now() {
    for _ in 0..200 {
        for id in 0..2048u32 {
            if let Some(f) = code::try_get(id) {
                if (100..=400).contains(&f.code.len()) {
                    let jit = JIT.get_or_init(|| Mutex::new(codegen::Jit::new()));
                    let _ = jit.lock().unwrap().compile(f);
                    return;
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// Compile function `id` and publish its entry point. Functions the JIT
/// cannot compile stay interpreted.
fn compile_now(id: u32) {
    let f = code::get(id);
    if !f.native.load(Relaxed).is_null() {
        return;
    }
    let jit = JIT.get_or_init(|| Mutex::new(codegen::Jit::new()));
    let mut j = jit.lock().unwrap();
    if !f.native.load(Relaxed).is_null() {
        return;
    }
    let t0 = std::time::Instant::now();
    let r = j.compile(f);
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
            if std::env::var("RVM_JIT_DEBUG").is_ok() {
                eprintln!("jit: function {} not compiled: {}", id, e);
            }
            // Never try again.
            f.counter.store(threshold().wrapping_add(1), Relaxed);
        }
    }
}
