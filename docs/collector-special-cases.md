# Collector special cases: audit and proposal

Status: accepted by the project owner 2026-12-15 (S2 confirmed, see "Decided").
Built: S1 and S3 (PR 75), S5 and S4 (PR 76), S2 (PR 79). S6 is a design
note only (see "S6 after S2"). Asked for by
the project owner: audit the heap-tree collector against principle 2 of
docs/principles.md ("make the special case the normal case") and
principle 1 ("less is more").

Scope: `rvm/src/heap/tree.rs`, `rvm/src/runtime/threads.rs`,
`rvm/src/runtime/tasks.rs`, `rvm/src/interp/fiber.rs`, at commit
8064105 (PR 73). Line numbers refer to that commit.

Every claim below was checked by reading that code. Nothing here was
measured; the costs and effects are estimates, and each item says what
to measure before it merges.

## The general path, and why it has exceptions

The general path is MPL's (architecture 10.2): one heap per task, heaps
form a tree, a task holds pointers only into its own chain of heaps or
to pinned objects, the write barrier pins on a store that points down
or across the tree, and a leaf heap is collected locally by its task.

The code actually runs two collectors side by side:

- **The shared world:** the root heap (depth 0, no parent) and the base
  heaps of worker and fiber-scheduler threads (depth `DETACHED` = 2^30,
  no parent). Collected only globally. Threads in this world share
  objects freely, without pins, even while the process is in sequential
  mode (`PAR` off, no barrier).
- **The task world:** heaps with a parent: promoted forks, and raw
  Guile threads (`call-with-new-thread`), whose heap is a child of the
  spawner's heap (`bind_mutator`, tree.rs:694-701). Collected locally,
  kept correct by pins.

Most of the fragile rules are the seams between the two worlds, plus
one more assumption: that a heap belongs to the thread that has it
installed.

## Findings

| # | Special case | Assumption it works around | Move |
|---|--------------|---------------------------|------|
| S1 | Two encodings for a global-only heap: depth 0 + null parent (root) and depth `DETACHED` (workers, fiber schedulers) | "Depth orders heaps along one chain" is false across a forest | Change the representation: every global heap has depth 0 |
| S2 | Raw threads are task heaps (children of the spawner's heap), unlike every other thread | A raw thread is a structured fork | Question the requirement: architecture 10.1 says a raw thread is the root of its own tree. Give it a global heap |
| S3 | Pins are cleared only when the last task heap merges (`TASK_HEAPS` reaches 0) | Pins mean "PAR mode is on" | Change the operation: a merge into a global heap unpins what it brings |
| S4 | Heap ownership is a convention (`alloc` is an `UnsafeCell`; `collapse` and `finish_task` stop at `m.base`) | Whoever has a heap installed owns it | Change the representation: a heap records its owner; install acquires, merge and save release |
| S5 | Finishing a stolen fork is three steps in two modules (store result, mark DONE, merge), with the order kept by comments | The caller knows the collector's ordering needs | Change the operation: one heap-module call does all three in a fixed, modeled order |
| S6 | A fiber publishes its whole stack when it suspends (`fiber_shared`) | A heap belongs to a thread, so a fiber has none | Change the representation: a fiber is a task with its own heap (architecture 10.7) |

### S1. One kind of global heap

Today there are two ways to say "collected globally only, never pinned,
a store into it publishes":

- barrier_slow, tree.rs:916-925: `if d == DETACHED { }` arm;
- pin, tree.rs:993: `|| d == DETACHED`;
- safepoint, tree.rs:1360: `depth == DETACHED || parent.is_null()`;
- the `DETACHED` constant and its comment (tree.rs:340-345).

Change: a global heap has depth 0, whether it is the main thread's or
a worker's or a scheduler's. A local heap below one has depth >= 1.

Why it is correct: the barrier consults depths only when neither object
is pinned and the target is in a local heap, and then both objects are
on the storing task's chain (disentanglement), where depth orders them.
A global object (depth 0) stored anywhere needs no pin (`hx.depth <= d`
returns); a local object stored into a global one is pinned with
`above = 0`, which skips global heaps. That is exactly what both
encodings do today. Local heaps below a detached heap get depth 1
instead of 2^30 + 1; they are compared only with heaps on their own
chain, so the change does not alter any decision.

Effect: removes 3 conditionals and one constant. No speed or memory
change expected. Risk: low. Guarantee: extend `HeapTree.tla` so global
heaps are a set rather than one root, run the existing GC-stress matrix.

### S2. Raw threads get a global heap

`bind_mutator` (tree.rs:689-710) has three branches: detached thread,
raw thread (split the spawner's heap if it is a leaf, then make the new
heap a child of the spawner's parent), main thread. `threads::spawn`
(threads.rs:146-161) publishes the thunk and fluids only for detached
threads. Workers and fiber schedulers ask for a detached heap through a
thread-local flag (`detach_next_thread`, `DETACH_NEXT`,
`%fiber-detach-next-thread!`, a patch in our copy of Fibers).

Architecture 10.1 says "each raw thread is the root of its own task
tree. They work; they are not where the speed is." The code deviates:
a raw thread is a child heap of its spawner, so it puts the process in
PAR mode for its whole life, keeps the spawner's old heap internal, and
every object it stores into shared state is pinned. M11 recorded 34
million pins in one benchmark with raw threads and fibers (from the M11
notes, not re-measured here).

Change: every thread starts in a global heap of its own. The thunk and
fluids are always published (`publish` already does nothing in
sequential mode). Only a stolen fork (`task_begin`) makes a local heap.

Also found by reading: the raw-thread branch skips the split when the
spawner's current heap already has children and then parents the new
heap to the spawner's parent, so objects in the spawner's current heap
(the thunk's captures) would not be on the new thread's chain. I found
no path where a thread runs user code in a heap that has children, so
the branch looks unreachable; it goes away either way.

Effect: `bind_mutator` has one branch instead of three; the detach flag,
its two functions, one primitive, two `if detached` blocks in
`threads::spawn` and one Fibers patch are deleted. PAR mode then means
exactly "a stolen fork is running". Speed: shared-state threaded
programs stop pinning. Cost: a raw thread's garbage is collected only
globally (stop-the-world, parallel marking), as Guile's BDW collector
does for every thread. Risk: medium. Measure before merging: an
allocating raw-thread benchmark (none exists in bench/par; add one),
the M11 raw-thread + fibers benchmark that pinned 34M objects, the
threads.test and future.test 1,000-run loops.

### S3. A merge into a global heap unpins

`merge` (tree.rs:651-661) clears pins only when `TASK_HEAPS` drops to
zero, and only in the heap that last merge went into. Pins that earlier
merges carried into other global heaps stay set: harmless, but they make
later stores pin more than needed.

A pin means "a local collection that cannot see this object's referrers
must keep it". A global heap is never collected locally, so its objects
need no pin: a store of a local object into an unpinned global object
already pins by depth (S1).

Change: when `merge` appends a heap to a global parent, it clears the
pins it brings instead of appending them. The `TASK_HEAPS == 1` branch
keeps only `PAR.store(false)`.

Effect: one special branch becomes the general rule; no stale pins.
Risk: low; the same clear runs today while global-heap threads run
concurrently. Guarantee: P12, P14, the GC-stress matrix.

### S4. Explicit heap ownership

`HeapRec.alloc` has no lock, on the rule that only the thread with the
heap installed touches it. Two bugs broke that rule:

- P15 (PR 67): `collapse` assumed "my heap is its parent's only child,
  so the parent is mine" and folded a thief's base heap into the
  maker's heap. Fix: `collapse` stops at `m.base` (tree.rs:673).
- PR 72 (TSan): `finish_task` installed the maker's heap on the thief
  after merging the base heap. Fix: stop after merging the base
  (tree.rs:778-789).

Both fixes are a test against `m.base`, and both bugs are the same
assumption: a parent heap reached by walking up belongs to me.

Change: `HeapRec` gets an `owner` field (the running task, or null).
`install` acquires it with a compare-and-swap from null, `save` before a
switch and `merge` release it. `collapse` folds only into a parent whose
owner is null or me; `finish_task` stops when the parent is owned by
someone else; `alloc_of` asserts ownership in debug and TSan builds.

Effect: the two base guards become one general test ("is it mine"),
and the next bug of this shape is an assertion failure at the wrong
install instead of a corrupted list after a later collection. Speed: one
CAS per task switch, none per allocation. Risk: medium (it touches every
install). Guarantee: add `owner` and allocation-state access to
`HeapTreeDynamics.tla` (today it models tree shape only) with the
invariant "allocation state is touched only by its owner"; turn the
P15 guard off and check the model still finds it as an ownership
violation.

### S5. Finishing a fork is one operation

`%task-finish!` (tasks.rs:701-735) stores the result (with `set_raw`
or `set` depending on whether the future is pinned), marks the future
DONE, then calls `heap::task_end`, which merges. The order is required
(after the merge the maker may collect an abandoned future) and is
documented only in a comment in tasks.rs, away from the collector code
that needs it.

Change: `heap::task_finish(future, result)` stores the result, marks
DONE and merges, in that order, in tree.rs, next to the merge it
protects; `HeapTreeDynamics.tla` models the future's state with it.
The `set_raw` / `set` branch becomes one store whose barrier sees the
merge coming (both objects end up in one heap).

Effect: removes one cross-module ordering contract and one conditional.
No speed change. Risk: low. Guarantee: tests/stress/par-seeds.sh
(abandoned forks), the spec.

### S6. Fibers have heaps (last, and only if memory allows)

A fiber allocates in its scheduler thread's heap. When it suspends,
`fiber_shared` (tree.rs:953-962, four conditions) decides whether its
stack, dynamic stack and fluids must all be published, because another
scheduler may resume it (fiber.rs:404-418). Also found by reading: a
fiber that forks splits the scheduler's heap and continues in a local
child heap; if it suspends there, the next fiber on that thread
allocates in that local heap. I did not build a failing case.

Change: a fiber is a task with its own heap (what architecture 10.7
says); suspending releases ownership (S4), resuming acquires it. No
publish on suspend.

Cost: a heap that has allocated holds at least one 32 KiB block.
100,000 fibers that each allocate a little would hold about 3 GiB.
This needs a design for small heaps (lines shared between heaps, or a
fiber starting without a block) before it is worth building. Risk:
high. Measure first: bench/fibers spawn and ping, memory per fiber.

## Results

Measured on the 4-vCPU cloud VM (noise about 10%), warm code cache.

- **S2, bench/par/threads.scm** (new: 4 raw threads, allocating, results
  consed onto a shared list under a mutex), 4 cores, 3 runs: before
  0.62 s, 37 MiB RSS, 13,352 pins, 1,180 local and 3 global
  collections; after 0.66 s, 50 MiB, 0 pins, 74 global collections.
  Optimization pass 1 kept: the global budget grows 2 MiB per thread
  beyond the first, as it already did per task heap (147 to 74
  collections). Pass 2 (8 MiB per thread): 30 collections, no faster,
  74 MiB RSS; dropped.
- **Unchanged by S1-S5:** par-map 0.16 s, futures 0.07 s, allocating
  par-map 0.69 s (4 cores); bench/fibers chain and ping within noise,
  spawn noisy (1.7-2.7 s before, 2.0-2.1 s after); a single-threaded
  allocation loop does the same 26 collections.
- **Spec:** HeapTreeDynamics.tla has heap ownership and the invariant
  `OwnHeaps`; it still finds P15 with the ownership guard off.

## S6 after S2

With S2, every fiber scheduler thread allocates in a global heap, so a
fiber's objects are global and `publish` on suspend returns at once for
them (`pin` skips depth 0). What remains of the special case is the
walk over the stack at each suspend while a stolen fork runs somewhere
(PAR on), and objects of a fiber that forked (its scheduler's heap was
split, so it continues in a local heap until the join). bench/fibers
shows no local collections and no pins.

Per-fiber heaps would give fiber garbage local collection instead of
global collections. The obstacle is size: block metadata names one
owner per 32 KiB block, so a heap that has allocated at all holds a
block. Ways to small heaps, none built or measured:
- per-line owners (1 KiB of metadata per block; the barrier's owner
  lookup becomes per line);
- a fiber starts in its scheduler's global heap and gets a heap of its
  own only when it has allocated more than a block (a second path,
  against principle 1);
- keep fibers in global heaps (today, as Guile does) and make global
  collections cheaper.

Next measurement before any of these: time spent in global collections
by fiber programs (bench/fibers spawn: 11 collections, about 300 ms of
2 s).

## Decided

- 2026-12-15, the project owner: S2 stays. They first questioned it as a departure
  from MPL (MPL has no unstructured threads, so any placement of Guile's
  raw threads goes beyond it) and weighed two alternatives:
  - **`freeze`** (architecture 10.4, extension project). Freezing alone
    saves only re-pinning: a frozen object in a local heap must still be
    pinned or copied out when another heap points to it. It pays with
    publish-by-copy, which needs the forwarding-aware `eq?` deleted on
    2026-12-08. Not measured; not scheduled.
  - **Shared objects read-only inside a new raw thread.** The child
    would cause no pins and keep local collection, but correct Guile code
    breaks: writes guarded by a mutex (the runtime cannot see what a
    mutex guards; Guile's threads.test does this) and writes inside
    libraries (GOOPS dispatch caches, `gensym`, port buffers). Possible
    later only as an opt-in kind of thread, never as the default.

## What stays

- **PAR mode.** The coordinator's analysis suggested one always-on
  barrier. The mode is one byte test that single-threaded code needs to
  pay nothing (the standing gate), and the fragility was in its
  transitions, not the test. After S1-S3 the transitions are trivial:
  PAR turns on at the first stolen fork, when nothing local is shared
  yet, and pins go away as heaps merge into global ones. Keeping it.
- **Concurrency is still hard.** None of this removes the need for
  TSan, GC stress with heap checks, the deterministic scheduler and the
  1,000-run loops; it reduces how many rules must agree.

## Order and coordination

S1, S3, S5 first (small, low risk), then S4, then S2 (needs a new
benchmark), then S6 only after a small-heap design. Each lands as its
own PR with the conditionals added and removed, per principle 2.

The M11 thread is editing the same files. Implementation waits until
M11 is done with them or agrees on an order.
