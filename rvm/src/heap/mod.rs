//! Heap interface. Kernel: allocation fast path, write barrier, roots and
//! safepoints. Only this module knows which collector is in use; the
//! collector is a build-time choice (`gc-leak` feature: never collect;
//! default: MMTk, see `mmtk.rs`).
//!
//! Rooting rule (section 4): collections happen only at safepoint polls
//! in Scheme code (`Enter` and `Loop` instructions), never inside an
//! allocation. An allocation that finds the heap full requests a
//! collection and over-commits; the mutator stops at its next poll. So
//! Rust primitives may hold `Value`s in locals across allocations without
//! handles: no collection can run while a primitive executes.

#[cfg(not(feature = "gc-leak"))]
pub mod mmtk;
#[cfg(feature = "gc-leak")]
mod leak;

use crate::object::Value;
use std::cell::Cell;

/// Per-thread allocation state: a bump-pointer buffer (TLAB). It lives
/// inside the interpreter's per-thread struct at a fixed offset so native
/// code can inline the fast path.
#[repr(C)]
pub struct Mutator {
    pub cursor: usize,
    pub limit: usize,
    /// Backend-specific state (the MMTk mutator).
    pub backend: *mut u8,
    /// Bytes allocated by this thread (statistics).
    pub allocated: u64,
}

impl Mutator {
    pub const fn empty() -> Mutator {
        Mutator {
            cursor: 0,
            limit: 0,
            backend: std::ptr::null_mut(),
            allocated: 0,
        }
    }
}

thread_local! {
    static CURRENT: Cell<*mut Mutator> = const { Cell::new(std::ptr::null_mut()) };
}

/// Make `m` the allocation context of the calling OS thread.
pub fn set_current(m: *mut Mutator) {
    CURRENT.with(|c| c.set(m));
}

#[inline(always)]
pub fn current() -> *mut Mutator {
    CURRENT.with(|c| c.get())
}

/// Allocate `words` 8-byte words (8-aligned, uninitialized).
#[inline(always)]
pub fn alloc_words(words: usize) -> *mut u64 {
    let m = current();
    debug_assert!(!m.is_null(), "allocation outside a VM thread");
    let m = unsafe { &mut *m };
    let bytes = words * 8;
    let new = m.cursor + bytes;
    if new <= m.limit {
        let p = m.cursor as *mut u64;
        m.cursor = new;
        return p;
    }
    alloc_slow(m, bytes)
}

#[inline(never)]
#[cold]
pub fn alloc_slow(m: &mut Mutator, bytes: usize) -> *mut u64 {
    #[cfg(feature = "alloc-stats")]
    stats::slow();
    backend::alloc_slow(m, bytes)
}

/// Allocate in the non-moving, never-collected space.
pub fn alloc_immortal_words(words: usize) -> *mut u64 {
    backend::alloc_immortal(words * 8)
}

/// Write barrier for storing `x` into payload word `i` of `obj`.
#[inline(always)]
pub fn write_barrier(obj: Value, i: usize, x: Value) {
    backend::write_barrier(obj, i, x)
}

/// Process-wide heap set-up. Must run before any allocation.
pub fn init() {
    backend::init();
}

/// Set up a mutator for the calling thread.
pub fn bind_mutator(m: &mut Mutator, tls: *mut u8) {
    backend::bind_mutator(m, tls);
    set_current(m);
}

/// Force a full collection at the next safepoint (`(gc)`).
pub fn request_collection() {
    backend::request_collection();
}

/// The thread `tls` is stopped at a safepoint poll: let a pending
/// collection run (blocks until it is done).
pub fn safepoint(tls: *mut u8) {
    backend::safepoint(tls);
}

pub fn collections() -> u64 {
    backend::collections()
}

#[cfg(not(feature = "gc-leak"))]
use mmtk as backend;
#[cfg(feature = "gc-leak")]
use leak as backend;

/// The roots and stack scanning the collector needs from the interpreter.
/// `interp` provides these at start-up; the heap never names it.
pub struct VmHooks {
    /// Visit every root slot of a stopped thread (its stack, dynamic stack
    /// and handles). Called with the thread's opaque pointer.
    pub scan_thread: fn(*mut u8, &mut dyn FnMut(*mut u64)),
    /// Visit process-wide roots (top-level variables, code constants).
    pub scan_globals: fn(&mut dyn FnMut(*mut u64)),
}

static HOOKS: std::sync::OnceLock<VmHooks> = std::sync::OnceLock::new();

pub fn set_hooks(h: VmHooks) {
    let _ = HOOKS.set(h);
}

pub fn hooks() -> &'static VmHooks {
    HOOKS.get().expect("heap hooks not set")
}

#[cfg(feature = "alloc-stats")]
pub mod stats {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static SLOW: AtomicU64 = AtomicU64::new(0);
    pub fn slow() {
        SLOW.fetch_add(1, Relaxed);
    }
    pub fn slow_count() -> u64 {
        SLOW.load(Relaxed)
    }
}
