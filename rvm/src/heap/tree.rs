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
//!   global one, and only stores into early objects take the write
//!   barrier (`PAR` is off).
//! - Parallel mode: a task collects its own leaf heap at a poll without
//!   stopping anyone (`local_collect`); roots are its stack and the
//!   heap's pinned objects. A global collection (all mutators stopped)
//!   reclaims internal heaps and dead pinned objects.
//!
//! Early objects. What the first collection finds alive in chunk 0 is
//! mostly the modules, and it stays: tracing it was nearly all of a small
//! heap's collection. It keeps its marks, and while the heap is small a
//! collection starts from the roots and from the early objects that hold
//! pointers out of chunk 0 (`LEAVING`, kept by the write barrier). See
//! `early`.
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
use crate::interp::schedule;
use crate::object::{self, Scan, Value, PAIR_TAG};
use crate::runtime::cost;
use super::share;
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock};

// ---------------------------------------------------------------- layout

// 16 GiB, which fits the 39-bit address space of some AArch64 kernels, and
// the part of the address space that valgrind leaves to a program (`./lab
// prove --work` counts instructions with it). On macOS it is 1 TiB: a hint
// at 64 GiB is not honoured (the first 4 GiB and the regions after the
// binary are taken; it answers with another address), and its address space
// is 47 bits.
#[cfg(target_os = "macos")]
const BASE: usize = 0x100_0000_0000;
#[cfg(not(target_os = "macos"))]
const BASE: usize = 0x4_0000_0000;
const SIZE: usize = 1 << 38;
/// Where the heap is, and how large it may get.
pub const RANGE: (usize, usize) = (BASE, SIZE);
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
const META_BLOCKS: usize = 6;
const MARK_BYTES_PER_BLOCK: usize = BLOCK / 64;
const LIVE_OFF: usize = CHUNK / 64;
const BMETA_OFF: usize = LIVE_OFF + CHUNK / GRANULE / 8;
/// Pin bits, one per 8 bytes like the mark bits (a pair has no header to
/// hold one).
const PIN_OFF: usize = BMETA_OFF + BLOCKS * 32;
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
const _: () = assert!(PIN_OFF + CHUNK / 64 <= META_BLOCKS * BLOCK);

#[inline(always)]
fn in_region(a: usize) -> bool {
    a.wrapping_sub(BASE) < SIZE
}

pub fn is_immortal(v: Value) -> bool {
    v.is_heap() && !in_region(v.0 as usize)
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
    c.load(Acquire) & m != 0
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

fn clear_block_marks(block: usize) {
    let c = chunk_of(block);
    unsafe {
        std::ptr::write_bytes((c + (block - c) / 64) as *mut u8, 0, MARK_BYTES_PER_BLOCK);
        std::ptr::write_bytes((c + LIVE_OFF + (block - c) / GRANULE / 8) as *mut u8, 0, GRANULES / 8);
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
    /// No chunk below this one has a free block.
    low: usize,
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
    Mutex::new(Pool { chunks: Vec::new(), low: 0, free_blocks: 0, idle: Vec::new(), gone: Vec::new(), since: 0 });
/// Blocks handed out and not returned.
static USED_BLOCKS: AtomicUsize = AtomicUsize::new(0);

/// Bytes the heap and the buffers outside it may take: three quarters of
/// the memory the machine or the container has, or half of the heap's
/// address range, where that is less (`init`).
fn memory_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| (crate::runtime::sys::memory() / 4 * 3).min(RESERVED.load(Relaxed) / 2))
}

/// Bytes in use after the last global collection.
static KEPT: AtomicUsize = AtomicUsize::new(0);
/// Whether the last global collection left the heap at the memory limit.
static AT_LIMIT: AtomicBool = AtomicBool::new(false);

/// Is there memory and address range for a large object of `bytes`, next
/// to what the last collection left?
pub fn memory_room(bytes: usize) -> bool {
    if KEPT.load(Relaxed) + bytes > memory_limit() {
        return false;
    }
    let used = POOL.lock().unwrap().chunks.len();
    bytes / CHUNK_PAYLOAD + 2 + used <= RESERVED.load(Relaxed) / CHUNK
}

impl Pool {
    fn grow(&mut self, n: usize) -> usize {
        let i = self.chunks.len();
        assert!((i + n) * CHUNK <= RESERVED.load(Relaxed), "out of memory: heap address range exhausted");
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

    /// The lowest free block. A program that allocates and drops then goes
    /// over the same pages at every cycle, and those above stay untouched.
    fn block(&mut self) -> usize {
        while matches!(self.chunks.get(self.low), Some(&(0 | HUGE))) {
            self.low += 1;
        }
        if self.low == self.chunks.len() {
            self.grow(1);
        }
        self.take(self.low, self.chunks[self.low].trailing_zeros() as usize, 1)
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
        self.take(ci, META_BLOCKS, n)
    }

    /// `n` contiguous, wholly free chunks; the first keeps its metadata.
    fn huge(&mut self, n: usize) -> usize {
        // Free blocks keep their pages only next to what is in use.
        let used = USED_BLOCKS.load(Relaxed) * BLOCK + EXTERNAL.load(Relaxed) + n * CHUNK;
        self.cap_free(memory_limit().saturating_sub(used) / BLOCK);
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
        self.low = self.low.min(ci);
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
        self.chunks[ci..ci + n].fill(ALL_FREE);
        self.low = self.low.min(ci);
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
        self.give_back(keep);
    }

    /// Free blocks keep at most `most` blocks' pages: the memory limit
    /// leaves no more. The others' go back at once.
    fn cap_free(&mut self, most: usize) {
        if self.committed() > most {
            self.idle.clone_from(&self.chunks);
            self.give_back(most);
        }
    }

    /// Free blocks that have their pages.
    fn committed(&self) -> usize {
        (0..self.chunks.len())
            .filter(|&ci| self.chunks[ci] != HUGE)
            .map(|ci| (self.chunks[ci] & !self.gone[ci]).count_ones() as usize)
            .sum()
    }

    /// Give back the pages of idle blocks, beyond `keep` free ones.
    fn give_back(&mut self, keep: usize) {
        let mut excess = self.committed().saturating_sub(keep);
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
                give_back(addr, n as usize);
                self.gone[ci] |= run;
                d &= !run;
                excess -= n as usize;
            }
        }
    }
}

/// How long a free block stays untouched before its pages go back.
const IDLE_NS: u64 = 1_000_000_000;

fn give_back(block: usize, n: usize) {
    crate::runtime::sys::give_back(block, block + n * BLOCK);
}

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
    /// heap, and the amount that triggers the next local one (`local_budget`).
    since_gc: AtomicUsize,
    budget: AtomicUsize,
}

unsafe impl Sync for HeapRec {}
unsafe impl Send for HeapRec {}

/// Every heap record (merged ones until the next global collection).
static HEAPS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// Heaps below a root that are not merged yet, for who only reads: the count
/// in `TASK_HEAPS`.
static PAR: AtomicUsize = AtomicUsize::new(0);

/// Parallel mode: stores take the barrier.
#[inline(always)]
fn parallel(o: std::sync::atomic::Ordering) -> bool {
    PAR.load(o) > 0
}

/// Heaps below a root (depth > 0) that are not merged yet: nonzero is
/// parallel mode. `PAR` and `GATE` follow the count under its lock: two
/// threads that end and start the parallel mode at the same time must not
/// leave it off with a task heap alive.
static TASK_HEAPS: Mutex<usize> = Mutex::new(0);

fn count_task_heap(start: bool) {
    let mut n = TASK_HEAPS.lock().unwrap();
    if start { *n += 1 } else { *n -= 1 }
    PAR.store(*n, SeqCst);
    set_gate();
}

/// Local budget floor: small, so a task collects its own garbage before
/// it ends and merges it into a heap only a global collection reaches.
const LOCAL_MIN: usize = 1 << 20;

/// The local budget of a heap with `live` bytes. A global heap never gets
/// there: other threads hold its objects without pins, so it is only
/// collected globally.
fn local_budget(depth: u32, live: usize) -> usize {
    if depth == 0 { usize::MAX } else { LOCAL_MIN.max(live) }
}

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
        budget: AtomicUsize::new(local_budget(depth, 0)),
    }));
    if owner.is_null() {
        unsafe { (*h).owner = h };
    }
    HEAPS.lock().unwrap().push(h as usize);
    if !parent.is_null() {
        count_task_heap(true);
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
/// Threads that allocated since then and still run.
static ALLOCATING: AtomicUsize = AtomicUsize::new(0);
/// Bytes handed out since the process started.
static TOTAL_ALLOCATED: AtomicU64 = AtomicU64::new(0);
/// Bytes found live by the last global collection.
static LAST_LIVE: AtomicUsize = AtomicUsize::new(0);
static GLOBAL_BUDGET: AtomicUsize = AtomicUsize::new(MIN_HEAP);
/// The least budget. A collection of a small heap costs about 0.1 ms, 4%
/// of the time of a program that does nothing but allocate; twice this
/// costs 6 MB of RSS there and gains 3%.
const MIN_HEAP: usize = 2 << 20;
/// A heap with less alive than this is small: its collections do not
/// trace the early objects.
const SMALL_HEAP: usize = CHUNK;
/// A heap with more alive than this is large: it grows in a smaller
/// proportion (`headroom`).
const LARGE_HEAP: usize = 128 << 20;

/// Bytes outside the GC heap that heap objects own (malloc'd buffers
/// and compiled regexes, freed by finalizers), allocated since the last
/// global collection, and the external bytes that ask for the next one.
static EXTERNAL: AtomicUsize = AtomicUsize::new(0);
static EXTERNAL_SINCE: AtomicUsize = AtomicUsize::new(0);
static EXTERNAL_BUDGET: AtomicUsize = AtomicUsize::new(MIN_EXTERNAL);
const MIN_EXTERNAL: usize = 8 << 20;

/// The first collection comes up to 1 MiB sooner or later than it would, and
/// as often sooner: a build without this switch then needs no less memory.
pub fn try_luck() {
    GLOBAL_BUDGET.store(MIN_HEAP + schedule::luck(MIN_HEAP / 2) - schedule::luck(MIN_HEAP / 2), Relaxed);
}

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
    external_pressure(bytes);
}

/// `bytes` outside the GC heap that a finalizer of the program's gives back:
/// how many it gives back, nobody says.
pub fn external_pressure(bytes: usize) {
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
    let par = parallel(Relaxed);
    if l == bytes && h.depth.load(Relaxed) == 0 {
        ALLOCATING.fetch_add(1, Relaxed);
    }
    // Every heap allocating at the same time as the first gets 2 MiB more
    // before a global collection: task heaps, and those of the other
    // threads that allocated since the last one (idle workers do not).
    let extra = PAR.load(Relaxed) + ALLOCATING.load(Relaxed).saturating_sub(1);
    let limit = GLOBAL_BUDGET.load(Relaxed) + extra * LOCAL_MIN * 2;
    if g > limit {
        m.asked = true;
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
    clear_block_marks(b);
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
            cost::made(b - BASE, b - BASE + BLOCK);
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
                cost::made(start - BASE, a.cur - BASE + j * GRANULE);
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
    clear_block_marks(a);
    h.inner.lock().unwrap().blocks.push(a);
    account(m, h, charged);
    cost::made(a - BASE, a - BASE + bytes);
    a as *mut u64
}

// ---------------------------------------------------------------- mutators

static THREADS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
static HS: OnceLock<Handshake> = OnceLock::new();

fn hs() -> &'static Handshake {
    HS.get_or_init(Handshake::new)
}

pub fn fork(f: impl FnOnce() -> i32) -> i32 {
    hs().fork(f)
}

/// Bytes of the address range that are the heap's: `SIZE`, or less
/// where the system limits a process's address space (`init`).
static RESERVED: AtomicUsize = AtomicUsize::new(0);

/// Reserve the heap's address range: all of it, or half of the largest
/// part a limit (`ulimit -v`, strict overcommit) allows, the other half
/// being for stacks, code and buffers.
pub fn init() {
    let reserve = |size: usize| {
        // The address is a hint the kernel honours when the range is free
        // (MAP_FIXED_NOREPLACE does not exist on macOS); anywhere else is an error.
        let p = unsafe {
            libc::mmap(
                BASE as *mut libc::c_void,
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        p as usize == BASE
    };
    let mut size = SIZE;
    while !reserve(size) {
        size /= 2;
        assert!(size > MIN_HEAP, "cannot reserve the heap address range");
    }
    if size < SIZE {
        size /= 2;
        unsafe { libc::munmap((BASE + size) as *mut libc::c_void, size) };
        // Addresses are scarce, and glibc's malloc (which only C libraries
        // use here) reserves 64 MB of them for each thread that calls it.
        #[cfg(target_env = "gnu")]
        unsafe {
            libc::mallopt(libc::M_ARENA_MAX, 1)
        };
    }
    // After a crash, Linux would write all of it to whatever takes core dumps:
    // five minutes where that is a program (`core_pattern`), as on Ubuntu.
    #[cfg(target_os = "linux")]
    unsafe {
        libc::madvise(BASE as *mut libc::c_void, size, libc::MADV_DONTDUMP)
    };
    RESERVED.store(size, Relaxed);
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
        let global = pr.depth.load(Relaxed) == 0;
        if !global {
            pi.pinned.append(&mut ci.pinned);
        }
        pr.since_gc.fetch_add(c.since_gc.load(Relaxed), Relaxed);
        done();
        // Children of `c` that are still running become children of `p`
        // (their depth stays one too deep, which keeps depths increasing
        // along every chain: all the barrier needs).
        pr.children.fetch_add(c.children.load(SeqCst), SeqCst);
        pr.children.fetch_sub(1, SeqCst);
        // Global heaps hold no pins (see `Pins`): what lands in one is only
        // collected globally. (`ci.pinned` is empty if `pr` is a task heap.)
        let pins = std::mem::take(&mut ci.pinned);
        let link = || c.uf.store(pr as *const HeapRec as *mut HeapRec, SeqCst);
        traced::join(|| share::join(link, race_point, pins.iter().map(|&o| pin_cell(o as usize))), &pins);
        pr
    };
    let p = pr as *const HeapRec as *mut HeapRec;
    // (A finished thread's global heap joining the main one was never a
    // task heap.)
    if c.depth.load(Relaxed) > 0 {
        count_task_heap(false);
    }
    p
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
    });
}

pub fn unbind_mutator(tls: *mut u8) {
    let m = vm_mutator(tls as usize);
    hs().unregister(|| {
        THREADS.lock().unwrap().retain(|&t| t != tls as usize);
        // The thread's global heap (what it shared lives on) joins the
        // main one, so heaps of finished threads do not pile up.
        let base = heap_of(m).owner;
        let root = ROOT.load(SeqCst);
        if unsafe { (*base).since_gc.load(Relaxed) } > 0 {
            let _ = ALLOCATING.fetch_update(Relaxed, Relaxed, |n| n.checked_sub(1));
        }
        if base != root {
            add_children(root, 1);
            unsafe { (*base).parent.store(root, SeqCst) };
        }
        finish_task(m, &mut || {});
        save(m);
        m.backend = std::ptr::null_mut();
    });
}

/// With `jitter` in the schedule (`interp::schedule`): a point between two
/// steps that other threads can see apart. Sleeps at random, so a test
/// run with many seeds lets another thread in.
fn race_point() {
    thread_local! {
        static RNG: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    let Some(seed) = schedule::get().jitter else { return };
    let r = RNG.with(|c| {
        // (The thread's first draw mixes in its address.)
        let mut x = c.get();
        if x == 0 {
            x = seed ^ (c as *const _ as u64) | 1;
        }
        let r = schedule::draw(&mut x);
        c.set(x);
        r
    });
    if r % 2 == 0 {
        schedule::pause(std::time::Duration::from_micros(r % 400));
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

pub fn barrier_gate() -> usize {
    &GATE as *const Gate as usize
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
/// heap, for `task_end` (the second word is 0).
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
    if !m.is_null() && parallel(Relaxed) {
        collapse(unsafe { &mut *m });
    }
}

// ---------------------------------------------------------------- early objects

/// Chunk 0 is closed: the objects in it are early, and none are added.
static CLOSED: AtomicBool = AtomicBool::new(false);
/// Early objects that may point out of chunk 0 (value words), and a byte
/// per granule that says who is in the list.
static LEAVING: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static LISTED: [AtomicU8; GRANULES * BLOCKS] = [const { AtomicU8::new(0) }; GRANULES * BLOCKS];

#[inline(always)]
fn early(a: usize) -> bool {
    a.wrapping_sub(BASE) < CHUNK
}

/// The stores that take the barrier: into objects at `[base, base + size)`.
/// Every one in parallel mode, those into early objects otherwise, but not
/// into the early objects that are listed: those at an offset below
/// `skip` whose byte in `listed` is set.
#[repr(C)]
struct Gate {
    base: usize,
    size: AtomicUsize,
    skip: AtomicUsize,
    listed: &'static [AtomicU8; GRANULES * BLOCKS],
}

static GATE: Gate = Gate { base: BASE, size: AtomicUsize::new(0), skip: AtomicUsize::new(0), listed: &LISTED };

fn set_gate() {
    let (size, skip) = if parallel(SeqCst) {
        (usize::MAX, 0)
    } else if CLOSED.load(SeqCst) {
        (CHUNK, CHUNK)
    } else {
        (0, 0)
    };
    GATE.skip.store(skip, SeqCst);
    GATE.size.store(size, SeqCst);
}

/// Early object `a` (a value word) may point out of chunk 0 from now on.
fn list_leaving(a: usize) {
    if LISTED[(a - BASE) / GRANULE].swap(1, Relaxed) == 0 {
        LEAVING.lock().unwrap().push(a as u64);
    }
}

/// The part of the write barrier that every store of a heap object into an
/// object that is not new needs.
pub fn note_store(obj: Value, x: Value) {
    let xa = x.0 as usize;
    if early(obj.0 as usize) && x.is_heap() && in_region(xa) && !early(xa) {
        list_leaving(obj.0 as usize);
    }
}

/// During a full collection: list early object `a` if it points out of
/// chunk 0, or if its type keeps values outside the heap (a fiber's
/// stack), where stores take no barrier.
fn list_if_leaving(a: usize) {
    let v = Value(a as u64);
    let mut leaves = matches!(object::desc(object::type_of(v)).map(|d| d.scan), Some(Scan::Custom(_)));
    if !leaves {
        object::scan_object(v, &mut |p| {
            let w = unsafe { *p };
            leaves |= Value(w).is_heap() && in_region(w as usize) && !early(w as usize);
        });
    }
    if leaves {
        list_leaving(a);
    }
}

/// Close chunk 0 (at the first collection in sequential mode, the world
/// stopped): the pool hands out none of it from now on.
fn close_early() {
    CLOSED.store(true, SeqCst);
    set_gate();
    let mut pool = POOL.lock().unwrap();
    let free = std::mem::take(&mut pool.chunks[0]);
    pool.free_blocks -= free.count_ones() as usize;
    for i in (0..BLOCKS).filter(|&i| free & !pool.gone[0] & (1 << i) != 0) {
        give_back(BASE + i * BLOCK, 1);
    }
}

// ---------------------------------------------------------------- barrier

// Pinned (`is_pinned`): reachable from outside its heap's subtree (10.3).
// Set once, cleared when its heap merges into a global heap or the object
// dies (a global collection unpins the dead before it sweeps), so the pin
// bits of a free block are zero and a fresh block needs no clearing
// (clearing them faulted in 64 KiB of side table per chunk: browse 10%).

static PINS: AtomicU64 = AtomicU64::new(0);

/// The one way a reference gets into an object that is not new: `write`
/// stores `x` in a slot of `obj`. The store and the publishing it causes are
/// one step to the other tasks (`share::store`).
#[inline(always)]
pub fn store<T>(obj: Value, x: Value, write: impl FnOnce() -> T) -> T {
    if (obj.0 as usize).wrapping_sub(GATE.base) < GATE.size.load(Relaxed) && x.is_heap() {
        return store_slow(obj, x, write);
    }
    write()
}

#[inline(never)]
fn store_slow<T>(obj: Value, x: Value, write: impl FnOnce() -> T) -> T {
    let (oa, xa) = (obj.0 as usize, x.0 as usize);
    note_store(obj, x);
    if !parallel(Relaxed) {
        return write();
    }
    // An `x` that is pinned or global needs no pin.
    if !in_region(xa) || share::is_shared(&Pins::default(), x.0) {
        return traced::write(obj, x, write);
    }
    let dx = unsafe { (*owner(xa)).depth.load(Relaxed) };
    if in_region(oa) && !share::is_shared(&Pins::default(), obj.0) && !pin_all() {
        // Both are on the storing task's chain of heaps (anything else it
        // can hold is shared), where depth orders ancestors.
        let ho = owner(oa);
        if dx <= unsafe { (*ho).depth.load(Relaxed) } {
            // Only this task has what it allocates now. In a heap above, a
            // fork of it may pin `obj` while this store runs.
            let m = super::current();
            let private = !m.is_null() && std::ptr::eq(ho, unsafe { (*m).backend } as *const HeapRec);
            return if private { write() } else { store_result(obj, x, write) };
        }
    }
    // `obj` is immortal (a top-level variable), pinned, or in a shallower
    // heap than `x`: other tasks can reach `x` from now on. Objects in
    // global heaps (depth 0) are never pinned (see `Pins`, HeapTree.tla).
    pin(x);
    traced::write(obj, x, write)
}

/// Store `x` in `obj`, where it needs a pin only if `obj` has one by then:
/// both are in one heap, or will be before anyone reads the slot (the
/// result of a fork).
pub fn store_result<T>(obj: Value, x: Value, write: impl FnOnce() -> T) -> T {
    note_store(obj, x);
    traced::stores(obj, x);
    Traced::default().run(|p| share::store(p, obj.0, x.0, race_point, || traced::write(obj, x, write)))
}

/// `RVM_PIN_ALL` (property P14): in parallel mode every store publishes.
fn pin_all() -> bool {
    static P: OnceLock<bool> = OnceLock::new();
    *P.get_or_init(|| std::env::var_os("RVM_PIN_ALL").is_some())
}

/// Publish `x` to every task (as a store into a pinned object would):
/// nothing to do while no task heap exists.
pub fn publish(x: Value) {
    if parallel(Relaxed) {
        pin(x);
    }
}

/// Whether a fiber object must publish what its stack holds when it
/// suspends: task heaps exist, and the fiber is not private to the heap
/// the calling thread allocates in (another task may resume it, and a
/// local collection of this heap would not see its stack).
pub fn fiber_shared(f: Value) -> bool {
    if !parallel(Relaxed) {
        return false;
    }
    let m = super::current();
    is_pinned(f.0 as usize)
        || m.is_null()
        || !in_region(f.0 as usize)
        || find(owner(f.0 as usize)) != heap_of(unsafe { &*m }) as *const HeapRec as *mut HeapRec
}

/// Publish `x`: pin it and everything reachable from it in local heaps.
/// Nothing may be left out, also if no other task reaches it yet: who
/// publishes an object that refers to `x` later finds it pinned and looks
/// no further (PinsClosed of spec/HeapTree.tla).
fn pin(x: Value) {
    traced::publishes(x);
    Traced::default().run(|p| share::pin(p, x.0))
}

#[cfg(feature = "trace")]
#[path = "traced.rs"]
mod traced;
#[cfg(not(feature = "trace"))]
mod traced {
    use super::*;
    pub(super) use super::Pins as Traced;
    pub fn publishes(_: Value) {}
    pub fn stores(_: Value, _: Value) {}
    #[inline(always)]
    pub fn write<T>(_: Value, _: Value, write: impl FnOnce() -> T) -> T {
        write()
    }
    pub fn join(join: impl FnOnce(), _: &[u64]) {
        join()
    }
    pub fn dead(_: u64) {}
}
use traced::Traced;

/// What a pin is, to `share`: the bit in the side table, and the lists of
/// the heaps. New ones wait here for the locks of their heaps.
#[derive(Default)]
struct Pins(Vec<(usize, u64)>);

impl share::Objects for Pins {
    type Cell = AtomicU64;
    /// Global heaps (depth 0) hold no pins: only global collections touch
    /// them, and a store into one of their objects from a local heap
    /// publishes by itself.
    #[inline(always)]
    fn pin(&self, a: u64) -> Option<(&AtomicU64, u64)> {
        let local = Value(a).is_heap() && in_region(a as usize) && unsafe { (*owner(a as usize)).depth.load(Relaxed) } > 0;
        local.then(|| pin_cell(a as usize))
    }
    #[inline(always)]
    fn slots(&self, a: u64, f: &mut dyn FnMut(&AtomicU64)) {
        let mut visit = |p: *mut u64| f(unsafe { &*(p as *const AtomicU64) });
        if !object::weak::scan_weak(Value(a), &mut visit) {
            object::scan_object(Value(a), &mut visit);
        }
    }
    #[inline(always)]
    fn global(&self, a: u64) -> bool {
        in_region(a as usize) && unsafe { (*owner(a as usize)).depth.load(Relaxed) } == 0
    }
    fn pinned(&mut self, a: u64) {
        self.0.push((owner(a as usize) as usize, a));
    }
}

impl Pins {
    fn run<T>(mut self, f: impl FnOnce(&mut Pins) -> T) -> T {
        let r = f(&mut self);
        if !self.0.is_empty() {
            list_pinned(self.0);
        }
        r
    }
}

/// Put pinned objects in the lists of their heaps.
fn list_pinned(mut batch: Vec<(usize, u64)>) {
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
    /// A full collection with chunk 0 closed: early objects are listed anew.
    list: bool,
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
            .unwrap_or_else(crate::runtime::tasks::processors)
            .max(1)
    })
}

impl Marker {
    fn new(only: *mut HeapRec, list: bool) -> Marker {
        Marker { stack: Vec::with_capacity(1 << 12), only, live_large: 0, list, shared: std::ptr::null() }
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
        if self.list && early(a) {
            list_if_leaving(a);
        }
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
        let list = self.list;
        std::thread::scope(|s| {
            // Signals stay with the threads that run Scheme code.
            crate::runtime::asyncs::with_signals_blocked(|| for _ in 1..n {
                let marker = std::thread::Builder::new().spawn_scoped(s, move || {
                    let _sampled = cost::thread();
                    cost::now(cost::Doing::Collecting);
                    let sh = unsafe { &*(shp as *const Shared) };
                    let mut mk = Marker::new(std::ptr::null_mut(), list);
                    mk.shared = sh;
                    mk.work();
                    sh.live_large.fetch_add(mk.live_large, Relaxed);
                });
                if marker.is_err() {
                    // The system has no more threads: this one is idle for good.
                    sh.pool.lock().unwrap().idle += 1;
                }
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
    fn is_global(&self) -> bool {
        self.only.is_null()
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
    let closed = CLOSED.load(Relaxed);
    for b in blocks {
        let m = meta(b);
        m.owner.store(me, Relaxed);
        match m.kind.load(Relaxed) {
            K_SMALL => {
                let n: usize = live_bits(b).iter().map(|w| w.load(Relaxed).count_ones() as usize).sum();
                if check_enabled() {
                    fill_freed(b);
                }
                if n == 0 {
                    free.push((b, 1, K_SMALL));
                    continue;
                }
                live += n * GRANULE;
                if cost::on() {
                    let words = live_bits(b).iter().map(|w| w.load(Relaxed).count_ones() as usize * GRANULE);
                    cost::alive(words.enumerate().map(|(i, n)| (b - BASE + i * 64 * GRANULE, n)));
                }
                m.next.store(0, Relaxed);
                if n < GRANULES && !(closed && early(b)) {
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
                if cost::on() {
                    cost::alive(std::iter::once((b - BASE, size_of(b))));
                }
            }
        }
        g.blocks.push(b);
    }
    drop(g);
    if !free.is_empty() {
        let mut pool = POOL.lock().unwrap();
        for (b, n, k) in free {
            if closed && early(b) {
                // Its addresses are not used again.
                USED_BLOCKS.fetch_sub(n, Relaxed);
                give_back(b, n);
            } else if k == K_HUGE {
                pool.free_huge(b, n)
            } else {
                pool.free(b, n)
            }
        }
    }
    live
}

/// Clear the marks of a heap's objects, except those of early objects
/// (`keep_early`).
fn clear_marks(h: &HeapRec, keep_early: bool) {
    for &b in h.inner.lock().unwrap().blocks.iter() {
        if !(keep_early && early(b)) {
            clear_block_marks(b);
        }
    }
}

// ---------------------------------------------------------------- collections

static GLOBAL_REQ: AtomicBool = AtomicBool::new(false);
/// The next global collection traces the early objects too: `(gc)` asked.
static FULL_REQ: AtomicBool = AtomicBool::new(false);
static COLLECTOR: Mutex<()> = Mutex::new(());
static COLLECTIONS: AtomicU64 = AtomicU64::new(0);
static LOCAL_GCS: AtomicU64 = AtomicU64::new(0);
static PAUSE_NS: AtomicU64 = AtomicU64::new(0);
static LOCAL_NS: AtomicU64 = AtomicU64::new(0);
static LAST_GC_END: AtomicU64 = AtomicU64::new(0);
static LAST_PAUSE_NS: AtomicU64 = AtomicU64::new(0);

fn now_ns() -> u64 {
    schedule::elapsed().as_nanos() as u64
}

fn env_f64(name: &str, default: f64, min: f64) -> f64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default).max(min)
}

fn heap_factor() -> f64 {
    static F: OnceLock<f64> = OnceLock::new();
    *F.get_or_init(|| env_f64("RVM_HEAP_FACTOR", 4.0, 1.1))
}

/// Bytes a program may take before the next collection, for so many alive:
/// three times as many, but twice in a large heap. How long a collection
/// took does not count: equal runs collect at the same moments and need the
/// same memory.
fn headroom(live: usize) -> usize {
    ((live as f64 * (heap_factor() - 1.0)) as usize).min(live.max(LARGE_HEAP) * 2)
}

pub fn request_collection() {
    let m = super::current();
    if !m.is_null() {
        unsafe { (*m).asked = true };
    }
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
    FULL_REQ.store(true, SeqCst);
    request_collection();
}

/// How long `(gc)` waits for the other threads: they run at least as long
/// as the last pause held them, or a thread that collects in a loop would
/// leave them no time. None when no other thread runs.
pub fn owed_to_others() -> Option<std::time::Duration> {
    let until = LAST_GC_END.load(Relaxed) + LAST_PAUSE_NS.load(Relaxed);
    let owed = until.saturating_sub(now_ns());
    let run = || {
        // The handshake's lock comes first where both are held.
        let n = THREADS.lock().unwrap().len();
        hs().running(n) > 1
    };
    (owed > 0 && run()).then(|| std::time::Duration::from_nanos(owed))
}

/// The calling thread wants a local collection at its next poll, if its heap
/// has them.
pub fn request_local_collection() {
    let m = super::current();
    if !m.is_null() {
        let m = unsafe { &*m };
        let h = heap_of(m);
        if h.depth.load(Relaxed) > 0 {
            h.since_gc.fetch_max(h.budget.load(Relaxed) + 1, Relaxed);
        }
        poll_flag(thread_of(m)).store(1, Relaxed);
    }
}

/// Thread side of the safepoint protocol: the thread is at a poll with
/// its top frame published.
pub fn safepoint(tls: *mut u8) {
    if DISABLED.load(SeqCst) > 0 {
        // Collections wait for the last `gc-enable`.
    } else if GLOBAL_REQ.load(SeqCst) {
        // By this thread or another: a collection has run once `(gc)`
        // returns.
        let before = COLLECTIONS.load(SeqCst);
        while GLOBAL_REQ.load(SeqCst) && COLLECTIONS.load(SeqCst) == before {
            global_collect();
            hs().park_at_poll();
        }
    } else if parallel(Relaxed) {
        let m = vm_mutator(tls as usize);
        collapse(m);
        let h = heap_of(m);
        if h.since_gc.load(Relaxed) > h.budget.load(Relaxed) && h.children.load(SeqCst) == 0 {
            local_collect(tls as usize, m);
        }
    }
    hs().park_at_poll();
    // The collection this thread asked for has run, here or in another
    // thread.
    let m = vm_mutator(tls as usize);
    if m.asked && !GLOBAL_REQ.load(SeqCst) {
        m.asked = false;
        if AT_LIMIT.load(Relaxed) {
            (super::hooks().over_limit)();
        }
    }
}

/// How many mutator threads are registered.
pub fn mutators() -> usize {
    THREADS.lock().unwrap().len()
}

/// `f` of each; none of them ends meanwhile.
pub fn each_mutator<T>(f: impl Fn(usize) -> T) -> Vec<T> {
    THREADS.lock().unwrap().iter().map(|&tp| f(tp)).collect()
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
    let _doing = cost::during(cost::Doing::Collecting);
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
    cost::before_collection();
    let par = parallel(SeqCst);
    let threads: Vec<usize> = THREADS.lock().unwrap().clone();
    let recs: Vec<usize> = HEAPS.lock().unwrap().clone();
    let heaps: Vec<&HeapRec> =
        recs.iter().map(|&h| unsafe { &*(h as *const HeapRec) }).filter(|h| h.uf.load(Relaxed).is_null()).collect();
    if !par && !CLOSED.load(Relaxed) {
        close_early();
        FULL_REQ.store(true, SeqCst);
    }
    let closed = CLOSED.load(Relaxed);
    let full = FULL_REQ.swap(false, SeqCst) || !closed || LAST_LIVE.load(Relaxed) >= SMALL_HEAP;
    for h in &heaps {
        clear_marks(h, !full);
    }
    let mut mk = Marker::new(std::ptr::null_mut(), full && closed);
    if full {
        for a in LEAVING.lock().unwrap().drain(..) {
            LISTED[(a as usize - BASE) / GRANULE].store(0, Relaxed);
        }
    } else {
        for &a in LEAVING.lock().unwrap().iter() {
            mk.scan(a as usize);
        }
    }
    for &tp in &threads {
        (super::hooks().scan_thread)(tp as *mut u8, &mut |p| mk.visit(unsafe { *p }));
    }
    (super::hooks().scan_globals)(&mut |p| mk.visit(unsafe { *p }));
    (super::hooks().scan_tasks)(&mut |p| mk.visit(unsafe { *p }));
    let mark_start = now_ns();
    close(&mut mk);
    for &tp in &threads {
        (super::hooks().forget_fluids)(tp as *mut u8, &|v| super::WeakTracer::is_live(&mk, v));
    }
    let mark_ns = now_ns() - mark_start;
    if check_enabled() {
        let mut roots = Vec::new();
        let mut add = |p: *mut u64| roots.push(unsafe { *p });
        threads.iter().for_each(|&tp| (super::hooks().scan_thread)(tp as *mut u8, &mut add));
        (super::hooks().scan_tasks)(&mut add);
        check_marks(roots, std::ptr::null_mut());
        check_pins(&heaps);
    }
    let mut live = 0;
    for h in &heaps {
        h.inner.lock().unwrap().pinned.retain(|&p| is_marked(p as usize) || {
            unpin(p as usize);
            traced::dead(p);
            false
        });
        *alloc_of(h) = NO_ALLOC;
        let l = sweep(h);
        h.since_gc.store(0, Relaxed);
        h.budget.store(local_budget(h.depth.load(Relaxed), l), Relaxed);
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
    let end = now_ns();
    LAST_GC_END.store(end, Relaxed);
    // The next limit ends where the memory does, and a program whose live
    // data alone gets there is told (`out-of-memory`) before the system ends
    // it: in the thread that asked for this collection (`safepoint`).
    let kept = USED_BLOCKS.load(Relaxed) * BLOCK + EXTERNAL.load(Relaxed);
    KEPT.store(kept, Relaxed);
    let last = memory_limit() / 16;
    let left = memory_limit().saturating_sub(kept);
    // (Half for the heap, half for the memory outside it.)
    let most = left.max(last) / 2;
    let budget = headroom(live).max(MIN_HEAP).min(most);
    AT_LIMIT.store(left < last, Relaxed);
    GLOBAL_BUDGET.store(budget, Relaxed);
    let mut pool = POOL.lock().unwrap();
    pool.decommit(budget.div_ceil(BLOCK), end);
    pool.cap_free(most / BLOCK);
    drop(pool);
    SINCE_GLOBAL.store(0, Relaxed);
    ALLOCATING.store(0, Relaxed);
    // The same rule for memory outside the heap, apart: external bytes
    // do not widen the heap's budget, nor heap bytes the external one.
    let ext = EXTERNAL.load(Relaxed);
    EXTERNAL_BUDGET.store(headroom(ext).max(MIN_EXTERNAL).min(most), Relaxed);
    EXTERNAL_SINCE.store(0, Relaxed);
    LAST_LIVE.store(live, Relaxed);
    COLLECTIONS.fetch_add(1, SeqCst);
    PAUSE_NS.fetch_add(end - start, Relaxed);
    LAST_PAUSE_NS.store(end - start, Relaxed);
    // `after-gc-hook` runs as an async of the collecting thread.
    crate::runtime::asyncs::after_gc();
    // Its start, its end and the part that marked, in ns; then bytes: alive,
    // in the blocks that hold them, room before the next.
    cost::after_collection(|| {
        let kind = if par { "parallel" } else if full { "all" } else { "without early objects" };
        format!("{start}\t{end}\t{mark_ns}\t{live}\t{}\t{budget}\t{kind}", USED_BLOCKS.load(Relaxed) * BLOCK)
    });
    hs().resume();
    hs().leave_native();
}

/// A local collection of the calling task's leaf heap; nobody else stops.
fn local_collect(tp: usize, m: &mut VmMutator) {
    let _doing = cost::during(cost::Doing::Collecting);
    let start = now_ns();
    let h = save(m);
    *alloc_of(h) = NO_ALLOC;
    clear_marks(h, false);
    let mut mk = Marker::new(h as *const HeapRec as *mut HeapRec, false);
    (super::hooks().scan_task)(tp as *mut u8, &mut |p| mk.visit(unsafe { *p }));
    let pinned: Vec<u64> = h.inner.lock().unwrap().pinned.clone();
    for p in pinned {
        mk.visit(p);
    }
    close(&mut mk);
    (super::hooks().forget_fluids)(tp as *mut u8, &|v| super::WeakTracer::is_live(&mk, v));
    if check_enabled() {
        let mut roots = Vec::new();
        (super::hooks().scan_task)(tp as *mut u8, &mut |p| roots.push(unsafe { *p }));
        check_marks(roots, h as *const HeapRec as *mut HeapRec);
    }
    let since = h.since_gc.load(Relaxed);
    let live = sweep(h);
    // What this collection reclaimed no longer counts toward a global one.
    let freed = since.saturating_sub(live);
    let _ = SINCE_GLOBAL.fetch_update(Relaxed, Relaxed, |g| Some(g.saturating_sub(freed)));
    h.since_gc.store(0, Relaxed);
    h.budget.store(local_budget(h.depth.load(Relaxed), live * 2), Relaxed);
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

fn check_enabled() -> bool {
    schedule::get().check
}

/// Fill what a collection freed in block `b`, so that a reference to it is
/// seen at the next marking, not only once the memory has another use.
fn fill_freed(b: usize) {
    let live = live_bits(b);
    for i in (0..GRANULES).filter(|i| live[i / 64].load(Relaxed) >> (i % 64) & 1 == 0) {
        // SAFETY: a granule of the block that no object has.
        unsafe { std::ptr::write_bytes((b + i * GRANULE) as *mut u8, 0xDE, GRANULE) };
    }
}

/// With `check` in the schedule, the world stopped: what a pinned object
/// refers to is pinned or in a global heap (PinsClosed of
/// spec/HeapTree.tla). Another task may hold anything it can reach from
/// there, and only a pin tells the heap's own collection so.
fn check_pins(heaps: &[&HeapRec]) {
    let open = |w: u64| -> bool {
        Value(w).is_heap() && in_region(w as usize) && !is_pinned(w as usize) && unsafe { (*owner(w as usize)).depth.load(Relaxed) } > 0
    };
    let mut bad = 0;
    for h in heaps {
        for &a in h.inner.lock().unwrap().pinned.iter().filter(|&&a| is_marked(a as usize)) {
            let v = Value(a);
            let mut visit = |p: *mut u64| {
                let w = unsafe { *p };
                if open(w) {
                    eprintln!("[check] pinned {a:#x} (type {}) refers to {w:#x} (type {}), which has no pin", object::type_of(v), object::type_of(Value(w)));
                    bad += 1;
                }
            };
            if !object::weak::scan_weak(v, &mut visit) {
                object::scan_object(v, &mut visit);
            }
        }
    }
    if bad > 0 {
        panic!("heap check failed: {bad} references from pinned objects to unpinned ones");
    }
}

/// With `check` in the schedule: after the marking of a collection,
/// walk everything reachable from `roots` and the global roots through
/// every heap, and report objects of heap `me` (null: of any heap) that
/// were not marked, with the object that refers to them (a store that
/// missed the barrier).
fn check_marks(mut roots: Vec<u64>, me: *mut HeapRec) {
    // The objects seen: for each chunk, a bit for each granule. (The walk
    // is most of what a program does under the check.)
    let mut seen: rustc_hash::FxHashMap<usize, Vec<u64>> = Default::default();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    (super::hooks().scan_globals)(&mut |p| roots.push(unsafe { *p }));
    for w in roots {
        if Value(w).is_heap() && in_region(w as usize) {
            stack.push((w as usize, 0));
        }
    }
    let mut bad = 0;
    while let Some((a, from)) = stack.pop() {
        let bit = a % CHUNK / GRANULE;
        let word = &mut seen.entry(a / CHUNK).or_insert_with(|| vec![0; CHUNK / GRANULE / 64])[bit / 64];
        if *word >> (bit % 64) & 1 != 0 {
            continue;
        }
        *word |= 1 << (bit % 64);
        if meta(a).kind.load(Relaxed) == K_FREE {
            eprintln!("[check] {:#x} is in a free block, referred to by {:#x}", a, from);
            bad += 1;
            continue;
        }
        if (me.is_null() || owner(a) == me) && !is_marked(a) {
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
