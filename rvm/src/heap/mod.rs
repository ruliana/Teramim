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

pub mod handshake;
#[cfg(not(any(feature = "gc-leak", feature = "heap-tree")))]
pub mod mmtk;
#[cfg(feature = "heap-tree")]
pub mod tree;
#[cfg(feature = "gc-leak")]
mod leak;

use crate::object::Value;
use std::cell::Cell;

/// Per-thread allocation state: a bump-pointer buffer (TLAB). It lives
/// inside the interpreter's per-thread struct at a fixed offset so native
/// code can inline the fast path.
#[repr(C)]
pub struct Mutator {
    /// The bump pointer: `[cursor, limit]`. Points into the backend's
    /// allocator (MMTk's `BumpPointer`) or at `local`.
    pub bp: *mut [usize; 2],
    pub local: [usize; 2],
    /// Backend-specific state (the MMTk mutator).
    pub backend: *mut u8,
    /// Bytes allocated by this thread (statistics).
    pub allocated: u64,
    /// Heap tree: the base heap of the task this thread is running.
    pub base: *mut u8,
}

impl Mutator {
    pub const fn empty() -> Mutator {
        Mutator {
            bp: std::ptr::null_mut(),
            local: [0, 0],
            backend: std::ptr::null_mut(),
            allocated: 0,
            base: std::ptr::null_mut(),
        }
    }
}

/// Larger objects always take the slow path (it picks the large-object
/// space when the collector wants one).
pub const MAX_FAST_BYTES: usize = 4096;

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
    #[cfg(feature = "alloc-stats")]
    stats::count(words);
    let m = current();
    debug_assert!(!m.is_null(), "allocation outside a VM thread");
    let m = unsafe { &mut *m };
    let bytes = words * 8;
    let bp = unsafe { &mut *m.bp };
    let new = bp[0] + bytes;
    if new <= bp[1] && bytes <= MAX_FAST_BYTES {
        let p = bp[0] as *mut u64;
        bp[0] = new;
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

/// G2, task context (section 10.2). A task is the unit that owns a heap
/// in the M5 parallel runtime. On MMTk every thread is one task whose heap
/// is the shared heap, so the context is the thread's mutator and `fork`,
/// `join` and `publish` are no-ops. Allocation already goes through the
/// current task's context (`current()`); M5 replaces these bodies, not
/// their callers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Task(*mut Mutator);

/// The calling thread's task.
#[inline(always)]
pub fn task() -> Task {
    Task(current())
}

/// Task heaps (section 10.2). The scheduler calls these around a promoted
/// fork; the heap tree gives the fork its own heap, MMTk has one heap for
/// everyone and does nothing.
///
/// `task_promote(f)`: fork object `f` of the calling task becomes
/// stealable. `task_unpromote(f)`: the calling task runs it itself after
/// all. `task_begin(f)` / `task_end(saved)`: bracket the run of a stolen
/// fork on the calling thread. `task_collapse()`: after a join.
#[cfg(feature = "heap-tree")]
pub use tree::{
    detach_next_thread, detach_pending, fiber_shared, is_published, publish, request_local_collection, task_begin, task_collapse, task_end, task_promote,
    task_unpromote,
};

#[cfg(not(feature = "heap-tree"))]
mod no_tasks {
    use crate::object::Value;
    #[inline(always)]
    pub fn task_promote(_f: Value) {}
    #[inline(always)]
    pub fn task_unpromote(_f: Value) {}
    #[inline(always)]
    pub fn task_begin(_f: Value) -> [usize; 2] {
        [0, 0]
    }
    #[inline(always)]
    pub fn task_end(_saved: [usize; 2]) {}
    /// The next thread registered is a scheduler worker.
    #[inline(always)]
    pub fn detach_next_thread() {}
    #[inline(always)]
    pub fn detach_pending() -> bool {
        false
    }
    #[inline(always)]
    pub fn fiber_shared(_f: Value) -> bool {
        false
    }
    #[inline(always)]
    pub fn task_collapse() {}
    /// Publish `x` to other tasks (the write-barrier slow path of the
    /// heap tree: pin on publish, 10.3).
    #[inline(always)]
    pub fn publish(_x: Value) {}
    #[inline(always)]
    pub fn request_local_collection() {}
    #[inline(always)]
    pub fn is_published(_v: Value) -> bool {
        false
    }
}
#[cfg(not(feature = "heap-tree"))]
pub use no_tasks::*;

/// Allocate in the non-moving, never-collected space (outside the
/// collector's spaces: literals, symbols, top-level variables, code
/// constants). The collector never traces these; the ones that can hold
/// heap references (top-level variables) are roots.
pub fn alloc_immortal_words(words: usize) -> *mut u64 {
    const CHUNK: usize = 1 << 20;
    static IMMORTAL: std::sync::Mutex<(usize, usize)> = std::sync::Mutex::new((0, 0));
    let bytes = words * 8;
    let chunk = |size: usize| -> usize {
        let layout = std::alloc::Layout::from_size_align(size, 8).unwrap();
        let p = unsafe { std::alloc::alloc(layout) };
        assert!(!p.is_null(), "out of memory");
        p as usize
    };
    let mut g = IMMORTAL.lock().unwrap();
    if g.0 + bytes > g.1 {
        if bytes > CHUNK / 4 {
            return chunk(bytes) as *mut u64;
        }
        let c = chunk(CHUNK);
        *g = (c, c + CHUNK);
    }
    let p = g.0;
    g.0 += bytes;
    p as *mut u64
}

/// Write barrier for storing `x` into payload word `i` of `obj`.
#[inline(always)]
pub fn write_barrier(obj: Value, i: usize, x: Value) {
    backend::write_barrier(obj, i, x)
}

/// Address of a byte that is nonzero when stores need the write barrier
/// (native code tests it inline).
pub fn barrier_flag() -> usize {
    backend::barrier_flag()
}

/// Process-wide heap set-up. Must run before any allocation.
pub fn init() {
    backend::init();
}

/// Set up a mutator for the calling thread. `tls` is the thread's
/// `interp::thread::Thread` (opaque here), whose roots the hooks scan.
/// `parked` and `init`: see `mmtk::bind_mutator`. The caller makes the
/// mutator current on the thread that runs it (`set_current`).
pub fn bind_mutator(m: &mut Mutator, tls: *mut u8, parked: bool, init: &mut dyn FnMut()) {
    m.bp = &mut m.local;
    backend::bind_mutator(m, tls, parked, init);
}

pub fn unbind_mutator(tls: *mut u8) {
    backend::unbind_mutator(tls);
}

/// Blocking region of a thread whose roots are published (see
/// `interp::thread::blocking`): the collector does not wait for it.
pub fn enter_native() {
    backend::enter_native();
}

pub fn leave_native() {
    backend::leave_native();
}

/// Whether collections may move objects (generational plans).
pub fn moving() -> bool {
    !cfg!(feature = "heap-tree") && unsafe { *(barrier_flag() as *const bool) }
}

/// Force a full collection at the next safepoint (`(gc)`).
pub fn request_collection() {
    backend::request_collection();
}

pub fn request_full_collection() {
    backend::request_full_collection();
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
pub fn gc_stats() -> String {
    backend::stats()
}
#[cfg(feature = "gc-leak")]
pub fn gc_stats() -> String {
    format!("{} collections", backend::collections())
}

#[cfg(not(any(feature = "gc-leak", feature = "heap-tree")))]
use mmtk as backend;
#[cfg(feature = "heap-tree")]
use tree as backend;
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
    /// Weak processing, called after the strong closure. Returns true if
    /// it kept something new alive (the collector then closes over it and
    /// calls again); when it returns false it has cleared what died.
    pub process_weak: fn(&mut dyn WeakTracer) -> bool,
    /// Visit the root slots of the task running on a thread stopped at a
    /// poll: the part of the thread's state above the task's base (a
    /// local collection of the heap tree).
    pub scan_task: fn(*mut u8, &mut dyn FnMut(*mut u64)),
    /// Visit the scheduler's own roots (promoted forks waiting in deques).
    pub scan_tasks: fn(&mut dyn FnMut(*mut u64)),
}

/// What weak processing may ask of the collector.
pub trait WeakTracer {
    /// Reached in this collection (anything outside the collected heap,
    /// immediates included, counts as live).
    fn is_live(&self, v: Value) -> bool;
    /// Keep `v` alive; returns its address after the collection.
    fn trace(&mut self, v: Value) -> Value;
    /// Whether this collection may process weak object `v` (a local
    /// collection handles only its own heap's).
    fn owns(&self, _v: Value) -> bool {
        true
    }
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
    /// Allocations by size in words (index 9 = larger), and total words.
    static BY_SIZE: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
    static WORDS: AtomicU64 = AtomicU64::new(0);
    #[inline(always)]
    pub fn count(words: usize) {
        BY_SIZE[words.min(9)].fetch_add(1, Relaxed);
        WORDS.fetch_add(words as u64, Relaxed);
    }
    pub fn report() -> String {
        let n: Vec<u64> = BY_SIZE.iter().map(|c| c.load(Relaxed)).collect();
        format!(
            "allocs {} words {} by-size(1..8,9+) {:?} slow {}",
            n.iter().sum::<u64>(),
            WORDS.load(Relaxed),
            &n[1..],
            slow_count()
        )
    }
}
