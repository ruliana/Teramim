//! Heap interface. Kernel: allocation fast path, write barrier, roots and
//! safepoints. The collector is the heap tree (`tree.rs`, section 10.2):
//! per-task heaps, non-moving.
//!
//! Rooting rule (section 4): collections happen only at safepoint polls
//! in Scheme code (`Enter` and `Loop` instructions), never inside an
//! allocation. An allocation that finds the heap full requests a
//! collection and over-commits; the mutator stops at its next poll. So
//! Rust primitives may hold `Value`s in locals across allocations without
//! handles: no collection can run while a primitive executes.

pub mod handshake;
pub mod tree;

use crate::object::Value;
use std::cell::Cell;

/// Per-thread allocation state: a bump-pointer buffer (TLAB). It lives
/// inside the interpreter's per-thread struct at a fixed offset so native
/// code can inline the fast path.
#[repr(C)]
pub struct Mutator {
    /// The bump pointer: `[cursor, limit]` of the hole being filled.
    pub local: [usize; 2],
    /// Collector state of this thread.
    pub backend: *mut u8,
    /// Bytes allocated by this thread (statistics).
    pub allocated: u64,
    /// `call-with-heap-allocation-limit`: going past this many bytes
    /// allocated calls `VmHooks::over_limit` once and sets `over_limit`.
    pub limit_at: u64,
    pub over_limit: bool,
    /// This thread's allocation asked for a global collection. If that one
    /// leaves the heap at the memory limit, this thread is told, whichever
    /// thread collected: another one may hold nothing and expect nothing.
    pub asked: bool,
}

impl Mutator {
    pub const fn empty() -> Mutator {
        Mutator {
            local: [0, 0],
            backend: std::ptr::null_mut(),
            allocated: 0,
            limit_at: u64::MAX,
            over_limit: false,
            asked: false,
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

/// Can `bytes` more be allocated? Asks the kernel for them, without
/// touching them, and looks at the memory limit. For the sizes a program
/// passes in; not a reservation.
pub fn has_room(bytes: usize) -> bool {
    /// Below this a failure is the machine's, not the request's.
    const PROBE: usize = 1 << 24;
    if bytes < PROBE {
        return true;
    }
    if bytes > isize::MAX as usize / 2 || !tree::memory_room(bytes) {
        return false;
    }
    unsafe {
        let p = libc::mmap(
            std::ptr::null_mut(),
            bytes,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANON,
            -1,
            0,
        );
        p != libc::MAP_FAILED && libc::munmap(p, bytes) == 0
    }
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
    let bp = &mut m.local;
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

/// Task heaps (section 10.2). The scheduler calls these around a promoted
/// fork; the heap tree gives the fork its own heap.
///
/// `task_promote(f)`: fork object `f` of the calling task becomes
/// stealable. `task_unpromote(f)`: the calling task runs it itself after
/// all. `task_begin(f)` / `task_end(saved, done)`: bracket the run of a stolen
/// fork on the calling thread. `task_collapse()`: after a join.
pub use tree::{
    fiber_shared, is_published, note_store, publish, request_local_collection, task_begin, task_collapse, task_end, task_promote,
    task_unpromote,
};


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

/// Whether `v` was made by `alloc_immortal_words`.
pub fn is_immortal(v: Value) -> bool {
    backend::is_immortal(v)
}

/// Write barrier for storing `x` into payload word `i` of `obj`.
#[inline(always)]
pub fn write_barrier(obj: Value, i: usize, x: Value) {
    backend::write_barrier(obj, i, x)
}

/// Address of four words, `base`, `size`, `skip` and `listed` (`tree::Gate`):
/// a store of a heap object into an object at offset `o = address - base`
/// needs the write barrier when `o < size`, unless `o < skip` and byte
/// `o / 16` at `listed` is set (native code tests it inline).
pub fn barrier_gate() -> usize {
    backend::barrier_gate()
}

/// Process-wide heap set-up. Must run before any allocation.
pub fn init() {
    backend::init();
}

/// Set up a mutator for the calling thread. `tls` is the thread's
/// `interp::thread::Thread` (opaque here), whose roots the hooks scan.
/// `parked` and `init`: see `tree::bind_mutator`. The caller makes the
/// mutator current on the thread that runs it (`set_current`).
pub fn bind_mutator(m: &mut Mutator, tls: *mut u8, parked: bool, init: &mut dyn FnMut()) {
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

pub fn mutators() -> usize {
    backend::mutators()
}

/// Run `f` with the other mutators stopped (see `tree::world_stopped`).
pub fn world_stopped<T>(parked: bool, f: impl FnOnce() -> T) -> T {
    backend::world_stopped(parked, f)
}

/// `f`, a fork, inside `world_stopped` (see `Handshake::fork`).
pub fn fork(f: impl FnOnce() -> i32) -> i32 {
    backend::fork(f)
}

/// Bytes outside the heap owned by a heap object (`tree::external`).
pub fn external(bytes: usize, grow: bool) {
    backend::external(bytes, grow);
}

/// Force a full collection at the next safepoint (`(gc)`).
pub fn request_collection() {
    backend::request_collection();
}

pub fn owed_to_others() -> Option<std::time::Duration> {
    backend::owed_to_others()
}

pub fn request_full_collection() {
    backend::request_full_collection();
}

/// `gc-disable` and `gc-enable` (nested: counted).
pub fn disable() {
    backend::disable();
}

pub fn enable() {
    backend::enable();
}

/// The thread `tls` is stopped at a safepoint poll: let a pending
/// collection run (blocks until it is done).
pub fn safepoint(tls: *mut u8) {
    backend::safepoint(tls);
}

pub fn collections() -> u64 {
    backend::collections()
}

pub fn counters() -> [u64; 4] {
    backend::counters()
}

pub fn gc_stats() -> String {
    backend::stats()
}

use tree as backend;

/// The roots and stack scanning the collector needs from the interpreter.
/// `interp` provides these at start-up; the heap never names it.
pub struct VmHooks {
    /// Visit every root slot of a stopped thread (its stack, dynamic stack
    /// and handles). Called with the thread's opaque pointer.
    pub scan_thread: fn(*mut u8, &mut dyn FnMut(*mut u64)),
    /// The marking has ended: the thread's dynamic states let go of the
    /// fluids that are not live.
    pub forget_fluids: fn(*mut u8, &dyn Fn(Value) -> bool),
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
    /// The calling thread went past `Mutator::limit_at`, or the collection
    /// it asked for left the heap at the memory limit.
    pub over_limit: fn(),
}

/// What weak processing may ask of the collector.
pub trait WeakTracer {
    /// Reached in this collection (anything outside the collected heap,
    /// immediates included, counts as live).
    fn is_live(&self, v: Value) -> bool;
    /// Keep `v` alive; returns its address after the collection.
    fn trace(&mut self, v: Value) -> Value;
    /// Whether this is a collection of the whole heap (every task stopped).
    fn is_global(&self) -> bool;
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
