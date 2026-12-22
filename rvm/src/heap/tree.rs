//! The heap tree (docs/architecture.md section 10): the collector, one heap per task, after MPL.
//!
//! Memory. One reserved address range, cut into 4 MiB chunks of 32 KiB
//! blocks of 16-byte granules. The first blocks of a chunk hold its
//! metadata: a mark bit per word (object starts), a live bit per granule
//! (what marked objects cover), a record per block (owner heap, kind) and
//! a pin bit per word. Small objects are bump-allocated into holes, runs
//! of free granules (nofl's layout: Immix's 256-byte lines kept up to 13x
//! the live bytes in use where survivors are scattered). Objects larger
//! than half a block get a run of whole blocks, or of whole chunks.
//!
//! Heaps. A heap (`HeapRec`) is a list of blocks. Heaps form a tree that
//! mirrors the task tree: a promoted fork gets a child heap, a finished
//! task's heap is merged into its parent (block lists are appended, no
//! object moves; `uf` is a union-find link from the merged record to the
//! parent, so a block finds its heap without being rewritten).
//!
//! Collection is mark-region and never moves an object.
//! - Sequential mode (one task in the process): every collection is a
//!   global one, and `PAR` is off. Collections are generational with
//!   sticky mark bits: mark bits stay between full collections, so a
//!   young collection traces from the roots and the remembered old
//!   objects only. The write barrier remembers an old object at its
//!   first store since the last collection (log bits).
//! - Parallel mode: a task collects its own leaf heap at a poll without
//!   stopping anyone (`local_collect`); roots are its stack and the
//!   heap's pinned objects. A global collection (all mutators stopped)
//!   reclaims internal heaps and dead pinned objects.
//!
//! The invariant (disentanglement): a task holds pointers only into its
//! own heap, its ancestors' heaps and pinned objects. The write barrier
//! keeps it: a store that makes an object reachable from a shallower heap
//! or from a pinned object pins everything reachable from it (pin on
//! publish, 10.3). Pinned objects are roots of local collections.
//!
//! Safepoints are `spec/Safepoint.tla`; the tree itself is
//! `spec/HeapTree.tla`.

use super::Mutator as VmMutator;
use super::handshake::Handshake;
use crate::object::{self, Scan, Value, PAIR_TAG};
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock};

// ---------------------------------------------------------------- layout

// 64 GiB, which fits the 39-bit address space of some AArch64 kernels. On
// macOS it is 1 TiB: a hint at 64 GiB is not honoured (the first 4 GiB and
// the regions after the binary are taken; it answers with another
// address), and its address space is 47 bits.
#[cfg(target_os = "macos")]
const BASE: usize = 0x100_0000_0000;
#[cfg(not(target_os = "macos"))]
const BASE: usize = 0x10_0000_0000;
const SIZE: usize = 1 << 38;
const CHUNK: usize = 1 << 22;
const BLOCK: usize = 1 << 15;
const GRANULE: usize = 16;
/// Objects above this size that fit no hole go to a fresh block (`ov`),
/// so a hole is not given up for them.
const MEDIUM: usize = 256;
const BLOCKS: usize = CHUNK / BLOCK;
const GRANULES: usize = BLOCK / GRANULE;
/// 64-bit words of live bits per block.
const LIVE_WORDS: usize = GRANULES / 64;
const META_BLOCKS: usize = 8;
const MARK_BYTES_PER_BLOCK: usize = BLOCK / 64;
const LIVE_OFF: usize = CHUNK / 64;
const BMETA_OFF: usize = LIVE_OFF + CHUNK / GRANULE / 8;
/// Pin bits, one per 8 bytes like the mark bits (a pair has no header to
/// hold one).
const PIN_OFF: usize = BMETA_OFF + BLOCKS * 32;
/// Log bits, one per 8 bytes like the mark bits: set on an object that
/// survived a collection, cleared by the first store into it after that,
/// which remembers the object (`remember`).
const LOG_OFF: usize = PIN_OFF + CHUNK / 64;
pub(super) const REGION_BASE: usize = BASE;
/// Objects above this size get their own blocks.
const LOS_MIN: usize = BLOCK / 2;
/// Payload capacity of the first chunk of a run.
const CHUNK_PAYLOAD: usize = CHUNK - META_BLOCKS * BLOCK;

const K_FREE: u8 = 0;
const K_SMALL: u8 = 1;
/// First block of a large object; `n` is its block count.
const K_LARGE: u8 = 2;
/// First block of a huge object (whole chunks); `n` is its chunk count.
const K_HUGE: u8 = 3;

#[repr(C)]
struct BlockMeta {
    owner: AtomicPtr<HeapRec>,
    kind: AtomicU8,
    /// Granules below this index are in use whatever their live bits say
    /// (the block was allocated into since its last sweep).
    next: AtomicU16,
    n: AtomicU32,
}

const _: () = assert!(std::mem::size_of::<BlockMeta>() <= 32);
const _: () = assert!(LOG_OFF + CHUNK / 64 <= META_BLOCKS * BLOCK);
// The JIT's inline stores assume these (stencils.c).
const _: () = assert!(LOG_OFF == 0x29000 && CHUNK == 1 << 22 && SIZE == 1 << 38);

#[inline(always)]
fn in_region(a: usize) -> bool {
    a.wrapping_sub(BASE) < SIZE
}

#[inline(always)]
fn chunk_of(a: usize) -> usize {
    a & !(CHUNK - 1)
}

#[inline(always)]
fn block_of(a: usize) -> usize {
    a & !(BLOCK - 1)
}

#[inline(always)]
fn meta(a: usize) -> &'static BlockMeta {
    let c = chunk_of(a);
    let i = (a - c) / BLOCK;
    unsafe { &*((c + BMETA_OFF + i * 32) as *const BlockMeta) }
}

#[inline(always)]
fn mark_cell(a: usize) -> (&'static AtomicU64, u64) {
    let c = chunk_of(a);
    let i = (a - c) / 8;
    (unsafe { &*((c + (i / 64) * 8) as *const AtomicU64) }, 1u64 << (i % 64))
}

/// The pin bit of the object at value word `a`.
#[inline(always)]
fn pin_cell(a: usize) -> (&'static AtomicU64, u64) {
    let c = chunk_of(a);
    let i = (a - c) / 8;
    (unsafe { &*((c + PIN_OFF + (i / 64) * 8) as *const AtomicU64) }, 1u64 << (i % 64))
}

#[inline(always)]
fn is_pinned(a: usize) -> bool {
    let (c, m) = pin_cell(a);
    c.load(Relaxed) & m != 0
}

fn unpin(a: usize) {
    let (c, m) = pin_cell(a);
    c.fetch_and(!m, Relaxed);
}

#[inline(always)]
fn is_marked(a: usize) -> bool {
    let (c, m) = mark_cell(a);
    c.load(Relaxed) & m != 0
}

/// Set the mark bit; true if this call set it.
#[inline(always)]
fn try_mark(a: usize) -> bool {
    let (c, m) = mark_cell(a);
    c.load(Relaxed) & m == 0 && c.fetch_or(m, Relaxed) & m == 0
}

#[inline(always)]
fn live_bits(block: usize) -> &'static [AtomicU64; LIVE_WORDS] {
    let c = chunk_of(block);
    unsafe { &*((c + LIVE_OFF + (block - c) / GRANULE / 8) as *const [AtomicU64; LIVE_WORDS]) }
}

/// Set the live bits of the granules that `[a, a + bytes)` covers (a
/// small object: inside one block).
#[inline(always)]
fn set_live(a: usize, bytes: usize) {
    let b = block_of(a);
    let lb = live_bits(b);
    let (first, last) = ((a - b) / GRANULE, (a - b + bytes - 1) / GRANULE);
    for w in first / 64..=last / 64 {
        let lo = if w == first / 64 { first % 64 } else { 0 };
        let hi = if w == last / 64 { last % 64 } else { 63 };
        let mask = (!0u64 >> (63 - hi)) & (!0u64 << lo);
        if lb[w].load(Relaxed) & mask != mask {
            lb[w].fetch_or(mask, Relaxed);
        }
    }
}

/// The first hole of `block` at or after granule `from` that holds
/// `bytes`: its granule range. Smaller holes on the way are skipped.
fn find_hole(block: usize, mut from: usize, bytes: usize) -> Option<(usize, usize)> {
    let lb = live_bits(block);
    let need = bytes.div_ceil(GRANULE);
    // The first granule at or after `i` whose live bit is `bit`.
    let seek = |i: usize, bit: bool| -> usize {
        let mut w = i / 64;
        if w >= LIVE_WORDS {
            return GRANULES;
        }
        let flip = if bit { 0 } else { !0u64 };
        let mut x = (lb[w].load(Relaxed) ^ flip) & (!0u64 << (i % 64));
        loop {
            if x != 0 {
                return w * 64 + x.trailing_zeros() as usize;
            }
            w += 1;
            if w == LIVE_WORDS {
                return GRANULES;
            }
            x = lb[w].load(Relaxed) ^ flip;
        }
    };
    loop {
        let i = seek(from, false);
        if i >= GRANULES {
            return None;
        }
        let j = seek(i + 1, true);
        if j - i >= need {
            return Some((i, j));
        }
        from = j;
    }
}

/// The metadata of a block nothing refers to yet.
fn clear_fresh_block(block: usize) {
    let c = chunk_of(block);
    unsafe { std::ptr::write_bytes((c + LOG_OFF + (block - c) / 64) as *mut u8, 0, MARK_BYTES_PER_BLOCK) };
    clear_block_marks(block);
}

/// Not the log bits: during a local collection other tasks may read
/// those of this heap's pinned objects (the sweep of the next full
/// sequential collection rewrites them; a stale one only remembers an
/// object for nothing).
fn clear_block_marks(block: usize) {
    let c = chunk_of(block);
    unsafe {
        std::ptr::write_bytes((c + (block - c) / 64) as *mut u8, 0, MARK_BYTES_PER_BLOCK);
        std::ptr::write_bytes((c + LIVE_OFF + (block - c) / GRANULE / 8) as *mut u8, 0, GRANULES / 8);
    }
}

/// Every object marked in `block` is remembered at its next store.
fn arm_block(block: usize) {
    let c = chunk_of(block);
    let at = (block - c) / 64;
    for w in 0..MARK_BYTES_PER_BLOCK / 8 {
        let mark = unsafe { &*((c + at + w * 8) as *const AtomicU64) }.load(Relaxed);
        unsafe { &*((c + LOG_OFF + at + w * 8) as *const AtomicU64) }.store(mark, Relaxed);
    }
}

// ---------------------------------------------------------------- generations

// Sticky mark bits: between full collections the mark bits stay, so an
// object that has survived one is old and a young collection neither
// traces nor frees it. It traces what the roots and the remembered old
// objects (those stored into since the last collection) reach. In
// parallel mode every global collection is full.

/// Old objects stored into since the last collection.
static REMEMBERED: Mutex<Vec<u64>> = Mutex::new(Vec::new());
/// The next global collection must be full: the first one, one asked for
/// by `(gc)`, after parallel mode (local collections clear marks), or
/// when the old generation has grown.
static FULL_NEXT: AtomicBool = AtomicBool::new(true);
/// The last full collection's allocation budget, and its live bytes
/// plus that budget: the heap size young collections keep to.
static FULL_BUDGET: AtomicUsize = AtomicUsize::new(MIN_HEAP);
static TARGET: AtomicUsize = AtomicUsize::new(0);
/// Bytes allocated since the last full collection, and the number that
/// asks for the next one: old objects that died are only found by it.
static SINCE_FULL: AtomicUsize = AtomicUsize::new(0);
static FULL_EVERY: AtomicUsize = AtomicUsize::new(0);

/// `obj` is about to be stored into (or has a stack that changed): if it
/// is old, a young collection must trace it again.
#[inline(always)]
pub fn remember(obj: Value) {
    let a = obj.0 as usize;
    if in_region(a) {
        let c = chunk_of(a);
        let i = (a - c) / 8;
        let cell = unsafe { &*((c + LOG_OFF + (i / 64) * 8) as *const AtomicU64) };
        if cell.load(Relaxed) & (1 << (i % 64)) != 0 {
            remember_slow(obj, cell, 1 << (i % 64));
        }
    }
}

#[inline(never)]
fn remember_slow(obj: Value, cell: &AtomicU64, bit: u64) {
    if cell.fetch_and(!bit, Relaxed) & bit != 0 {
        REMEMBERED.lock().unwrap().push(obj.0);
    }
}

#[inline(always)]
fn size_of(a: usize) -> usize {
    8 * (1 + (unsafe { *(a as *const u64) } >> 32) as usize)
}

// ---------------------------------------------------------------- block pool

/// Free blocks of the whole process. Chunk `i` is at `BASE + i * CHUNK`.
struct Pool {
    /// Per chunk: free-block bitmap, or `HUGE` for a chunk inside a huge
    /// object.
    chunks: Vec<u128>,
    /// Chunks that may have a free block (stale entries are skipped).
    avail: Vec<u32>,
    free_blocks: usize,
    /// Per chunk: blocks free at the end of every global collection since
    /// `since` and not taken (`decommit`), and blocks whose pages were
    /// given back.
    idle: Vec<u128>,
    gone: Vec<u128>,
    since: u64,
}

const HUGE: u128 = 1;
const ALL_FREE: u128 = !0u128 << META_BLOCKS;

static POOL: Mutex<Pool> =
    Mutex::new(Pool { chunks: Vec::new(), avail: Vec::new(), free_blocks: 0, idle: Vec::new(), gone: Vec::new(), since: 0 });
/// Blocks handed out and not returned.
static USED_BLOCKS: AtomicUsize = AtomicUsize::new(0);

impl Pool {
    fn grow(&mut self, n: usize) -> usize {
        let i = self.chunks.len();
        assert!((i + n) * CHUNK <= SIZE, "out of memory: heap address range exhausted");
        for _ in 0..n {
            self.chunks.push(ALL_FREE);
            self.idle.push(0);
            // Never touched: nothing to give back.
            self.gone.push(ALL_FREE);
        }
        self.free_blocks += n * (BLOCKS - META_BLOCKS);
        i
    }

    fn take(&mut self, ci: usize, first: usize, n: usize) -> usize {
        let mask = if n == 128 { !0u128 } else { ((1u128 << n) - 1) << first };
        debug_assert!(self.chunks[ci] & mask == mask);
        self.chunks[ci] &= !mask;
        self.idle[ci] &= !mask;
        self.gone[ci] &= !mask;
        self.free_blocks -= n;
        USED_BLOCKS.fetch_add(n, Relaxed);
        BASE + ci * CHUNK + first * BLOCK
    }

    /// One block.
    fn block(&mut self) -> usize {
        while let Some(&ci) = self.avail.last() {
            let f = self.chunks[ci as usize];
            if f == HUGE || f == 0 {
                self.avail.pop();
                continue;
            }
            return self.take(ci as usize, f.trailing_zeros() as usize, 1);
        }
        let ci = self.grow(1);
        self.avail.push(ci as u32);
        self.take(ci, META_BLOCKS, 1)
    }

    /// `n` contiguous blocks within one chunk.
    fn run(&mut self, n: usize) -> usize {
        debug_assert!(n <= BLOCKS - META_BLOCKS);
        let want = (1u128 << n) - 1;
        for ci in 0..self.chunks.len() {
            let f = self.chunks[ci];
            if f == HUGE || (f.count_ones() as usize) < n {
                continue;
            }
            // Positions where n consecutive bits are set.
            let mut m = f;
            for s in 1..n {
                m &= f >> s;
                if m == 0 {
                    break;
                }
            }
            if m != 0 {
                let first = m.trailing_zeros() as usize;
                debug_assert!(f >> first & want == want);
                return self.take(ci, first, n);
            }
        }
        let ci = self.grow(1);
        self.avail.push(ci as u32);
        self.take(ci, META_BLOCKS, n)
    }

    /// `n` contiguous, wholly free chunks; the first keeps its metadata.
    fn huge(&mut self, n: usize) -> usize {
        let mut start = None;
        let mut run = 0;
        for ci in 0..self.chunks.len() {
            if self.chunks[ci] == ALL_FREE {
                run += 1;
                if run == n {
                    start = Some(ci + 1 - n);
                    break;
                }
            } else {
                run = 0;
            }
        }
        let ci = match start {
            Some(ci) => ci,
            None => {
                // Extend a free tail if there is one.
                let tail = self.chunks.iter().rev().take_while(|&&f| f == ALL_FREE).count();
                let have = tail.min(n);
                let at = self.chunks.len() - have;
                self.grow(n - have);
                at
            }
        };
        for k in ci..ci + n {
            self.chunks[k] = HUGE;
            self.idle[k] = 0;
            self.gone[k] = 0;
        }
        self.free_blocks -= n * (BLOCKS - META_BLOCKS);
        USED_BLOCKS.fetch_add(n * (BLOCKS - META_BLOCKS), Relaxed);
        BASE + ci * CHUNK + META_BLOCKS * BLOCK
    }

    fn free(&mut self, block: usize, n: usize) {
        let ci = (block - BASE) / CHUNK;
        let first = (block - chunk_of(block)) / BLOCK;
        for k in 0..n {
            meta(block + k * BLOCK).kind.store(K_FREE, Relaxed);
        }
        self.chunks[ci] |= ((1u128 << n) - 1) << first;
        self.free_blocks += n;
        USED_BLOCKS.fetch_sub(n, Relaxed);
        self.avail.push(ci as u32);
    }

    fn free_huge(&mut self, addr: usize, n: usize) {
        let ci = (chunk_of(addr) - BASE) / CHUNK;
        // The payload covered the later chunks' metadata areas: they
        // must read as zero again. Only they are cleared; the pages stay
        // (giving them back made the next large object fault every page
        // in again, 30% of array1).
        for k in ci..ci + n {
            unsafe { std::ptr::write_bytes((BASE + k * CHUNK) as *mut u8, 0, META_BLOCKS * BLOCK) };
        }
        for k in ci..ci + n {
            self.chunks[k] = ALL_FREE;
            self.avail.push(k as u32);
        }
        self.free_blocks += n * (BLOCKS - META_BLOCKS);
        USED_BLOCKS.fetch_sub(n * (BLOCKS - META_BLOCKS), Relaxed);
    }

    /// At the end of a global collection (at `now` ns): give back the
    /// pages of blocks that stayed free for `IDLE_NS`, beyond the `keep`
    /// free blocks the next cycle may fill. A delay of one cycle made a
    /// program that frees and refills blocks in a changing order fault
    /// pages in at every cycle (browse: 25 times as many faults, 15%
    /// slower); a program that refills the same blocks, every cycle
    /// (array1 lost 30% that way). Without `keep` a growing heap would.
    fn decommit(&mut self, keep: usize, now: u64) {
        if now.saturating_sub(self.since) < IDLE_NS {
            for ci in 0..self.chunks.len() {
                self.idle[ci] &= self.chunks[ci];
            }
            return;
        }
        self.since = now;
        let committed: usize = (0..self.chunks.len())
            .filter(|&ci| self.chunks[ci] != HUGE)
            .map(|ci| (self.chunks[ci] & !self.gone[ci]).count_ones() as usize)
            .sum();
        let mut excess = committed.saturating_sub(keep);
        for ci in (0..self.chunks.len()).rev() {
            let f = self.chunks[ci];
            if f == HUGE {
                continue;
            }
            let mut d = f & self.idle[ci] & !self.gone[ci];
            self.idle[ci] = f;
            while d != 0 && excess > 0 {
                let first = d.trailing_zeros();
                let n = (!(d >> first)).trailing_zeros().min(excess as u32);
                let run = ((1u128 << n) - 1) << first;
                let addr = BASE + ci * CHUNK + first as usize * BLOCK;
                unsafe { libc::madvise(addr as *mut libc::c_void, n as usize * BLOCK, GIVE_BACK) };
                self.gone[ci] |= run;
                d &= !run;
                excess -= n as usize;
            }
        }
    }
}

/// How long a free block stays untouched before its pages go back.
const IDLE_NS: u64 = 1_000_000_000;

/// Free the pages and drop their contents (on macOS only `MADV_FREE`
/// frees).
#[cfg(target_os = "linux")]
const GIVE_BACK: libc::c_int = libc::MADV_DONTNEED;
#[cfg(not(target_os = "linux"))]
const GIVE_BACK: libc::c_int = libc::MADV_FREE;

// ---------------------------------------------------------------- heaps

/// Owner-only allocation state of a heap.
#[derive(Clone, Copy)]
struct Alloc {
    /// The active hole (saved from the mutator's bump pointer while the
    /// heap's task is not running).
    bp: [usize; 2],
    /// Block being filled hole by hole, and the next granule to look at.
    cur: usize,
    next: usize,
    /// Fresh block for objects above `MEDIUM` that fit no hole.
    ov: [usize; 2],
    /// Bytes of holes taken and not yet accounted: holes can be one
    /// granule, and accounting is three atomic adds.
    owed: usize,
}

const NO_ALLOC: Alloc = Alloc { bp: [0, 0], cur: 0, next: 0, ov: [0, 0], owed: 0 };
/// Hole bytes accounted at once.
const OWED_MAX: usize = 4096;

#[derive(Default)]
struct Inner {
    /// Every block of the heap (first blocks of large objects included).
    blocks: Vec<usize>,
    /// Blocks with free granules that no hole search is in.
    avail: Vec<usize>,
    /// Pinned objects in this heap: roots of its local collections.
    pinned: Vec<u64>,
}

pub struct HeapRec {
    /// Merged into this heap (null: this record is a heap).
    uf: AtomicPtr<HeapRec>,
    parent: AtomicPtr<HeapRec>,
    depth: AtomicU32,
    /// Child heaps not yet merged, plus promoted forks whose heap has not
    /// been created yet. Zero: a leaf, which its task may collect.
    children: AtomicUsize,
    /// The task that owns this heap, named by its base heap (the heap it
    /// started in; a base names itself). Set at creation and never
    /// changed. Only the owner's thread touches `alloc`, and a task folds
    /// or merges its way into a parent only if it owns that parent.
    owner: *mut HeapRec,
    inner: Mutex<Inner>,
    alloc: UnsafeCell<Alloc>,
    /// Bytes handed to the allocator since the last collection of this
    /// heap, and the amount that triggers the next local one.
    since_gc: AtomicUsize,
    budget: AtomicUsize,
}

unsafe impl Sync for HeapRec {}
unsafe impl Send for HeapRec {}

/// Every heap record (merged ones until the next global collection).
static HEAPS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// Heaps below a root (depth > 0) that are not merged yet. Nonzero is
/// parallel mode.
static TASK_HEAPS: AtomicUsize = AtomicUsize::new(0);
/// Parallel mode: stores take the barrier (native code tests this byte).
static PAR: AtomicBool = AtomicBool::new(false);

/// Local budget floor: small, so a task collects its own garbage before
/// it ends and merges it into a heap only a global collection reaches.
const LOCAL_MIN: usize = 1 << 20;

/// A heap with no parent is a global heap (depth 0): every thread starts
/// in one of its own (the main thread's is `ROOT`). Global heaps are collected only globally and hold no pins; objects in
/// them are shared between their threads freely. Depth orders the heaps
/// of one chain, and every chain ends in a global heap.
///
/// `owner`: the task the heap belongs to (null: a new task, whose base
/// this heap is).
/// The main thread's heap: the first global heap. The heap of a thread
/// that exits merges into it.
static ROOT: AtomicPtr<HeapRec> = AtomicPtr::new(std::ptr::null_mut());

fn new_heap(parent: *mut HeapRec, owner: *mut HeapRec) -> *mut HeapRec {
    let depth = if parent.is_null() { 0 } else { unsafe { (*parent).depth.load(Relaxed) + 1 } };
    let h = Box::into_raw(Box::new(HeapRec {
        uf: AtomicPtr::new(std::ptr::null_mut()),
        parent: AtomicPtr::new(parent),
        depth: AtomicU32::new(depth),
        children: AtomicUsize::new(0),
        owner,
        inner: Mutex::new(Inner::default()),
        alloc: UnsafeCell::new(NO_ALLOC),
        since_gc: AtomicUsize::new(0),
        budget: AtomicUsize::new(LOCAL_MIN),
    }));
    if owner.is_null() {
        unsafe { (*h).owner = h };
    }
    HEAPS.lock().unwrap().push(h as usize);
    if !parent.is_null() {
        TASK_HEAPS.fetch_add(1, SeqCst);
        PAR.store(true, SeqCst);
    }
    h
}

/// The heap a record stands for.
#[inline]
fn find(mut h: *mut HeapRec) -> *mut HeapRec {
    loop {
        let up = unsafe { (*h).uf.load(Relaxed) };
        if up.is_null() {
            return h;
        }
        h = up;
    }
}

/// Lock the heap `h` stands for (it cannot be merged while locked).
fn lock_heap(h: *mut HeapRec) -> (&'static HeapRec, std::sync::MutexGuard<'static, Inner>) {
    loop {
        let r: &'static HeapRec = unsafe { &*find(h) };
        let g = r.inner.lock().unwrap();
        if r.uf.load(SeqCst).is_null() {
            return (r, g);
        }
    }
}

/// Add `d` to the child count of the heap `h` stands for.
fn add_children(h: *mut HeapRec, d: isize) {
    let (r, _g) = lock_heap(h);
    if d >= 0 { r.children.fetch_add(d as usize, SeqCst) } else { r.children.fetch_sub((-d) as usize, SeqCst) };
}

/// The heap that owns the object at `a` (in the region).
#[inline]
fn owner(a: usize) -> *mut HeapRec {
    let m = meta(a);
    let o = m.owner.load(Relaxed);
    let r = find(o);
    if r != o {
        m.owner.store(r, Relaxed);
    }
    r
}

#[inline(always)]
fn heap_of(m: &VmMutator) -> &'static HeapRec {
    unsafe { &*(m.backend as *const HeapRec) }
}

fn alloc_of(h: &HeapRec) -> &mut Alloc {
    unsafe { &mut *h.alloc.get() }
}

/// Granules `[0, next)` of `block` are in use: record it so a later
/// hole search starts there.
fn retire(inner: &mut Inner, block: usize, next: usize) {
    if block != 0 && next < GRANULES {
        meta(block).next.store(next as u16, Relaxed);
        inner.avail.push(block);
    }
}

/// Give up the heap's allocation areas (their free parts go back to the
/// heap's list). The mutator's bump pointer must be saved in `a.bp`.
fn retire_all(m: &mut VmMutator, h: &HeapRec) {
    let a = alloc_of(h);
    let mut g = h.inner.lock().unwrap();
    if a.cur != 0 {
        // The rest of the active hole is free; holes before it were
        // taken or too small, so the search goes on from there.
        let used = if a.bp[1] > a.bp[0] { (a.bp[0] - a.cur).div_ceil(GRANULE) } else { a.next };
        retire(&mut g, a.cur, used);
    }
    if a.ov[1] > a.ov[0] {
        let b = block_of(a.ov[0].min(a.ov[1] - 1));
        retire(&mut g, b, (a.ov[0] - b).div_ceil(GRANULE));
    }
    drop(g);
    let owed = a.owed;
    *a = NO_ALLOC;
    if owed > 0 {
        account(m, h, owed);
    }
}

// ---------------------------------------------------------------- allocation

fn poll_flag(tp: usize) -> &'static AtomicU32 {
    unsafe { &*(tp as *const AtomicU32) }
}

/// The thread that owns mutator `m` (`heap::Mutator` is at offset 8 of
/// `interp::thread::Thread`).
fn thread_of(m: &VmMutator) -> usize {
    m as *const VmMutator as usize - 8
}

fn vm_mutator(tp: usize) -> &'static mut VmMutator {
    unsafe { &mut *((tp + 8) as *mut VmMutator) }
}

/// Bytes handed out since the last global collection, and the limit.
static SINCE_GLOBAL: AtomicUsize = AtomicUsize::new(0);
/// Bytes handed out since the process started.
static TOTAL_ALLOCATED: AtomicU64 = AtomicU64::new(0);
/// Bytes found live by the last global collection.
static LAST_LIVE: AtomicUsize = AtomicUsize::new(0);
static GLOBAL_BUDGET: AtomicUsize = AtomicUsize::new(MIN_HEAP);
/// Below 8 MiB the fixed cost of a collection shows (deriv, diviter:
/// +25% at 4 MiB); above it only RSS grows.
const MIN_HEAP: usize = 8 << 20;

/// Bytes outside the GC heap that heap objects own (malloc'd buffers
/// and compiled regexes, freed by finalizers), allocated since the last
/// global collection, and the external bytes that ask for the next one.
static EXTERNAL: AtomicUsize = AtomicUsize::new(0);
static EXTERNAL_SINCE: AtomicUsize = AtomicUsize::new(0);
static EXTERNAL_BUDGET: AtomicUsize = AtomicUsize::new(MIN_HEAP);
/// External bytes above which the next collection is full.
static EXTERNAL_TARGET: AtomicUsize = AtomicUsize::new(MIN_HEAP);

/// `bytes` outside the GC heap now owned by a heap object (`grow`), or
/// given back by its finalizer. A collection is asked for when external
/// allocation since the last one passes the external budget: the
/// collector cannot see these bytes, and only a collection frees them.
pub fn external(bytes: usize, grow: bool) {
    if !grow {
        EXTERNAL.fetch_sub(bytes, Relaxed);
        return;
    }
    EXTERNAL.fetch_add(bytes, Relaxed);
    if EXTERNAL_SINCE.fetch_add(bytes, Relaxed) + bytes > EXTERNAL_BUDGET.load(Relaxed) {
        EXTERNAL_SINCE.store(0, Relaxed);
        request_collection();
    }
}

/// Account `bytes` of fresh allocation area; ask for a collection at the
/// next poll when a budget is spent (never collect here: section 4).
fn account(m: &mut VmMutator, h: &HeapRec, bytes: usize) {
    m.allocated += bytes as u64;
    if m.allocated > m.limit_at {
        m.limit_at = u64::MAX;
        m.over_limit = true;
        (super::hooks().over_limit)();
    }
    TOTAL_ALLOCATED.fetch_add(bytes as u64, Relaxed);
    let g = SINCE_GLOBAL.fetch_add(bytes, Relaxed) + bytes;
    let l = h.since_gc.fetch_add(bytes, Relaxed) + bytes;
    let par = PAR.load(Relaxed);
    // Every heap allocating at the same time as the first gets 2 MiB more
    // before a global collection: task heaps and the heaps of the other
    // threads.
    let extra = TASK_HEAPS.load(Relaxed) + NTHREADS.load(Relaxed).saturating_sub(1);
    let limit = GLOBAL_BUDGET.load(Relaxed) + extra * LOCAL_MIN * 2;
    if g > limit {
        if !GLOBAL_REQ.swap(true, Relaxed) {
            poll_flag(thread_of(m)).store(1, Relaxed);
        }
    } else if par && l > h.budget.load(Relaxed) {
        poll_flag(thread_of(m)).store(1, Relaxed);
    }
}

fn fresh_block(h: &HeapRec) -> usize {
    let b = POOL.lock().unwrap().block();
    let m = meta(b);
    m.owner.store(h as *const HeapRec as *mut HeapRec, Relaxed);
    m.kind.store(K_SMALL, Relaxed);
    m.next.store(0, Relaxed);
    clear_fresh_block(b);
    h.inner.lock().unwrap().blocks.push(b);
    b
}

pub fn alloc_slow(m: &mut VmMutator, bytes: usize) -> *mut u64 {
    let h = heap_of(m);
    if bytes > LOS_MIN {
        return alloc_large(m, h, bytes);
    }
    let a = alloc_of(h);
    // A medium object that does not fit the hole goes to a fresh block,
    // so the hole is not wasted.
    if bytes > MEDIUM {
        let bp = &mut m.local;
        if bp[0] + bytes <= bp[1] {
            let p = bp[0];
            bp[0] += bytes;
            return p as *mut u64;
        }
        if a.ov[0] + bytes > a.ov[1] {
            if a.ov[1] > a.ov[0] {
                let b = block_of(a.ov[0]);
                retire(&mut h.inner.lock().unwrap(), b, (a.ov[0] - b).div_ceil(GRANULE));
            }
            let b = fresh_block(h);
            a.ov = [b, b + BLOCK];
            account(m, h, BLOCK);
        }
        let p = a.ov[0];
        a.ov[0] += bytes;
        return p as *mut u64;
    }
    loop {
        if a.cur != 0 {
            if let Some((i, j)) = find_hole(a.cur, a.next, bytes) {
                a.next = j;
                let start = a.cur + i * GRANULE;
                m.local = [start + bytes, a.cur + j * GRANULE];
                a.owed += (j - i) * GRANULE;
                if a.owed >= OWED_MAX {
                    let owed = std::mem::take(&mut a.owed);
                    account(m, h, owed);
                }
                return start as *mut u64;
            }
        }
        let next = h.inner.lock().unwrap().avail.pop();
        match next {
            Some(b) => {
                a.cur = b;
                a.next = meta(b).next.load(Relaxed) as usize;
            }
            None => {
                a.cur = fresh_block(h);
                a.next = 0;
            }
        }
    }
}

fn alloc_large(m: &mut VmMutator, h: &HeapRec, bytes: usize) -> *mut u64 {
    let (a, kind, n, charged) = if bytes <= CHUNK_PAYLOAD {
        let n = bytes.div_ceil(BLOCK);
        (POOL.lock().unwrap().run(n), K_LARGE, n, n * BLOCK)
    } else {
        let n = (bytes + META_BLOCKS * BLOCK).div_ceil(CHUNK);
        (POOL.lock().unwrap().huge(n), K_HUGE, n, n * CHUNK)
    };
    let bm = meta(a);
    bm.owner.store(h as *const HeapRec as *mut HeapRec, Relaxed);
    bm.kind.store(kind, Relaxed);
    bm.n.store(n as u32, Relaxed);
    clear_fresh_block(a);
    h.inner.lock().unwrap().blocks.push(a);
    account(m, h, charged);
    a as *mut u64
}

// ---------------------------------------------------------------- mutators

static THREADS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// `THREADS.len()`, read without the lock.
static NTHREADS: AtomicUsize = AtomicUsize::new(0);
static HS: OnceLock<Handshake> = OnceLock::new();

fn hs() -> &'static Handshake {
    HS.get_or_init(Handshake::new)
}

pub fn init() {
    let p = unsafe {
        libc::mmap(
            BASE as *mut libc::c_void,
            SIZE,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
            -1,
            0,
        )
    };
    // The address is a hint the kernel honours when the range is free
    // (MAP_FIXED_NOREPLACE does not exist on macOS); anywhere else is an error.
    assert!(p as usize == BASE, "cannot reserve the heap address range");
}

/// Use `h` as the allocation heap of `m` (whose current heap's state has
/// been saved).
fn install(m: &mut VmMutator, h: *mut HeapRec) {
    m.backend = h as *mut u8;
    m.local = alloc_of(unsafe { &*h }).bp;
}

/// Continue the running task in `p`, a heap it owns (after merging its
/// current heap into `p`).
fn continue_in(m: &mut VmMutator, p: *mut HeapRec) {
    assert!(std::ptr::eq(unsafe { (*p).owner }, heap_of(m).owner), "a task took over another task's heap");
    install(m, p);
}

/// Save the bump pointer of `m` into its heap's allocation state.
fn save(m: &mut VmMutator) -> &'static HeapRec {
    let h = heap_of(m);
    alloc_of(h).bp = m.local;
    m.local = [0, 0];
    h
}

/// The current heap of `m` gets children: its task continues in a fresh
/// child. (The task that runs in a heap is the only one that splits it.)
fn split(m: &mut VmMutator) {
    FULL_NEXT.store(true, SeqCst);
    let h = save(m);
    retire_all(m, h);
    add_children(h as *const HeapRec as *mut HeapRec, 1);
    let c = new_heap(h as *const HeapRec as *mut HeapRec, h.owner);
    install(m, c);
}

/// Merge finished heap `c` into its parent. The caller owns `c` and has
/// saved and retired its allocation state. `done` runs once `c`'s blocks
/// are the parent's and before the parent's child count drops: the
/// parent's task cannot collect it (or see it as a leaf) before `done`.
fn merge(c: &HeapRec, done: &mut dyn FnMut()) -> *mut HeapRec {
    let pr = {
        let mut ci = c.inner.lock().unwrap();
        let (pr, mut pi) = lock_heap(c.parent.load(Relaxed));
        pi.blocks.append(&mut ci.blocks);
        pi.avail.append(&mut ci.avail);
        if pr.depth.load(Relaxed) == 0 {
            // Global heaps hold no pins (see `pin`): what lands in one is
            // only collected globally, and a store of a local object into
            // it pins by depth.
            unpin_all(&mut ci.pinned);
        } else {
            pi.pinned.append(&mut ci.pinned);
        }
        pr.since_gc.fetch_add(c.since_gc.load(Relaxed), Relaxed);
        done();
        // Children of `c` that are still running become children of `p`
        // (their depth stays one too deep, which keeps depths increasing
        // along every chain: all the barrier needs).
        pr.children.fetch_add(c.children.load(SeqCst), SeqCst);
        pr.children.fetch_sub(1, SeqCst);
        c.uf.store(pr as *const HeapRec as *mut HeapRec, SeqCst);
        pr
    };
    let p = pr as *const HeapRec as *mut HeapRec;
    // (A finished thread's global heap joining the main one was never a
    // task heap.)
    if c.depth.load(Relaxed) > 0 && TASK_HEAPS.fetch_sub(1, SeqCst) == 1 {
        PAR.store(false, SeqCst);
    }
    p
}

fn unpin_all(pinned: &mut Vec<u64>) {
    for &o in pinned.iter() {
        unpin(o as usize);
    }
    pinned.clear();
}

/// While the current heap is its parent's only child and the parent is
/// the task's own, fold it into the parent: the task continues there.
/// (The parent of a task's base heap belongs to the task that made the
/// fork, even when the base is its only child: P15.)
fn collapse(m: &mut VmMutator) {
    loop {
        let h = heap_of(m);
        let p = h.parent.load(Relaxed);
        if p.is_null() || h.children.load(SeqCst) != 0 {
            return;
        }
        let p = find(p);
        if !std::ptr::eq(unsafe { (*p).owner }, h.owner) || unsafe { (*p).children.load(SeqCst) } != 1 {
            return;
        }
        save(m);
        retire_all(m, h);
        let p = merge(h, &mut || {});
        continue_in(m, p);
    }
}

/// Register thread `tls`. Every thread starts in a global heap of its own
/// (architecture 10.1: a raw thread is the root of its own task tree);
/// what its spawner hands it is published (`threads::spawn`).
pub fn bind_mutator(m: &mut VmMutator, tls: *mut u8, parked: bool, init: &mut dyn FnMut()) {
    let h = new_heap(std::ptr::null_mut(), std::ptr::null_mut());
    let _ = ROOT.compare_exchange(std::ptr::null_mut(), h, SeqCst, SeqCst);
    m.backend = h as *mut u8;
    hs().register(parked, || {
        init();
        THREADS.lock().unwrap().push(tls as usize);
        NTHREADS.fetch_add(1, Relaxed);
    });
}

pub fn unbind_mutator(tls: *mut u8) {
    let m = vm_mutator(tls as usize);
    hs().unregister(|| {
        THREADS.lock().unwrap().retain(|&t| t != tls as usize);
        NTHREADS.fetch_sub(1, Relaxed);
        // The thread's global heap (what it shared lives on) joins the
        // main one, so heaps of finished threads do not pile up.
        let base = heap_of(m).owner;
        let root = ROOT.load(SeqCst);
        if base != root {
            add_children(root, 1);
            unsafe { (*base).parent.store(root, SeqCst) };
        }
        finish_task(m, &mut || {});
        save(m);
        m.backend = std::ptr::null_mut();
    });
}

/// Under the seeded scheduler (`RVM_SCHED_SEED`): a point between two
/// steps that other threads can see apart. Sleeps at random, so a test
/// run with many seeds lets another thread in.
fn race_point() {
    static SEED: OnceLock<Option<u64>> = OnceLock::new();
    thread_local! {
        static RNG: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    let Some(seed) = *SEED.get_or_init(|| std::env::var("RVM_SCHED_SEED").ok().and_then(|s| s.parse().ok())) else {
        return;
    };
    let r = RNG.with(|c| {
        // xorshift64*; the thread's first draw mixes in its address.
        let mut x = c.get();
        if x == 0 {
            x = seed ^ (c as *const _ as u64) | 1;
        }
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        c.set(x);
        x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32
    });
    if r % 2 == 0 {
        std::thread::sleep(std::time::Duration::from_micros(r % 400));
    }
}

/// The task `m` runs is over: merge its heaps, from
/// the current one up to the base, into the base's parent; `done` runs
/// inside the merge of the base (see `merge`). A base that has no parent
/// (a thread's root heap) stays.
fn finish_task(m: &mut VmMutator, done: &mut dyn FnMut()) {
    loop {
        let h = heap_of(m);
        if h.parent.load(Relaxed).is_null() {
            return;
        }
        save(m);
        retire_all(m, h);
        // The base heap's parent belongs to the task that made the fork.
        let is_base = std::ptr::eq(h, h.owner);
        let mut nothing = || {};
        let p = merge(h, if is_base { &mut *done } else { &mut nothing });
        if is_base {
            // `p` belongs to the task that made the fork, which may be
            // allocating in it now: never read or write its allocation
            // state from here. `m` keeps the merged record (its state is
            // empty) until the caller installs another heap.
            race_point();
            return;
        }
        continue_in(m, p);
        race_point();
    }
}

pub fn enter_native() {
    hs().enter_native();
}

pub fn leave_native() {
    hs().leave_native();
}

pub fn barrier_flag() -> usize {
    &PAR as *const AtomicBool as usize
}

// ---------------------------------------------------------------- tasks

/// A promoted fork `f` (an object of the promoting task): the heap that
/// holds `f` will be the parent of the fork's heap, so it becomes
/// internal now. Called by the task that made `f`.
pub fn task_promote(f: Value) {
    let m = unsafe { &mut *super::current() };
    let fa = f.0 as usize;
    let p = if in_region(fa) { owner(fa) } else { find_root(heap_of(m)) };
    if std::ptr::eq(p, heap_of(m)) {
        split(m);
    }
    add_children(p, 1);
}

fn find_root(h: &HeapRec) -> *mut HeapRec {
    let mut h = h as *const HeapRec as *mut HeapRec;
    loop {
        let p = unsafe { (*h).parent.load(Relaxed) };
        if p.is_null() {
            return h;
        }
        h = find(p);
    }
}

fn parent_for(m: &VmMutator, f: Value) -> *mut HeapRec {
    let fa = f.0 as usize;
    if in_region(fa) { owner(fa) } else { find_root(heap_of(m)) }
}

/// The promoting task runs `f` itself after all: release the reservation
/// `task_promote` made.
pub fn task_unpromote(f: Value) {
    let m = unsafe { &mut *super::current() };
    let p = parent_for(m, f);
    add_children(p, -1);
    collapse(m);
}

/// Start running promoted fork `f` on the calling thread: allocate in a
/// new child of the heap that holds `f`. Returns the suspended task's
/// heap, for `task_end` (the second word is 0; tasks.rs marks its own
/// entries with `usize::MAX` there).
pub fn task_begin(f: Value) -> [usize; 2] {
    let m = unsafe { &mut *super::current() };
    let p = parent_for(m, f);
    let saved = [save(m) as *const HeapRec as usize, 0];
    install(m, new_heap(p, std::ptr::null_mut()));
    saved
}

/// The task started by `task_begin` is done: merge its heap into its
/// parent and resume the suspended task. `done` (marking the fork done)
/// runs inside the last merge, so a joiner never sees the fork done while
/// its heap is still separate, and the maker's task cannot collect the
/// fork's heap before it is marked.
pub fn task_end(saved: [usize; 2], done: &mut dyn FnMut()) {
    let m = unsafe { &mut *super::current() };
    finish_task(m, done);
    save(m);
    install(m, saved[0] as *mut HeapRec);
}

/// Fold the calling task's heap into its parent if it is the only child
/// left (after a join).
pub fn task_collapse() {
    let m = super::current();
    if !m.is_null() && PAR.load(Relaxed) {
        collapse(unsafe { &mut *m });
    }
}

// ---------------------------------------------------------------- barrier

// Pinned (`is_pinned`): reachable from outside its heap's subtree (10.3).
// Set once, cleared when its heap merges into a global heap or the object
// dies (a global collection unpins the dead before it sweeps), so the pin
// bits of a free block are zero and a fresh block needs no clearing
// (clearing them faulted in 64 KiB of side table per chunk: browse 10%).

static PINS: AtomicU64 = AtomicU64::new(0);

#[inline(always)]
pub fn write_barrier(obj: Value, _i: usize, x: Value) {
    remember(obj);
    if PAR.load(Relaxed) && x.is_heap() {
        barrier_slow(obj, x);
    }
}

#[inline(never)]
fn barrier_slow(obj: Value, x: Value) {
    let xa = x.0 as usize;
    if !in_region(xa) {
        return;
    }
    if is_pinned(xa) {
        return;
    }
    if pin_all() {
        return pin(x, 0);
    }
    let oa = obj.0 as usize;
    let mut above = 0;
    if in_region(oa) {
        if !is_pinned(oa) {
            if block_of(oa) == block_of(xa) {
                return;
            }
            // Both are on the storing task's chain of heaps (anything
            // else it can hold is pinned), where depth orders ancestors.
            let (ho, hx) = (owner(oa), owner(xa));
            // A global `obj` (depth 0) may be held by any thread: a
            // local `x` stored there is pinned, a global one needs none.
            let d = unsafe { (*ho).depth.load(Relaxed) };
            if ho == hx || unsafe { (*hx).depth.load(Relaxed) } <= d {
                return;
            }
            above = d as i64;
        }
    }
    // `obj` is immortal (a top-level variable), pinned, or in a shallower
    // heap than `x`: other tasks can reach `x` from now on. Objects in
    // global heaps (depth 0) are never pinned (see `pin`, HeapTree.tla).
    pin(x, above);
}

/// `RVM_PIN_ALL` (property P14): in parallel mode every store publishes.
fn pin_all() -> bool {
    static P: OnceLock<bool> = OnceLock::new();
    *P.get_or_init(|| std::env::var_os("RVM_PIN_ALL").is_some())
}

/// Publish `x` to every task (as a store into a pinned object would):
/// nothing to do while no task heap exists.
pub fn publish(x: Value) {
    if PAR.load(Relaxed) {
        pin(x, 0);
    }
}

/// Whether a fiber object must publish what its stack holds when it
/// suspends: task heaps exist, and the fiber is not private to the heap
/// the calling thread allocates in (another task may resume it, and a
/// local collection of this heap would not see its stack).
pub fn fiber_shared(f: Value) -> bool {
    if !PAR.load(Relaxed) {
        return false;
    }
    let m = super::current();
    is_pinned(f.0 as usize)
        || m.is_null()
        || !in_region(f.0 as usize)
        || find(owner(f.0 as usize)) != heap_of(unsafe { &*m }) as *const HeapRec as *mut HeapRec
}

/// Whether other tasks may hold `v` (it is pinned).
pub fn is_published(v: Value) -> bool {
    v.is_heap() && in_region(v.0 as usize) && is_pinned(v.0 as usize)
}

/// Publish `x`: pin it and everything in the heap reachable from it.
/// Pin `x` and what it reaches in heaps deeper than depth `above` (0:
/// every local heap). `x` became reachable from an object at that depth
/// (or, with 0, from one any task may hold). Objects at that depth or
/// shallower need no pin: every task that can now reach them through `x`
/// has its heap below theirs, so its own stores into them pin by depth,
/// and such a heap is only collected locally once the heaps below it
/// have merged into it, when the pinned `x` is one of its roots.
pub fn pin(x: Value, above: i64) {
    if !x.is_heap() || !in_region(x.0 as usize) {
        return;
    }
    let mut stack = vec![x.0];
    let mut batch: Vec<(usize, u64)> = Vec::new();
    while let Some(a) = stack.pop() {
        let (cell, bit) = pin_cell(a as usize);
        if cell.load(Relaxed) & bit != 0 {
            continue;
        }
        let h = owner(a as usize);
        let d = unsafe { (*find(h)).depth.load(Relaxed) };
        // Global heaps (depth 0) hold no pins: only global collections
        // touch them, and a store into one of their objects from a local
        // heap publishes by itself.
        if d as i64 <= above {
            continue;
        }
        if cell.fetch_or(bit, SeqCst) & bit != 0 {
            continue;
        }
        batch.push((h as usize, a));
        let mut visit = |p: *mut u64| {
            let w = unsafe { (*(p as *const AtomicU64)).load(Relaxed) };
            if Value(w).is_heap() && in_region(w as usize) {
                stack.push(w);
            }
        };
        let v = Value(a);
        if !object::weak::scan_weak(v, &mut visit) {
            object::scan_object(v, &mut visit);
        }
    }
    PINS.fetch_add(batch.len() as u64, Relaxed);
    batch.sort_unstable();
    let mut i = 0;
    while i < batch.len() {
        let h = batch[i].0;
        // The record may have been merged since `owner` ran: lock the
        // heap it stands for now, and check again under the lock.
        loop {
            let r = find(h as *mut HeapRec);
            let mut g = unsafe { (*r).inner.lock().unwrap() };
            if !unsafe { (*r).uf.load(SeqCst) }.is_null() {
                continue;
            }
            let mut j = i;
            while j < batch.len() && batch[j].0 == h {
                g.pinned.push(batch[j].1);
                j += 1;
            }
            i = j;
            break;
        }
    }
}

// ---------------------------------------------------------------- marking

/// Which objects a collection traces: everything in the region (global)
/// or one heap (local).
struct Marker {
    stack: Vec<usize>,
    only: *mut HeapRec,
    live_large: usize,
    /// Marking with other threads (global collections that outgrow
    /// `SOLO_WORK`): where surplus work goes. Null: marking alone.
    shared: *const Shared,
}

/// A mark stack above this many entries (1 MiB) goes back to the system
/// when its marker ends, not to the allocator's free lists.
const BIG_STACK: usize = 1 << 17;

impl Drop for Marker {
    fn drop(&mut self) {
        if self.stack.capacity() > BIG_STACK {
            self.stack = Vec::new();
            crate::release_free_memory();
        }
    }
}

/// Objects a global collection marks alone before it calls in helper
/// threads: a small heap is done before threads would have started.
const SOLO_WORK: usize = 1 << 16;

/// A marker offers part of its stack at most once per this many scans:
/// a list keeps the stack at one or two entries, and offering those at
/// every scan made paraffins 4x slower than one marker.
const SHARE_EVERY: usize = 64;

/// Polls an idle marker makes for shared work before it sleeps. The
/// world is stopped, so the cores are free; sleeping at once cost a
/// futex wake per shared chunk (1.3M context switches on paraffins).
const IDLE_SPINS: usize = 1 << 14;

/// Scans a shared chunk must average for sharing to go on: a list hands
/// out one cell at a time, each worth less than the hand-over.
const CHUNK_PAYS: usize = 1024;

/// Work shared by the marking threads of one global collection.
struct Shared {
    pool: Mutex<MarkPool>,
    wake: std::sync::Condvar,
    /// Idle markers (mirrors `Pool::idle` for a lock-free test).
    idle: AtomicUsize,
    /// Chunks in the pool not taken yet.
    pending: AtomicUsize,
    /// Markers asleep on `wake`: a share notifies only when there is one.
    sleepers: AtomicUsize,
    /// Chunks taken and objects scanned from them: sharing stops while
    /// a chunk averages less than `CHUNK_PAYS` scans.
    taken: AtomicUsize,
    taken_scans: AtomicUsize,
    n: usize,
    live_large: AtomicUsize,
}

impl Shared {
    /// Whether shared chunks have been worth handing over so far (the
    /// first few always are: nothing is known yet).
    fn pays(&self) -> bool {
        let t = self.taken.load(Relaxed);
        t < 4 * self.n || self.taken_scans.load(Relaxed) >= t * CHUNK_PAYS
    }
}

struct MarkPool {
    chunks: Vec<Vec<usize>>,
    idle: usize,
}

/// Threads that mark in a global collection: `RVM_GC_THREADS` or the
/// number of processors.
fn markers() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("RVM_GC_THREADS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
            .max(1)
    })
}

impl Marker {
    fn new(only: *mut HeapRec) -> Marker {
        Marker { stack: Vec::with_capacity(1 << 12), only, live_large: 0, shared: std::ptr::null() }
    }

    /// `w` is a value word; a pair's is in the granule of its car, so
    /// it finds the pair's mark bit and block like any address.
    #[inline(always)]
    fn visit(&mut self, w: u64) {
        let a = w as usize;
        if !Value(w).is_heap() || !in_region(a) {
            return;
        }
        if !self.only.is_null() && owner(a) != self.only {
            return;
        }
        if try_mark(a) {
            self.stack.push(a);
        }
    }

    /// Set the live bits of marked object `a` (a value word) and visit what
    /// it points to.
    #[inline(always)]
    fn scan(&mut self, a: usize) {
        if Value(a as u64).is_pair() {
            let p = a - PAIR_TAG as usize;
            set_live(p, 16);
            // The spine next (pushed last), in allocation order, which is
            // fastest (earley 2.5 vs 3.1 s). That stacks every car of a
            // list, so past BIG_STACK the car goes next instead and a
            // spine waits one cdr at a time (mperm's stack was 33 MB).
            let p = p as *const AtomicU64;
            let (first, next) = if self.stack.len() < BIG_STACK { (0, 1) } else { (1, 0) };
            self.visit(unsafe { (*p.add(first)).load(Relaxed) });
            self.visit(unsafe { (*p.add(next)).load(Relaxed) });
            return;
        }
        let h = unsafe { *(a as *const u64) };
        let len = (h >> 32) as usize;
        let bytes = 8 * (1 + len);
        if bytes <= LOS_MIN {
            set_live(a, bytes);
        } else {
            self.live_large += bytes;
        }
        match object::desc(h as u16).map(|d| d.scan) {
            Some(Scan::From(from)) => {
                let p = a as *const u64;
                for i in from..len {
                    self.visit(unsafe { (*(p.add(1 + i) as *const AtomicU64)).load(Relaxed) });
                }
            }
            Some(Scan::Custom(scan)) => scan(Value(a as u64), &mut |p| self.visit(unsafe { *p })),
            Some(Scan::None) => {}
            None => panic!("scan of object with unknown type {}", h as u16),
        }
    }

    /// Scan until nothing is left to scan. A global collection that is
    /// still marking after `SOLO_WORK` objects finishes with every
    /// processor (mark bits and live bits are atomic, so two markers
    /// never scan one object).
    fn drain(&mut self) {
        let mut work = if self.only.is_null() && markers() > 1 { SOLO_WORK } else { usize::MAX };
        while let Some(a) = self.stack.pop() {
            self.scan(a);
            work -= 1;
            if work == 0 && !self.stack.is_empty() {
                self.drain_parallel();
                return;
            }
        }
    }

    fn drain_parallel(&mut self) {
        let n = markers();
        let sh = Shared {
            pool: Mutex::new(MarkPool { chunks: Vec::new(), idle: 0 }),
            wake: std::sync::Condvar::new(),
            idle: AtomicUsize::new(0),
            pending: AtomicUsize::new(0),
            sleepers: AtomicUsize::new(0),
            taken: AtomicUsize::new(0),
            taken_scans: AtomicUsize::new(0),
            n,
            live_large: AtomicUsize::new(0),
        };
        let shp = &sh as *const Shared as usize;
        std::thread::scope(|s| {
            // Signals stay with the threads that run Scheme code.
            crate::runtime::asyncs::with_signals_blocked(|| for _ in 1..n {
                s.spawn(move || {
                    let sh = unsafe { &*(shp as *const Shared) };
                    let mut mk = Marker::new(std::ptr::null_mut());
                    mk.shared = sh;
                    mk.work();
                    sh.live_large.fetch_add(mk.live_large, Relaxed);
                });
            });
            self.shared = &sh;
            self.work();
            self.shared = std::ptr::null();
        });
        self.live_large += sh.live_large.load(Relaxed);
    }

    /// A marker's loop: scan its own stack, giving its oldest half away
    /// when another marker is idle; take shared work when out of its own
    /// (polling a while, then asleep); stop when every marker is idle.
    /// `idle` changes only under the pool lock, together with a look at
    /// the chunks, so `idle == n` means the pool is empty for good.
    fn work(&mut self) {
        let sh = unsafe { &*self.shared };
        let mut since = 0usize;
        // Scans since this marker last took a chunk.
        let mut stint = 0usize;
        loop {
            while let Some(a) = self.stack.pop() {
                self.scan(a);
                since += 1;
                stint += 1;
                if since >= SHARE_EVERY
                    && self.stack.len() >= 2
                    && sh.idle.load(Relaxed) > sh.pending.load(Relaxed)
                    && sh.pays()
                {
                    since = 0;
                    // The oldest entries: near the roots of what is
                    // left, the most work each.
                    let half: Vec<usize> = self.stack.drain(..self.stack.len() / 2).collect();
                    sh.pool.lock().unwrap().chunks.push(half);
                    sh.pending.fetch_add(1, Release);
                    if sh.sleepers.load(Acquire) > 0 {
                        sh.wake.notify_one();
                    }
                }
            }
            sh.taken_scans.fetch_add(stint, Relaxed);
            stint = 0;
            let mut g = sh.pool.lock().unwrap();
            if let Some(c) = g.chunks.pop() {
                sh.pending.fetch_sub(1, Relaxed);
                sh.taken.fetch_add(1, Relaxed);
                self.stack = c;
                continue;
            }
            g.idle += 1;
            sh.idle.store(g.idle, Release);
            if g.idle == sh.n {
                drop(g);
                sh.wake.notify_all();
                return;
            }
            drop(g);
            if !self.wait_for_work(sh) {
                return;
            }
        }
    }

    /// Idle: take the next shared chunk (true), or see every marker idle
    /// (false).
    fn wait_for_work(&mut self, sh: &Shared) -> bool {
        let mut spins = 0;
        loop {
            if sh.pending.load(Acquire) > 0 || spins >= IDLE_SPINS {
                let mut g = sh.pool.lock().unwrap();
                if spins >= IDLE_SPINS {
                    sh.sleepers.fetch_add(1, AcqRel);
                    while g.chunks.is_empty() && g.idle < sh.n {
                        g = sh.wake.wait(g).unwrap();
                    }
                    sh.sleepers.fetch_sub(1, AcqRel);
                    spins = 0;
                }
                if let Some(c) = g.chunks.pop() {
                    sh.pending.fetch_sub(1, Relaxed);
                    sh.taken.fetch_add(1, Relaxed);
                    g.idle -= 1;
                    sh.idle.store(g.idle, Release);
                    self.stack = c;
                    return true;
                }
            }
            if sh.idle.load(Acquire) == sh.n {
                return false;
            }
            spins += 1;
            if spins % 64 == 0 {
                std::thread::yield_now();
            } else {
                std::hint::spin_loop();
            }
        }
    }
}

impl super::WeakTracer for Marker {
    fn is_live(&self, v: Value) -> bool {
        let a = v.0 as usize;
        !v.is_heap() || !in_region(a) || (!self.only.is_null() && owner(a) != self.only) || is_marked(a)
    }
    fn trace(&mut self, v: Value) -> Value {
        if v.is_heap() {
            self.visit(v.0);
        }
        v
    }
    fn owns(&self, v: Value) -> bool {
        // A local collection processes only its own unpinned weak objects:
        // a pinned one may be in use by another task right now (its
        // entries are pinned too, so they stay).
        self.only.is_null()
            || (in_region(v.0 as usize) && owner(v.0 as usize) == self.only && !is_pinned(v.0 as usize))
    }
}

/// Close over the roots traced so far, weak processing included.
fn close(mk: &mut Marker) {
    mk.drain();
    while (super::hooks().process_weak)(mk) {
        mk.drain();
    }
    mk.drain();
}

/// Sweep the blocks of one heap after marking; returns its live bytes.
fn sweep(h: &HeapRec) -> usize {
    let me = h as *const HeapRec as *mut HeapRec;
    let mut g = h.inner.lock().unwrap();
    let blocks = std::mem::take(&mut g.blocks);
    g.avail.clear();
    let mut live = 0;
    let mut free: Vec<(usize, usize, u8)> = Vec::new();
    for b in blocks {
        let m = meta(b);
        m.owner.store(me, Relaxed);
        match m.kind.load(Relaxed) {
            K_SMALL => {
                let n: usize = live_bits(b).iter().map(|w| w.load(Relaxed).count_ones() as usize).sum();
                if n == 0 {
                    free.push((b, 1, K_SMALL));
                    continue;
                }
                live += n * GRANULE;
                m.next.store(0, Relaxed);
                if n < GRANULES {
                    g.avail.push(b);
                }
            }
            k => {
                let n = m.n.load(Relaxed) as usize;
                if !is_marked(b) {
                    free.push((b, n, k));
                    continue;
                }
                live += size_of(b);
            }
        }
        if !PAR.load(Relaxed) {
            arm_block(b);
        }
        g.blocks.push(b);
    }
    drop(g);
    if !free.is_empty() {
        let mut pool = POOL.lock().unwrap();
        for (b, n, k) in free {
            if k == K_HUGE { pool.free_huge(b, n) } else { pool.free(b, n) }
        }
    }
    live
}

fn clear_marks(h: &HeapRec) {
    for &b in h.inner.lock().unwrap().blocks.iter() {
        clear_block_marks(b);
    }
}

// ---------------------------------------------------------------- collections

static GLOBAL_REQ: AtomicBool = AtomicBool::new(false);
static COLLECTOR: Mutex<()> = Mutex::new(());
static COLLECTIONS: AtomicU64 = AtomicU64::new(0);
static LOCAL_GCS: AtomicU64 = AtomicU64::new(0);
static PAUSE_NS: AtomicU64 = AtomicU64::new(0);
static LOCAL_NS: AtomicU64 = AtomicU64::new(0);
static LAST_GC_END: AtomicU64 = AtomicU64::new(0);

fn now_ns() -> u64 {
    crate::START.get().map_or(0, |t| t.elapsed().as_nanos() as u64)
}

fn env_f64(name: &str, default: f64, min: f64) -> f64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default).max(min)
}

fn heap_factor() -> f64 {
    static F: OnceLock<f64> = OnceLock::new();
    *F.get_or_init(|| env_f64("RVM_HEAP_FACTOR", 2.0, 1.1))
}

fn max_boost() -> f64 {
    static F: OnceLock<f64> = OnceLock::new();
    *F.get_or_init(|| env_f64("RVM_HEAP_BOOST", 2.0, 1.0))
}

pub fn request_collection() {
    GLOBAL_REQ.store(true, SeqCst);
    for &tp in THREADS.lock().unwrap().iter() {
        poll_flag(tp).store(1, Relaxed);
    }
}

/// `gc-disable` calls not yet matched by `gc-enable`: no collection runs
/// while there are any (GC_disable). A collection asked for meanwhile
/// runs at the first poll after the last `gc-enable`.
static DISABLED: AtomicUsize = AtomicUsize::new(0);

pub fn disable() {
    DISABLED.fetch_add(1, SeqCst);
}

pub fn enable() {
    let was = DISABLED.fetch_update(SeqCst, SeqCst, |n| Some(n.saturating_sub(1))).unwrap();
    if was == 1 && GLOBAL_REQ.load(SeqCst) {
        request_collection();
    }
}

pub fn request_full_collection() {
    FULL_NEXT.store(true, SeqCst);
    request_collection();
}

/// The calling thread wants a local collection at its next poll.
pub fn request_local_collection() {
    let m = super::current();
    if !m.is_null() {
        let m = unsafe { &*m };
        heap_of(m).since_gc.store(usize::MAX / 2, Relaxed);
        poll_flag(thread_of(m)).store(1, Relaxed);
    }
}

/// Thread side of the safepoint protocol: the thread is at a poll with
/// its top frame published.
pub fn safepoint(tls: *mut u8) {
    if DISABLED.load(SeqCst) > 0 {
        // Collections wait for the last `gc-enable`.
    } else if GLOBAL_REQ.load(SeqCst) {
        global_collect();
    } else if PAR.load(Relaxed) {
        let m = vm_mutator(tls as usize);
        collapse(m);
        let h = heap_of(m);
        if h.since_gc.load(Relaxed) > h.budget.load(Relaxed) {
            if h.depth.load(Relaxed) == 0 {
                // A global heap is only collected globally: other threads
                // hold its objects without pins.
                h.since_gc.store(0, Relaxed);
            } else if PAR.load(SeqCst) && h.children.load(SeqCst) == 0 {
                local_collect(tls as usize, m);
            } else if !PAR.load(SeqCst) {
                // Back in sequential mode with a heap past its local
                // budget: the global budget decides from here on.
                h.since_gc.store(0, Relaxed);
            }
        }
    }
    hs().park_at_poll();
}

/// How many mutator threads are registered.
pub fn mutators() -> usize {
    THREADS.lock().unwrap().len()
}

/// Run `f` while every other mutator is stopped at a poll or in native
/// code, as during a collection (`primitive-fork`: the child keeps
/// their stacks and heaps exactly as a collector may scan them, and
/// they stay parked there for good). `parked`: the caller is in a
/// blocking region, so a collection under way can finish first.
pub fn world_stopped<T>(parked: bool, f: impl FnOnce() -> T) -> T {
    let guard = COLLECTOR.lock().unwrap_or_else(|e| e.into_inner());
    let me = usize::from(!parked);
    hs().stop_all(
        || THREADS.lock().unwrap().len() - me,
        || {
            for &tp in THREADS.lock().unwrap().iter() {
                poll_flag(tp).store(1, SeqCst);
            }
        },
    );
    let r = f();
    hs().resume();
    drop(guard);
    r
}

/// A global collection by the calling mutator, which is at a poll: stop
/// the others, mark from every root, sweep every heap.
fn global_collect() {
    let Ok(_guard) = COLLECTOR.try_lock() else {
        // Another thread is collecting: it will stop this one at a poll.
        return;
    };
    if !GLOBAL_REQ.load(SeqCst) {
        return;
    }
    let start = now_ns();
    // This thread counts as parked for the handshake.
    hs().enter_native();
    hs().stop_all(
        || THREADS.lock().unwrap().len(),
        || {
            for &tp in THREADS.lock().unwrap().iter() {
                poll_flag(tp).store(1, SeqCst);
            }
        },
    );
    GLOBAL_REQ.store(false, SeqCst);
    let par = PAR.load(SeqCst);
    let threads: Vec<usize> = THREADS.lock().unwrap().clone();
    let recs: Vec<usize> = HEAPS.lock().unwrap().clone();
    let heaps: Vec<&HeapRec> =
        recs.iter().map(|&h| unsafe { &*(h as *const HeapRec) }).filter(|h| h.uf.load(Relaxed).is_null()).collect();
    let full = FULL_NEXT.swap(par, SeqCst) || par;
    if full {
        for h in &heaps {
            clear_marks(h);
        }
    }
    let mut mk = Marker::new(std::ptr::null_mut());
    // A young collection traces the remembered old objects again; in a
    // full one they are only objects like any other.
    let remembered = std::mem::take(&mut *REMEMBERED.lock().unwrap());
    if !full {
        mk.stack.extend(remembered.iter().map(|&w| w as usize).filter(|&a| is_marked(a)));
    }
    for &tp in &threads {
        (super::hooks().scan_thread)(tp as *mut u8, &mut |p| mk.visit(unsafe { *p }));
    }
    (super::hooks().scan_globals)(&mut |p| mk.visit(unsafe { *p }));
    (super::hooks().scan_tasks)(&mut |p| mk.visit(unsafe { *p }));
    let mark_start = now_ns();
    close(&mut mk);
    let mark_ns = now_ns() - mark_start;
    if !full && check_enabled() {
        check_young(&threads);
    }
    let mut live = 0;
    for h in &heaps {
        h.inner.lock().unwrap().pinned.retain(|&p| is_marked(p as usize) || {
            unpin(p as usize);
            false
        });
        *alloc_of(h) = NO_ALLOC;
        let l = sweep(h);
        h.since_gc.store(0, Relaxed);
        h.budget.store(LOCAL_MIN.max(l), Relaxed);
        live += l;
    }
    for &tp in &threads {
        vm_mutator(tp).local = [0, 0];
    }
    // Merged records: nothing refers to them any more (`sweep` rewrote
    // the block owners).
    for h in &heaps {
        let p = h.parent.load(Relaxed);
        if !p.is_null() {
            h.parent.store(find(p), Relaxed);
        }
    }
    HEAPS.lock().unwrap().retain(|&h| {
        let merged = !unsafe { (*(h as *const HeapRec)).uf.load(Relaxed) }.is_null();
        if merged {
            drop(unsafe { Box::from_raw(h as *mut HeapRec) });
        }
        !merged
    });
    // Next limit (M4.9 trigger): live x (factor - 1), more
    // when the pause was long against the mutator time before it.
    let end = now_ns();
    let mutator = start.saturating_sub(LAST_GC_END.swap(end, Relaxed)).max(1);
    let boost = ((end - start) as f64 / mutator as f64 / 0.2).clamp(1.0, max_boost());
    // A full collection sets the heap's target size. A young one leaves
    // what survivors have not taken of it to allocate in (so promotion
    // does not grow the heap), and never more than its own live bytes
    // would get.
    let rule = ((live as f64 * (heap_factor() - 1.0) * boost) as usize).max(MIN_HEAP);
    let budget = if full {
        FULL_BUDGET.store(rule, Relaxed);
        TARGET.store(live + rule, Relaxed);
        FULL_EVERY.store(live.max(MIN_HEAP) * full_period(), Relaxed);
        SINCE_FULL.store(0, Relaxed);
        rule
    } else {
        let left = TARGET.load(Relaxed).saturating_sub(live);
        let since = SINCE_FULL.fetch_add(SINCE_GLOBAL.load(Relaxed), Relaxed) + SINCE_GLOBAL.load(Relaxed);
        if (left as f64) < FULL_BUDGET.load(Relaxed) as f64 * (1.0 - old_share()) || since > FULL_EVERY.load(Relaxed) {
            FULL_NEXT.store(true, SeqCst);
        }
        left.clamp(MIN_HEAP, rule)
    };
    GLOBAL_BUDGET.store(budget, Relaxed);
    POOL.lock().unwrap().decommit(budget.div_ceil(BLOCK), end);
    SINCE_GLOBAL.store(0, Relaxed);
    // The same rule for memory outside the heap, apart: external bytes
    // do not widen the heap's budget, nor heap bytes the external one.
    // Only after a full one: a young collection leaves the buffers of
    // dead old objects, which would widen the budget each time.
    let ext = EXTERNAL.load(Relaxed);
    if full {
        let budget = ((ext as f64 * (heap_factor() - 1.0)) as usize).max(MIN_HEAP);
        EXTERNAL_BUDGET.store(budget, Relaxed);
        EXTERNAL_TARGET.store(ext + budget, Relaxed);
    } else if ext > EXTERNAL_TARGET.load(Relaxed) {
        // Buffers of objects that died old (guarded ports among them:
        // a guardian resurrects them) are freed by a full one only.
        FULL_NEXT.store(true, SeqCst);
    }
    EXTERNAL_SINCE.store(0, Relaxed);
    LAST_LIVE.store(live, Relaxed);
    COLLECTIONS.fetch_add(1, Relaxed);
    PAUSE_NS.fetch_add(end - start, Relaxed);
    // `after-gc-hook` runs as an async of the collecting thread.
    crate::runtime::asyncs::after_gc();
    if std::env::var_os("RVM_GC_TRACE").is_some() {
        eprintln!(
            "[gc] #{} {} {} ms (mark {} ms), {} MiB live, {} MiB in use, next after {} MiB{}",
            COLLECTIONS.load(Relaxed),
            if full { "full" } else { "young" },
            (end - start) / 1_000_000,
            mark_ns / 1_000_000,
            live >> 20,
            USED_BLOCKS.load(Relaxed) * BLOCK >> 20,
            budget >> 20,
            if par { " (parallel mode)" } else { "" }
        );
    }
    hs().resume();
    hs().leave_native();
}

/// A local collection of the calling task's leaf heap; nobody else stops.
fn local_collect(tp: usize, m: &mut VmMutator) {
    let start = now_ns();
    let h = save(m);
    *alloc_of(h) = NO_ALLOC;
    clear_marks(h);
    let mut mk =
        Marker::new(h as *const HeapRec as *mut HeapRec);
    (super::hooks().scan_task)(tp as *mut u8, &mut |p| mk.visit(unsafe { *p }));
    let pinned: Vec<u64> = h.inner.lock().unwrap().pinned.clone();
    for p in pinned {
        mk.visit(p);
    }
    close(&mut mk);
    if check_enabled() {
        check_local(tp, h);
    }
    let since = h.since_gc.load(Relaxed);
    let live = sweep(h);
    // What this collection reclaimed no longer counts toward a global one.
    let freed = since.saturating_sub(live);
    let _ = SINCE_GLOBAL.fetch_update(Relaxed, Relaxed, |g| Some(g.saturating_sub(freed)));
    h.since_gc.store(0, Relaxed);
    h.budget.store(LOCAL_MIN.max(live * 2), Relaxed);
    LOCAL_GCS.fetch_add(1, Relaxed);
    LOCAL_NS.fetch_add(now_ns() - start, Relaxed);
}

pub fn collections() -> u64 {
    COLLECTIONS.load(Relaxed) + LOCAL_GCS.load(Relaxed)
}

/// For `gc-stats`: nanoseconds spent collecting, bytes in use (live at
/// the last global collection plus what was handed out since), bytes
/// handed out since the start, and since the last global collection.
/// Collector time (ns); the heap's size (what was live after the last
/// global collection plus what may be allocated before the next: the
/// meaning of `heap-size` with a collector that keeps free space in its
/// heap); bytes allocated in all; bytes allocated since that collection.
pub fn counters() -> [u64; 4] {
    [
        PAUSE_NS.load(Relaxed) + LOCAL_NS.load(Relaxed),
        (LAST_LIVE.load(Relaxed) + GLOBAL_BUDGET.load(Relaxed)) as u64,
        TOTAL_ALLOCATED.load(Relaxed),
        SINCE_GLOBAL.load(Relaxed) as u64,
    ]
}

pub fn stats() -> String {
    format!(
        "{} collections, {} ms paused; {} local, {} ms; {} pinned",
        COLLECTIONS.load(Relaxed),
        PAUSE_NS.load(Relaxed) / 1_000_000,
        LOCAL_GCS.load(Relaxed),
        LOCAL_NS.load(Relaxed) / 1_000_000,
        PINS.load(Relaxed)
    )
}

/// The share of the last full collection's budget that promoted objects
/// may take before the next full one.
fn full_period() -> usize {
    static F: OnceLock<f64> = OnceLock::new();
    *F.get_or_init(|| env_f64("RVM_GC_PERIOD", 8.0, 1.0)) as usize
}

fn old_share() -> f64 {
    static F: OnceLock<f64> = OnceLock::new();
    *F.get_or_init(|| env_f64("RVM_GC_OLD", 0.5, 0.0))
}

/// `RVM_HEAP_CHECK`, after the marking of a young collection: walk
/// everything reachable and report unmarked objects (a store that
/// missed the barrier).
fn check_young(threads: &[usize]) {
    let mut roots = Vec::new();
    for &tp in threads {
        (super::hooks().scan_thread)(tp as *mut u8, &mut |p| roots.push(unsafe { *p }));
    }
    (super::hooks().scan_globals)(&mut |p| roots.push(unsafe { *p }));
    (super::hooks().scan_tasks)(&mut |p| roots.push(unsafe { *p }));
    let mut seen = std::collections::HashSet::new();
    let mut stack: Vec<(u64, u64)> = roots.into_iter().map(|w| (w, 0)).collect();
    let mut bad = 0;
    while let Some((w, from)) = stack.pop() {
        let a = w as usize;
        if !Value(w).is_heap() || !in_region(a) || !seen.insert(a) {
            continue;
        }
        if !is_marked(a) {
            let ty = |x: u64| if x == 0 { 0 } else { object::header(Value(x)) as u16 };
            eprintln!("[check] young: unmarked {:#x} (type {}) in {:#x} (type {})", w, ty(w), from, ty(from));
            bad += 1;
            continue;
        }
        object::scan_object(Value(w), &mut |p| stack.push((unsafe { *p }, w)));
    }
    assert!(bad == 0, "{bad} objects lost by a young collection");
}

fn check_enabled() -> bool {
    static C: OnceLock<bool> = OnceLock::new();
    *C.get_or_init(|| std::env::var_os("RVM_HEAP_CHECK").is_some())
}

/// Debugging aid (`RVM_HEAP_CHECK`): after the marking of a local
/// collection of `h`, walk everything the task can reach through every
/// heap and report objects of `h` that were not marked, with the object
/// that refers to them (a store that missed the barrier).
fn check_local(tp: usize, h: &HeapRec) {
    let me = h as *const HeapRec as *mut HeapRec;
    let mut seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut roots = Vec::new();
    (super::hooks().scan_task)(tp as *mut u8, &mut |p| roots.push(unsafe { *p }));
    (super::hooks().scan_globals)(&mut |p| roots.push(unsafe { *p }));
    for w in roots {
        if Value(w).is_heap() && in_region(w as usize) {
            stack.push((w as usize, 0));
        }
    }
    let mut bad = 0;
    while let Some((a, from)) = stack.pop() {
        if !seen.insert(a) {
            continue;
        }
        if meta(a).kind.load(Relaxed) == K_FREE {
            eprintln!("[check] {:#x} is in a free block, referred to by {:#x}", a, from);
            bad += 1;
            continue;
        }
        if owner(a) == me && !is_marked(a) {
            let hdr = |x: usize| if x == 0 { 0 } else { object::header(Value(x as u64)) };
            eprintln!(
                "[check] unmarked {:#x} (type {}) referred to by {:#x} (type {}, {}, pinned {})",
                a,
                hdr(a) as u16,
                from,
                hdr(from) as u16,
                if from == 0 {
                    "root"
                } else if !in_region(from) {
                    "immortal"
                } else if owner(from) == me {
                    "same heap"
                } else {
                    "other heap"
                },
                from != 0 && in_region(from) && is_pinned(from)
            );
            if from != 0 && std::env::var_os("RVM_HEAP_CHECK_SHOW").is_some() {
                let mut t = crate::printer::to_string(Value(from as u64), true);
                t.truncate(600);
                eprintln!("[check]   referrer: {}", t);
                let mut t = crate::printer::to_string(Value(a as u64), true);
                t.truncate(300);
                eprintln!("[check]   object: {}", t);
                let d = |x: usize| unsafe { (*find(owner(x))).depth.load(Relaxed) };
                eprintln!(
                    "[check]   depths: object {} referrer {} collecting {} (parent null {}), par {}, task heaps {}",
                    d(a),
                    d(from),
                    h.depth.load(Relaxed),
                    h.parent.load(Relaxed).is_null(),
                    PAR.load(Relaxed),
                    TASK_HEAPS.load(Relaxed)
                );
            }
            bad += 1;
            continue;
        }
        let v = Value(a as u64);
        let mut visit = |p: *mut u64| {
            let w = unsafe { *p };
            if Value(w).is_heap() && in_region(w as usize) {
                stack.push((w as usize, a));
            }
        };
        if !object::weak::scan_weak(v, &mut visit) {
            object::scan_object(v, &mut visit);
        }
    }
    if bad > 0 {
        panic!("heap check failed: {} dangling references", bad);
    }
}
