# Rust VM for Guile CPS: architecture

Status: approved 2026-12-06. Milestone 1 is done; see [milestone-1.md](milestone-1.md).
Reviewed for consistency and extended with the component architecture
(section 8) on 2026-12-06.
Revised 2026-12-06 for the parallel runtime (section 10, R12): per-task
heaps, deep immutability, heartbeat scheduling, purity inference.

## Goal

An alternate Guile implementation (Bun/JRuby style). Stock Guile's front end
(reader, psyntax expander, Tree-IL, CPS optimizer) produces CPS. We own
everything after that: a CPS-to-bytecode compiler, a bytecode format, and a
Rust VM with a modern GC. No libguile C API compatibility.

## Requirements

Every later section refers to these by number.

| #  | Requirement | Where |
|----|-------------|-------|
| R1 | Guaranteed tail calls | 3 (done in M1) |
| R2 | `call/cc` and delimited continuations | 3 |
| R3 | `dynamic-wind`, fluids, parameters, catchable exceptions | 3 |
| R4 | GC: the per-task heap tree of section 10 (MMTk was the baseline from M2 to M5; removed 2026-12-08) | 4, 10 |
| R5 | Allocation avoidance: immediate flonums first, then scalar replacement if measured gains justify it | 4 |
| R6 | Multithreading groundwork: no global lock, per-thread VM state, relaxed atomic fields, per-thread allocation buffers, safepoints, immutable literals | 5 |
| R7 | SIMD and GPU groundwork: typed pointer-free buffers behind a handle with a residency flag, per-function CPS kept at run time, array ops as a fusable expression graph | 6 |
| R8 | Differential testing against stock Guile | 7 |
| R9 | Simple, extensible component structure | 8 |
| R10 | Verification beyond examples: property-based tests per requirement, TLA+ models for the concurrency protocols | 7 |
| R11 | A JIT built into the compiler and interpreter, sooner rather than later (stencils; Cranelift until 2026-12-20) | 9 |
| R12 | Parallel runtime: structured tasks on per-task heaps, deep-immutable bit, heartbeat work stealing, purity inference, fibers, no shared hot state. Single-threaded code does not pay for it | 10 |

## The honest scope problem

The VM and compiler are the small part. Real Guile code, including `boot-9.scm`
(the core library every module needs), calls C primitives. Measured on stock
Guile 3.0.9: **878 of the 1,249 procedures in the root module are C
primitives.** Numbers (bignums, rationals), strings, chars, ports, hash tables,
structs/records, modules, fluids, syntax objects. Every one we use must be
rewritten in Rust or Scheme. That runtime is most of the work. The compiler
and VM are maybe a fifth of it.

Until M6 there was no `eval`, no REPL, no run-time macro expansion and no
loading of source at run time (decided 2026-12-06). Every file was exported
ahead of time by stock Guile, and `primitive-load-path` resolved to
pre-exported CPS. M6 added all four (see "M6 status").

## 1. CPS export (runs on stock Guile)

Verified on Guile 3.0.9: `(compile form #:to 'cps)` gives higher-order CPS as
an intmap of labeled continuations, and `unparse-cps` prints it as
s-expressions.

Guile's CPS is **not representation-neutral**. `compile-cps.scm` bakes in
Guile's object layout: vector headers as `tc7 | size<<8`, raw `word-ref`,
`scm-ref/immediate` with fixed field offsets, tc7 type tests. Consuming that
as-is would lock us into Guile's heap layout.

What `export/export.scm` does (implemented in M1):
- Removes Guile's converters for pairs, vectors, boxes, structs, strings,
  chars and atomic boxes from `*primcall-converters*`, so those reach us as
  abstract primcalls (`car`, `vector-ref`, ...). This reaches into a private
  Guile table with `@@`. It is the fragile point of the whole design.
- Runs our own lowering: `split-rec`, higher-order optimization, closure
  conversion, first-order optimization, `renumber`. It skips
  `reify-primitives` (we have our own primitive table) and
  `add-loop-instrumentation`. As built (M2.3), the bytecode backend emits
  its own safepoint polls at function entry and loop back-edges, so Guile's
  pass stays off.
- Registers effects for the high-level primcalls it keeps (`car`,
  `vector-ref`, `box`, struct and string ops) in Guile's effects analysis,
  which only knows the lowered forms. Without them each of these got
  `&all-effects` and Guile's CSE, DCE and LICM left them alone (added
  2026-12-07; a loop with repeated `vector-ref`/`car` went from 0.34 s to
  0.20 s).
- Compiles kernel and boot units as non-declarative, so `-O3` keeps the
  prelude definitions the runtime looks up by name. User programs compile
  as declarative modules, as `compile-file` does (since M4): top-level
  definitions may be inlined, called directly, or dropped when nothing
  references them.
- Guile's closure conversion still emits raw memory ops, but each carries a
  kind annotation such as `(closure . 2)`. The Rust compiler maps those to
  closure, environment and variable operations and drops header-word writes.
  No Guile tag bits reach the VM.
- Output: s-expression text, one program per top-level form. Macro
  definitions are expanded by Guile and not emitted.

Rules:
- Pin one Guile 3.0.x release (currently 3.0.12; 3.0.9 until 2026-12-19). The CPS format and the
  converter table are internal and change between releases.
- The text format is the contract between Guile and us. A binary form and a
  compiled-code cache come in M4, when `boot-9.scm` makes load time matter.

## 2. CPS to bytecode (Rust)

The compiler lives in Rust, inside the VM. It reads CPS as s-expression
values, so the same entry point works for text from stock Guile today and
for in-memory CPS from a self-hosted compiler in M6.

Target:
- Register machine: CPS variables map to frame slots.
- Liveness analysis drives slot reuse **and** stack maps: every call site
  and safepoint records which slots hold GC references. Guile's unboxed
  f64/u64/s64 slots (from `specialize-numbers`) sit in the same frame, so the
  GC cannot guess; it needs the maps.
- Compact fixed-width instructions, dispatched with a `match` loop.
  Threaded dispatch and superinstructions only when a benchmark shows the
  gain.

State after M1: one slot per CPS variable with no reuse, no liveness
analysis, **no stack maps**, 40-byte instructions, and one monolithic
`compile.rs` with no pass structure. Liveness and stack maps are a hard
prerequisite for the GC, so they are scheduled first in M2 (M2.1). The
16-byte instruction format and superinstructions stay optional tuning (M4).

## 3. VM core

- **Values:** 64-bit tagged word. Low-bit tags: fixnum (62-bit, same range
  as Guile), immediates (char, bool, `'()`, unspecified, eof), heap pointer,
  pair pointer. Since H1 of docs/memory-plan.md (2026-12-17) tag 011 marks
  a pair: the word is the address of its car plus 3, and a pair is its two
  words, car and cdr, with no header (as in Chez Scheme). `object::header`
  answers a pair's constant header, so code that dispatches on types is
  unchanged; payload word i of any object is at `object::payload(v) + 8i`
  (branch-free: `(v & !7) + 8 - ((v & 2) << 2)`). The value word of a pair
  lies in its car's 8-byte granule, so mark bits, blocks and owners are
  found from it as from any address. Pairs are never read-only nor deeply
  immutable.
- **Flonums: float self-tagging** (decided 2026-12-06;
  [Melançon, Serrano, Feeley, OOPSLA 2025](https://arxiv.org/abs/2411.16544)).
  A double keeps all 64 bits and its own exponent bits serve as the tag, so
  doubles in the chosen exponent ranges are immediate and the rest stay
  heap-boxed. It spends some of the three free 3-bit tags (011, 110, 111).
  Fixnums stay 62-bit, pointers and every existing type check are unchanged,
  and nothing is observable from Scheme. Start with the two-tag variant
  (covers the whole 32-bit float range plus zero, infinity and NaN, per the
  paper); settle the tag count by measurement. NaN-boxing was rejected: it
  narrows fixnums to about 51 bits, which differs from Guile, and taxes
  every non-float operation. M1 boxes every flonum outside
  number-specialized code; self-tagging lands with the object model in
  M2.1.
- **Calls (R1):** contiguous VM stack of frames. CPS `call` with a `ktail`
  continuation compiles to a frame-reusing tail call. Multiple values via
  `kreceive` with arity checks.
- **Delimited continuations (R2):** prompts live on a dynamic stack, as in
  Guile. `abort-to-prompt` captures by copying the stack slice above the
  prompt into a heap object; reinstating copies it back. Cost is linear in
  the captured depth.
- **call/cc (R2):** a full-stack capture through the same mechanism.
- **Constraints the copy mechanism imposes** (each one is relied on later):
  1. Nothing ever points into the VM stack. No stack-allocated objects, no
     interior pointers between frames beyond the saved frame pointer, which
     is stored as an offset.
  2. A captured slice is a heap object the GC scans with the same stack maps
     as a live stack.
  3. A captured slice holds no thread-specific pointer, so a delimited
     continuation can resume on another thread (needed by Fibers).
  4. The stack is an object separate from the thread's other state, so a
     fiber can later own its own stack and switch in O(1) instead of
     copying. Not built now; the separation is what keeps it possible.
- **dynamic-wind, fluids, parameters, exceptions (R3):** Guile implements
  the user-facing parts in `boot-9.scm` over a few VM primitives (`wind`,
  `unwind`, push/pop fluid, prompts). We implement the dynamic stack and
  those primitives. `boot-9.scm` itself does not load until M3, so M2 ships
  the needed excerpts in `runtime/prelude.scm` and M3 replaces them with the
  real file.
- **Errors from Rust primitives** must become Guile exceptions (key plus
  arguments) so Scheme code can catch them. M1 returns Rust strings.
- **Rust natives calling back into Scheme** would create a continuation
  barrier, as in Guile. Rule: natives that take Scheme callbacks are written
  in Scheme (`map` and `for-each` live in the prelude).

## 4. GC

**Current state (2026-12-08):** the heap tree of section 10 is the only
collector: non-moving, per-task heaps, Immix block and line layout.
MMTk, the never-collect `gc-leak` build, the M5.1 read barrier, `eq?`
across forwarding pointers and the rehash-after-move paths were removed
under the lean-codebase principle ([principles.md](principles.md)). The
rest of this section records how the collector was chosen.

Original target (R4): [MMTk](https://www.mmtk.io/). Checked 2026-12-06: mmtk-core
master (0.33.0) offers NoGC, MarkSweep, Immix, GenImmix, StickyImmix,
ConcurrentImmix and LXR. The crates.io release (0.32.0) does not include LXR
yet.

- Pure `Rc` does not work for Guile: mutable pairs, vectors, letrec closures
  and modules make cycles everywhere. LXR is reference counting plus
  concurrent cycle tracing, built for short pauses (PLDI 2022).
- **No plan here is pause-free.** GenImmix stops the world for nursery and
  full collections. LXR stops the world briefly and does the rest
  concurrently. A ZGC-style fully concurrent collector is not planned.
- **Order:**
  1. Immix built non-moving (`immix_non_moving`). Validates the object
     model, stack maps and root finding without stale-pointer bugs.
  2. GenImmix (copying nursery). Requires everything in "what moving
     requires" below.
  3. The per-task heap tree of section 10 (M5), our own collector behind
     the same `heap` interface. MMTk stays as the baseline build.
  4. LXR only as the fallback if the heap tree fails its gate (10.10). It
     is in mmtk-core 0.33.0; its maturity outside OpenJDK is unverified.
- **What moving requires** (missing from the first version of this plan):
  - An object model MMTk can lay out and scan: header word plus inline
    fields. The M1 `Obj` enum owns Rust `Box`/`Vec` memory and is matched
    directly all over `prims.rs` and `vm.rs`; it has to go behind an
    accessor boundary first (M2.1).
  - A rooting rule for primitives: a primitive either never allocates, or
    keeps its live values in rooted handles across any allocation.
    **As built (M2.3): not needed.** Allocation never collects; it may
    over-commit (MMTk `allow_overcommit`) and only requests a collection,
    which runs at the next safepoint poll (function entry or loop
    back-edge). Primitives therefore never see a moving GC mid-call.
  - No address as identity: `eq?` hash tables and the top-level variable
    table (keyed by symbol address in M1) need a stored hash or rehash on
    move. Symbols can live in a non-moving space.
  - Weak references, guardians and finalizers. `boot-9.scm` uses weak
    tables and guardians, and off-heap buffers (section 6) need finalizers.
- Cost: a write barrier on every heap store.

**Allocation avoidance (R5).** Counted 2026-12-06, at Guile optimization
level 2:

| Program | Run-time allocations | Type | Removed by self-tagged flonums | Removable by per-function escape analysis |
|---------|----------------------|------|--------------------------------|-------------------------------------------|
| fib, tak, fpsum, sieve | about 5 each | | | |
| mandel | 28.3M | flonums | all | |
| nbody | 10.4M | flonums | all | |
| floatlist | 7.0M | 5.0M flonums, 2.0M pairs | 5.0M | 0 |
| deriv | 9.8M | pairs | 0 | 0 |
| nqueens | 5.1M | pairs | 0 | 0 |
| points | 3.0M | vectors | 0 | 0; all 3.0M after level-3 inlining |
| cpstak | 47,706 | closures | 0 | 0 |

Limits: six of these programs were written to stress one pattern each, so
the shares are not representative. The last two columns come from reading
the code and Guile's CPS, not from running an analysis.

What follows from it, in order of payoff:
1. **Self-tagged flonums** (section 3). Flonums are 69% of the allocations
   above. Guile's unboxing stops at function boundaries and at data
   structures; self-tagging covers both with no analysis.
2. **Guile optimization level 3.** It inlines across top-level definitions,
   which is what makes objects die inside one function. The VM runs it since
   commit f00414f (29 of 29 tests at both levels; the exporter now compiles
   prelude and program as one unit). Level 3 by itself removes no
   allocation: every count in the table is the same at level 3, and Guile
   has no scalar replacement. One regression at level 3: `fpsum` goes from
   1 flonum to 100M. Cause (found in Guile's own CPS, not the VM): the loop
   is inlined into the top-level unit with `display` at its exit, and Guile
   places the `f64->scm` box of the accumulator at the loop head, so it
   boxes every iteration although the box is used only after the loop.
   Stock Guile runs the same CPS. Fix belongs in our pass pipeline: sink a
   box whose only uses are outside the loop to the exit edge. Self-tagged
   flonums make that box free in any case.
3. **Escape analysis with scalar replacement** (fields become slots), as a
   pass on first-order CPS. Per function, at level 2, it removes nothing in
   the table: pairs and closures are returned, stored or passed to calls.
   At level 3 `points` becomes one function and its 3.0M vectors become
   removable. Decided 2026-12-07: not built in M4 (measurement below).
   - Not stack allocation: that would break constraint 1 in section 3.
   - Continuation rule: a mutable object may be scalar-replaced only if no
     call that could capture a continuation happens during its lifetime. A
     re-entered continuation would otherwise see a private copy of state
     that must be shared. Immutable objects have no such limit.
4. **A generational nursery** (R4) makes whatever is left cheap: lists and
   closures that escape their function but die young.

**M4 measurement** (2026-12-07, level 3, the 55 r7rs-benchmarks programs
that finish):
- Allocation is dominated by 2-word objects (pairs) in every list program
  (deriv, divrec, nqueens, mperm, browse, destruc, primes: 160M to 620M
  each), built to be returned or stored. cpstak allocates 600M closures
  passed as continuations; ctak and fibc allocate captured continuations.
  None of these is removable by per-function escape analysis.
- Collection, not allocation, is the cost: before the M4 sizing fix,
  mperm spent 7.2 s of 13.8 s paused, earley 3.4 s of 7.3 s, read1 2.2 s
  of 8.9 s (a leak: a strong source-property table). Tracing a large live
  set of linked lists runs at 400 to 800 MB/s.
- GenImmix and StickyImmix were slower than non-moving Immix on both
  mperm (27.7 and 17.3 s vs 12.5 s) and earley (10.4 and 7.0 s vs 6.5 s):
  the long-lived data survives, and the write barrier costs.

Heap sizing: after a global collection the program may take three times
what is alive before the next (`RVM_HEAP_FACTOR` - 1), but only twice in a
heap with more than 128 MiB alive, and always 2 MiB (it was 8 MiB while
every collection traced the modules; see "Early objects" below). How long a
collection took does not count, so equal runs collect at the same moments
and need the same memory, and a change in either is the work of the change
that is measured. (Until 1.1.7 the program got less, twice and once what is
alive, and up to double that after a long pause; docs/memory-plan.md has
both rules compared.) Pages in use include fragmented
Immix blocks, which non-moving Immix cannot compact: graphs keeps about
600 MB resident where Guile needs 58 MB, and mperm and earley run in about
2.3 GB (Guile: 0.7 and 1.1 GB).

Early objects: a program with little alive of its own still has 640 KiB
of modules (module tables, procedures, classes), and tracing them was
nearly all of its collection: 0.5 ms of 0.6. What the first collection
finds alive in chunk 0, the first 4 MiB of the heap, therefore stays.
Nothing more is allocated in chunk 0, its objects keep their marks, and
while the heap is small (under 4 MiB alive) a collection starts from the
roots and from the early objects that point out of chunk 0. The write
barrier lists those: it compares the object with a gate, an address and a
size in memory, which covers chunk 0 in sequential mode and everything in
parallel mode, so a store costs one path in both. A collection of such a
heap takes 0.1 ms, which pays for headroom of 2 MiB instead of 8. `(gc)`
and every collection of a larger heap trace the early objects too, so a
dead one keeps at most 4 MiB alive. Objects whose type keeps values
outside the heap (a fiber's stack) are always listed. `RVM_SCHEDULE=check`
fills what a collection frees, walks everything reachable after each collection and reports what was not
marked. A generational collector for all sizes of heap was built and
measured before this one: it saved no memory (docs/memory-plan.md).

Free blocks go back to the system (H3 of docs/memory-plan.md): at the end
of a global collection, blocks that have been free at the end of every
collection for a second and not taken since are `madvise`d away, except
as many as the next budget may fill. The delay keeps a program that
empties and refills blocks from faulting their pages in again at every
cycle (a one-cycle delay did: browse took 25 times the faults, array1 and
deriv lost 30%); the budget keeps a growing heap from doing so. MemBalancer's square-root rule was measured against
the rule above and lost (docs/memory-plan.md, section 5).

Code from the compiled-code cache is decoded lazily (B1 of
docs/memory-plan.md): loading checks the file's checksum and reserves the
function ids of its units, no more. Every id not read yet shares one
function, whose only instruction is `I::Decode`. Its first run reads the
function from the still-mapped file, makes the literals and cells the
function is the first to use, and installs it; whatever looks at a
function that may not have run (the JIT, names, arity, effects) asks for
`code::full(id)`. `hello` needs 208 of the 2,361 functions that boot
loads: reading only those, instead of a header and all constants for each,
took it from 13.6 to 9.4 ms and from 16.6 to 13.4 MB (2026-12-22).

What few functions are ever asked for stays in the file: debug tables,
effects (`Func::eff`) and stack maps (`Func::maps`) are references into the
mapped bytes, read there on first use. Stack maps are written the way they
are searched. A process that ran Hoot's compiler five times takes 173 MB
instead of 205 (2026-12-25).

## 5. Multithreading groundwork

Guile semantics: native threads sharing one mutable heap, mutexes, atomic
boxes, per-thread fluids and parameters, futures and `par-map`. Data races
are the programmer's problem, as in Guile. The VM's rule is that a race must
never corrupt VM memory. So every store of a pointer into the heap has
release order (`object::set`, `publish` in `stencils.rs`): a thread that
finds a new object finds it filled in, also on AArch64, which reorders
plain stores. `object::init` is for objects no other thread can reach yet.

Built into the core (R6):
1. **No global lock.** Per-thread VM state: stack, frames, registers,
   dynamic state. Shared state (symbol table, modules, top-level variables,
   function table) sits behind an `Arc` and uses concurrent structures.
2. **Relaxed atomic fields** in mutable objects (pairs, vectors, variables,
   closures). A load or store compiles to the same instruction as a plain
   one on x86 and ARM; the GC write barrier is the extra cost, not the
   atomic.
3. **Thread-local allocation buffers** (MMTk gives one per mutator).
4. **Safepoint polls** at loop back-edges and calls, for GC handshakes and
   asynchronous interrupts. Guile's `add-loop-instrumentation` pass marks
   the back-edges.
5. **Immutable literals.** Constants are read-only and shared freely.
6. **Blocking primitives leave the safepoint protocol.** A primitive that
   can block (I/O, mutex wait, sleep) marks its thread as "in native" so a
   GC does not wait for it. Added in this review.

Status after M1, checked against the code:
- Item 2: done for pairs, vectors, variables and closures. Strings use a
  per-object `Mutex`, which is safe but not the final design.
- Item 5: **not done.** Literals are ordinary mutable objects; nothing
  rejects `set-car!` on one. Needs a read-only bit in the object header
  (M2.1).
- Item 1: partial. The symbol table is process-wide behind a `Mutex`.
  `Globals` and the function table still live inside `Vm`.
- Items 3, 4 and 6: come with the GC (M2.3).

This section is the compatibility layer: raw Guile threads on the MMTk
baseline. Where the speed comes from is section 10: structured tasks on
per-task heaps, heartbeat work stealing, purity-driven automatic
parallelism, fibers with one stack each, and data-parallel array kernels.

## 6. SIMD and GPU groundwork

Scheme code never runs on a GPU or in SIMD lanes; array kernels do. The core
prepares for that (R7), and the backends belong to the "extend Guile"
project.

1. **Arrays are typed, contiguous, aligned buffers behind a handle.** The
   heap object holds no Scheme pointers. The data lives off the GC heap, so
   the GC never scans or moves it, and the handle can later point to device
   memory. This needs finalizers (section 4).
2. **Residency flag and version on each buffer** (host, device, or both).
   When Scheme reads a buffer that lives on the device, the VM copies it
   back. Cost: one indirection and one flag test per access from Scheme,
   unless hoisted out of loops. Bytevectors share the storage type; only
   buffers created by the array API can ever be device-resident.
3. **Keep each function's CPS after bytecode compilation** (parsed lazily,
   from the retained serialized form, so it costs little memory). A lambda
   passed to an array `map` can later be compiled to a kernel from it.
   Correction to the first version: that CPS is **not** already typed. Guile
   unboxes only what it can prove, and a lambda with untyped parameters has
   generic arithmetic. The kernel compiler needs its own specialization
   pass, seeded with the array's element type.
4. **Array ops as an expression graph** (map, reduce, scan, broadcast,
   gather) instead of opaque Rust calls, so chains fuse into one kernel.
   Its shape is fixed in section 8.4.

Extension only: GPU backends (wgpu for portability, CUDA for speed), the
kernel compiler, and the user-facing array API.

## 7. Verification

Three layers. None of them is a proof of the Rust code; section 7.4 says
what stays uncovered.

### 7.1 Differential oracle (R8)

- Run the same program on stock `guile` and on our VM and compare stdout and
  exit status. Every test is a `.scm` file with no expected output to
  maintain. Error message text on stderr is not compared.
- **Corpora, in order:** our own small programs, then R7RS test suites, then
  Guile's `test-suite/tests/*.test` (needs most of the runtime), then the
  r7rs-benchmarks (Gabriel/Larceny set), which also gives speed numbers
  against Guile.
- **GC stress mode** (from M2.3): `RVM_SCHEDULE=/N=gc` (docs/lab.md)
  collects at every Nth poll (allocation never collects, see section 4); the
  whole differential set and properties P4, P5 and P10 run under it.
- **Per-pass dumps:** every compiler stage can print its output (section
  8.3), so a wrong result can be bisected to a pass.

### 7.2 Property-based tests (R10)

A generator written in Rust (`proptest`, for shrinking) emits Scheme
programs that terminate and are deterministic. Each property runs many
generated programs. The generator grows with the milestones; the tests are
only as good as it is.

| #  | Property | Requirement | From |
|----|----------|-------------|------|
| P1 | A tail-recursive loop of N iterations runs at constant stack depth, for any N | R1 | M2.1 |
| P2 | Random programs with prompts, aborts, `call/cc` and re-entry print the same as stock Guile | R2 | M2.2 |
| P3 | Every `dynamic-wind` entry has a matching exit in the VM's wind trace, under any mix of aborts and re-entries, and the trace equals stock Guile's | R3 | M2.2 |
| P4 | Same output with GC stress on and off, for every generated program | R4 | M2.3 |
| P5 | Random allocate, mutate, drop and collect sequences leave the heap equal to a simple model heap (reachable objects and their fields) | R4 | M2.3 |
| P6 | Each compiler pass on versus off gives the same output | R5, R9 | M2.1, every new pass |
| P7 | Slot allocation: no two variables that are live at the same point share a slot; every live reference slot is in the stack map; words, doubles and values go only where an operation takes them | R4 | M2.1 |
| P8 | Thread programs with schedule-independent results print the same as stock Guile, under a seeded random scheduler | R6 | M3.2 |
| P9 | Arrays: fused equals unfused, and every backend equals the scalar fallback. Exact for `map`; a reordered float `reduce` is compared with a fixed order or a tolerance | R7 | extension |
| P10 | Interpreter and JIT give the same output for every generated program, with GC stress on and off | R11 | M2.4 |

### 7.3 TLA+ models (R10)

For the concurrency protocols, where random testing is weakest. Each model
is checked exhaustively by TLC within stated bounds (for example 3 threads,
4 objects). A model verifies the design, not the code.

| Spec | Models | Safety | Liveness | Before |
|------|--------|--------|----------|--------|
| `Safepoint.tla` | GC requests a stop; threads poll; blocking primitives are "in native" | No mutator runs during a pause; a thread returning from native waits for the pause to end | Every requested pause starts; every thread resumes | M2.3 |
| `Intern.tla` | Concurrent symbol interning and collection | One symbol per name at a time | Every intern returns | M3.2 |
| `CodeTable.tla` | Append-only function table with concurrent readers and redefinition | A reader never sees a partly installed function; ids are never reused | | M3.2 |
| `Continuation.tla` | A captured slice handed between threads (Fibers) | At most one thread runs a one-shot slice at a time; a multi-shot slice is never mutated in place | | M3.2 |
| `Residency.tla` | Buffer host/device/version transitions with concurrent readers and writers | No read returns data older than the last completed write | A pending sync completes | M3.3 |
| `Asyncs.tla` | Marks from other threads (work, notice, poll flag and wake as separate steps); polls; the runner; async bodies that poll, sleep, block asyncs or leave non-locally | A thread never sleeps on work it may run; work it may run is always announced for the next poll | Pending work is taken unless the thread blocks asyncs | M8 |

`HeapTree.tla` and `Heartbeat.tla` for the parallel runtime are listed in
section 10.9, with properties P11 to P15.

Not modeled: MMTk's own barrier and marking protocols. That is their code.

Keeping model and code in sync:
1. Specs live in `spec/`, and CI runs TLC on every change.
2. **The spec is written first.** Each "Before" column entry means the
   model passes before the Rust is written.
3. Each spec lists the Rust functions that implement its actions, and those
   functions carry a comment naming the spec. A change to one without the
   other fails review.
4. The same protocols get a Rust test under a deterministic scheduler
   (`loom` or `shuttle`) that explores interleavings of the real code and
   asserts the spec's safety invariants. This is the bridge from model to
   code.
5. Later, if drift shows up anyway: log protocol events in debug builds and
   check the traces against the spec with TLC.

### 7.4 What stays unverified

- That the Rust matches the models, beyond what rule 4 explores.
- Thread interleavings outside the models' bounds and outside the schedules
  the tests try.
- `unsafe` code in general. Run the Rust test suite under Miri and
  ThreadSanitizer where they apply; they do not cover everything.
- Pause times and speed. Those are benchmarks, not properties.
- Anything the program generator cannot produce.

## 8. Component architecture

### 8.1 Where dataflow fits, and where it does not

Dataflow here means: stages with explicit inputs and outputs, immutable data
between them, no hidden shared state.

| Part | Dataflow? | Why |
|------|-----------|-----|
| Compiler (CPS in, bytecode out) | Yes | A chain of pure stages over immutable per-function IR. After closure conversion, functions are independent units. |
| Compiler analyses (liveness, escape, types) | Yes, literally | They are dataflow problems over the CPS graph. One fixpoint solver serves all three. |
| Array expression graph | Yes, natively | A lazy DAG of array ops. Fusion, chunked multicore scheduling and device placement are graph rewrites. |
| Futures, `par-map`, Fibers | Partly | Task graphs on a scheduler. Library level, not core structure. |
| Interpreter loop | No | Control flow, a stack discipline, first-class continuations and tail calls. A dataflow or graph-reduction interpreter is slower and has no natural stack slice to capture. |
| Object model and heap | No | Guile semantics are shared mutable objects with identity (`set-car!`, `eq?`). That is the opposite of values flowing through stages, and it is not ours to change. |
| Runtime library (the 878 primitives) | No | Plain functions. This is most of the project's work, and dataflow does nothing for it. |
| Module system, dynamic state | No | Shared mutable namespaces by definition. |

Verdict: dataflow is the right structure for the compiler and the array
engine. It is the wrong structure for the VM core and irrelevant to the
runtime library, which is the bulk of the work. Those parts get a different
style: a microkernel with plugins (8.2). No dataflow framework, actor system or channel runtime is
needed anywhere: the compiler pipeline is function composition, and the
array graph is a small data structure.

### 8.2 Microkernel and plugins

For everything dataflow does not fit. The kernel is small, closed and
hand-tuned. Everything else registers with it through three tables and
never gets edited into it.

**What "plugin" means here:** a Rust module in the same binary that
registers itself at start-up. Not a dynamically loaded library. Loading
code at run time needs a stable binary interface, which is the C API
problem this project chose not to have.

**The test for kernel membership:** a part is kernel only if the
interpreter loop, the compiler backend or the GC must know its layout or
its protocol to be correct or fast. Everything else is a plugin, however
important it is.

| Part | Kernel or plugin | Reason |
|------|------------------|--------|
| Value word: tags, fixnums, immediates, self-tagged flonums | Kernel | Every instruction decodes it |
| Object header and type-descriptor table | Kernel | The GC and `eq?`/`equal?`/printing dispatch on it |
| Pairs, closures, variables and boxes, vectors, symbols | Kernel | The bytecode has inline instructions for them; closure conversion and the calling convention depend on their layout |
| Interpreter loop, calling convention, tail calls | Kernel | R1; the hot path |
| Stack, frames, prompts, continuations, dynamic stack (winds, fluids) | Kernel | R2, R3; the constraints in section 3 hold only if one component owns the stack |
| Bytecode format, code table, stack maps | Kernel | Contract between backend, interpreter and GC |
| Heap interface: allocation fast path, write barrier, roots, handles, weak references, finalizer queue | Kernel | Inlined into the interpreter and into every primitive |
| Thread state and the safepoint protocol | Kernel | R6; modeled in `Safepoint.tla` |
| Primitive registry (the table, not its rows) | Kernel | The interpreter calls through it and the compiler reads it |
| CPS reader, pass manager, bytecode backend | Kernel | Nothing runs without them |
| Liveness analysis and slot allocation | Kernel | Stack maps depend on them, so GC correctness does |
| The collector itself (the heap tree) | Neither: kernel code behind the heap interface | Barriers and allocation are inlined, so it cannot be a run-time plugin |
| Numeric tower beyond fixnum and flonum (bignums, rationals, complex) | Plugin | Reached only through arithmetic slow paths |
| Strings, chars, symbols' string operations | Plugin | Primitives over a registered type |
| Hash tables, including weak ones | Plugin | Uses the kernel's hash and weak-reference services |
| Structs, records, vtables | Plugin, first candidate for promotion | `boot-9.scm` leans on them; promote if a benchmark says so |
| Ports and I/O, POSIX, regex | Plugin | Blocking primitives over registered types |
| Threads API: mutexes, condition variables, atomic boxes, futures | Plugin | Built on the kernel's thread state and safepoints |
| Bytevectors, SRFI-4, array buffers | Plugin | A registered type with a finalizer |
| Array engine: expression graph, kernel backends, GPU | Plugin, with its own plugins (`KernelBackend`) | 8.4 |
| Optimization passes (escape analysis, specialization) | Plugin | Entries in the pass list |
| JIT (section 9), kernel compiler | Plugin | Add entries to the code table |
| JIT groundwork J1 to J6 (section 9) | Kernel | Frame, thread-state and code-table contracts that native code relies on |
| Module system, exceptions, `dynamic-wind` wrappers, `boot-9.scm`, prelude | Scheme code | Runs on the primitives; not Rust at all |
| Allocation counters, per-pass dumps, test harness | Plugin or tool | Never on the default hot path |

**The three registration tables.** These are the whole plugin interface.

1. **Types.** A descriptor per heap type: name, size, `trace` (which
   fields hold references), optional `finalize`, `equal`, `hash`, `print`.
   Registering returns a type id that goes in the object header. A GPU
   buffer is a new descriptor, not a kernel change.
2. **Primitives.** A row per procedure: name, arity, function, flags
   (`pure`, `allocates`, `blocks`), and later argument and result types.
   Declared once; the interpreter dispatches through the row and the
   compiler reads the flags.
3. **Passes.** A named pass or analysis and its place in a tier's list.

**Services the kernel offers plugins:** allocate an object of a registered
type, read and write fields through the barrier, hold values in handles,
register a finalizer or a weak reference, enter and leave the "in native"
state, raise a Guile exception, look up a function's CPS.

**Rules.**
1. The kernel never names a plugin. `driver` holds the list of plugins and
   calls each one's `register`.
2. A plugin depends on the kernel and on plugins it declares, nothing else.
3. The tables are filled before the first thread starts and are read-only
   afterwards. Lookups need no lock (R6).
4. A plugin primitive never calls back into Scheme. Procedures that take
   Scheme callbacks are written in Scheme (section 3).
5. **Indirection stays off the hot path.** Kernel types are handled by
   inline instructions and never go through a descriptor. A primitive call
   is one indirect call through a precomputed table index, which is what M1
   already does. Descriptor calls happen in the GC's trace, printing,
   `equal?` and hashing only.
6. **Promotion is explicit.** If a plugin type or primitive proves hot, it
   moves into the kernel with an inline instruction, in its own change, with
   the benchmark that justifies it. The reverse move is allowed too.

**Costs, stated plainly.**
- One indirect call per traced plugin object in the GC, and per `equal?`
  or hash of one.
- The services list is an internal API that has to stay stable enough for
  about 878 primitives to be written against it. Getting it wrong early
  means rewriting primitives. It is the first thing M2.1 has to settle.
- The kernel is still large: this table puts roughly the whole M1 code
  base in it. The microkernel label constrains where growth goes (M3's
  runtime is all plugins); it does not make the core tiny.

State after M1: the primitive table exists, without flags, in one file.
There is no type table: `Obj` is a closed Rust enum, so adding a type means
editing the kernel. M2.1 replaces it.

### 8.3 Components

```mermaid
flowchart TD
    guile["stock Guile"] -->|"export/export.scm"| text["CPS text"]

    subgraph K["KERNEL"]
        subgraph KC["compiler core (dataflow)"]
            ir["ir: reader + parser"]
            pm["pass manager<br/>+ liveness, slot allocation"]
            backend["backend: stack maps, bytecode"]
            ir --> pm --> backend
        end
        code[("code table<br/>shared, append-only")]
        subgraph KV["VM core (not dataflow)"]
            interp["interp, one per thread:<br/>loop, stack, continuations, dynamic stack"]
            object["object: value word, header,<br/>pairs, closures, vectors, symbols"]
            heap["heap interface: alloc, barrier,<br/>roots, handles, weak refs, safepoints"]
            interp --> object --> heap
        end
        subgraph REG["registries (read-only after start-up)"]
            treg["type descriptors"]
            preg["primitives"]
            passreg["passes"]
        end
        backend --> code --> interp
        pm --- passreg
        interp --- preg
        object --- treg
    end

    text --> ir
    heap --> tree["heap tree<br/>(section 10)"]

    subgraph P["PLUGINS (register at start-up)"]
        lib["runtime libraries:<br/>numbers, strings, hash tables,<br/>structs, ports, threads API"]
        bufs["buffers: bytevectors, SRFI-4"]
        opt["optimization passes:<br/>escape analysis, specialization"]
        arrays["arrays (later): expression graph<br/>+ KernelBackend plugins (SIMD, GPU)"]
        jit["JIT: stencils (copy and patch)"]
    end

    P ==>|"register types, primitives, passes"| REG
    jit -.->|"adds native code"| code

    scheme["Scheme code: prelude, boot-9.scm,<br/>modules, exceptions"] -->|"compiled like user code"| text
```

One crate, one module (or directory) per component. Split into crates only
when build time or reuse demands it.

| Component | Kernel or plugin | Owns | Interface | Extension point |
|-----------|------------------|------|-----------|-----------------|
| `export` (Scheme) | Outside (runs on Guile) | Guile-side lowering | CPS text format, primitive name list | New Guile release: this file only |
| `ir` | Kernel | CPS types, parser | `Program` values, dropped once compiled | A compiler that needs a function's CPS later reads it from the code cache |
| `passes` | Manager, solver, liveness: kernel. Other passes: plugins | Fixpoint solver, analyses, CPS-to-CPS transforms | `Pass: Function -> Function`; `Analysis: Function -> Facts` | Add a pass to the list |
| `backend` | Kernel | Slot allocation, stack maps, bytecode emission | `Function -> Code` | Another emitter reuses the slots and stack maps (JIT, section 9) |
| `code` | Kernel | Shared function table, constants, stack maps | Append, lookup by id; concurrent | New code kinds (native, kernel) |
| `interp` | Kernel | Dispatch loop, calls, continuations, dynamic stack | `run(thread, closure, args)` | None wanted: keep it small and closed |
| `object` | Kernel (mechanism and core types). Other types: plugins | Value tagging, header, core layouts, type-descriptor table | Typed accessors and constructors; the only code that knows core layouts | Register a type descriptor |
| `heap` | Kernel interface; the collector is the heap tree | Allocation, write barrier, roots, safepoints | `alloc`, `barrier`, `safepoint`, handles | None |
| `runtime` | Registry: kernel. Rows: plugins | Primitives | Table rows: name, arity, function, flags | Add a row |
| `arrays` | Plugin | Buffers, expression graph, kernel backends | 8.4 | `KernelBackend` implementations |
| `driver` | Wiring: holds the plugin list | CLI, wiring | | |

Rules that keep it simple:
1. **Dependencies point one way:** `driver -> ir, passes, backend -> code ->
   interp -> runtime, arrays -> object -> heap`. Nothing below `backend`
   knows CPS exists, except `arrays`, which asks for a function's CPS by id.
   The compiler side uses `object` only for constants.
2. **Only `object` knows layouts; only `heap` knows the collector.** This is
   what made the GC swap (MMTk to the heap tree) a local change. M1
   violates it: `Obj` is matched directly in `prims.rs` and `vm.rs`.
3. **The pass list is data.** A tier is a list of passes: a short list for
   fast loading, a longer one for hot functions. Every pass can dump its
   output.
4. **Primitive flags carry what other components need to know:**
   `ALLOCATES` (rooting rule and safepoints, section 4), `BLOCKS`
   (section 5, item 6), and what the effect analysis (10.6) asks: `PURE`,
   `READS_STATE`, `writes(i)`, `COMPARES`, `FRESH`. No other component
   keeps a list of primitives with a property: a new row says all of it.
5. **Per-thread state is one struct, shared state is another**, and the
   stack is a separate object inside the per-thread one (section 3).
6. **An instruction and an operation each have one description.** What an
   instruction reads, writes and jumps to is in `I::operands_mut` and
   `I::target_mut` (`code/bytecode.rs`), with what each operand holds: a
   value, a machine word or a double (`Rep`). Both parts of the JIT, the
   backend and the debugger derive their facts from it. What a primcall is
   (its instruction, whether it stores, the generic behind it) is a row of
   `ir/ops.rs`; which variables hold words, and so stay out of stack maps,
   follows from the row. A primcall without a row is a primitive of the
   registry. With `RVM_CHECK=1` the backend refuses code that uses a word
   where a value belongs, or the reverse.
7. **Calls and stopped frames each have one owner.** What to do with a
   callee that is no closure is decided in `interp/call.rs`, for the
   interpreter and for native code. What a frame waits for, and so how it
   goes on and which of its slots are live, is a `Waits`
   (`code/bytecode.rs`), written into its return address and read back from
   it; nothing else looks at the bits.

How each requirement lands:

| Requirement | Component | Mechanism |
|-------------|-----------|-----------|
| R1 tail calls | `backend`, `interp` | `ktail` call reuses the frame |
| R2 continuations | `interp`, `object` | Stack slice copied into a heap object; constraints 1 to 4 in section 3 |
| R3 dynamic-wind | `interp`, `runtime` | Dynamic stack plus primitives; Scheme code from `boot-9.scm` |
| R4 GC | `heap`, `object`, `backend` | Heap tree; stack maps from liveness |
| R5 allocation avoidance | `passes` | Escape analysis and scalar replacement as passes on the shared solver |
| R6 threads | `interp`, `code`, `heap` | Per-thread struct, shared append-only code table, TLABs, safepoints |
| R7 SIMD/GPU | `ir`, `arrays` | Buffers; expression graph |
| R8 differential tests | `driver`, `passes` | Same CLI as `guile`; per-pass dumps |
| R10 verification | `tests/`, `spec/` | Program generator and properties (7.2); TLA+ specs (7.3) |
| R11 JIT | `jit` plugin, `code`, `interp` | Stencils on VM frames; entry-point swap in the code table (section 9) |
| R12 parallel runtime | `heap`, `interp`, `object`, `passes`, `sched` (new) | Heap tree, deep bit, heartbeat scheduler, effect summaries (section 10) |
| R9 extensibility | all | Three registries (8.2) and the extension points in the table above |

### 8.4 Array expression graph

The one place where dataflow is the runtime model.

- **Nodes:** `source(buffer)`, `map(fn, inputs...)`, `reduce(fn, init,
  input)`, `scan`, `broadcast`, `gather`. Each node has an element type and
  a shape. `fn` is a function id.
- **Lazy:** an array operation returns a node, not a buffer. The graph is
  forced when Scheme reads an element, prints the array, or passes it to
  code that is not an array operation.
- **Fusion** is a rewrite before forcing: `map` of `map` becomes one `map`,
  `reduce` of `map` becomes one loop.
- **Backends** implement one trait, `KernelBackend: (fused node, inputs) ->
  buffer`. Order of arrival: scalar loop calling the interpreter (always
  correct, the fallback), compiled scalar kernel, SIMD, multicore chunks,
  GPU. The residency flag decides where inputs are and where the output
  goes.
- **Limits, stated up front:**
  - Only `pure` functions can be deferred. A lambda with side effects runs
    eagerly, in order, through the scalar fallback.
  - Buffers are mutable in Guile. Writing to a buffer that has pending
    readers forces them first. The buffer version (section 6) detects this.
  - Errors inside a kernel surface when the graph is forced, not where the
    operation was written.
  - Stock Guile's own array procedures (`array-map!`, SRFI-4 accessors)
    stay eager, so differential tests are unaffected. The lazy graph is
    reachable only through the extension API.

### 8.5 What changes in the M1 code

The M1 code is about 4,500 lines in a flat crate. It already has the reader,
parser, bytecode and interpreter as separate files. Three refactors bring it
in line, all in M2.1, before any new feature. The plugin interface
comes first, because every later primitive is written against it:
1. Replace the closed `Obj` enum with a header plus type descriptors
   (`object`), put allocation behind `heap`, and settle the kernel services
   that plugins use (8.2). Split `prims.rs` into plugin modules and add the
   primitive flags.
2. Split `compile.rs` into liveness analysis, slot allocation and emission,
   with the pass list in between (empty at first).
3. Move `Globals` and the function table out of `Vm` into a shared struct
   behind `Arc`.

## 9. JIT

A baseline JIT built by copy and patch (stencils), on x86-64 and AArch64
(Linux and macOS).
History: a Cranelift JIT from M2.4 (2026-12-07) to 2026-12-20, replaced
by this one: about 100x less compile time and 3 to 8x
less peak memory on large programs, for code 1.18x slower by geometric
mean over sets A and B (measurements in PR 109 and its results doc).

**Design**
- **Native code runs on the VM's own stack and frames.** Same frame
  layout, same slots, same stack maps as the interpreter, as in Guile's
  JIT. Continuations, tail calls, GC scanning and safepoints have one
  implementation, and either tier can call or resume the other.
- **Baseline first.** It compiles what the bytecode says: no type
  feedback, no deoptimization. One speculative step sits on top: tier 2
  (below) inlines the calls the live frame shows, behind guards, and
  compiles the result with the same stencils.
- **Input is the bytecode**, with the slot assignment and stack maps the
  backend computed. One analysis, two executors.
- **Tiering:** a counter at `Enter` and `Loop`, threshold 1000
  (`jit=N` in `RVM_SCHEDULE`; `RVM_JIT=0` turns it off). The thread that finds a
  function hot compiles it (microseconds) and publishes its entry; OSR at
  loop heads. Functions the JIT refuses stay interpreted (only `Decode`
  stubs, which `code::full` replaces first).
- **Two steps up.** A function that calls something is compiled plain
  first, with polls that count (`Func::warm`). After 300 times the
  threshold more (`hot=N`) for each 1000 instructions it has, tier 2
  compiles it, and a frame of the plain
  code leaves for the new code at its next loop head
  (`helpers::poll_counted`). Inlining costs three times the compile time
  and twice the machine code of plain code: with one step an import spent
  12% of its time on it, for functions that ran a few thousand times.
- **Status-return protocol.** A compiled function
  `f(thread, fp, nargs, entry_pc) -> status` returns RETURN, TAILCALL,
  UNWIND, ERROR or FATAL (`jit/mod.rs`). Non-tail calls recurse natively
  behind a machine-stack check; unknown tail calls return TAILCALL to the
  caller's dispatch, known ones jump. Aborts and continuation reinstatement
  return UNWIND down to the interpreter activation that owns the target
  frame, which resumes it in bytecode: frames are tier-agnostic, so no
  deoptimization.

**Stencils** (`rvm/stencils/`, `rvm/src/jit/stencil/`)
- **Templates in Rust, compiled ahead of time.** `stencils.rs` holds one
  function per operation shape, compiled by a pinned nightly rustc with the
  `rust-preserve-none` convention; each ends in a guaranteed tail call
  (`become`) to the next piece. Constants
  are holes. x86-64: the address of an `extern` symbol (32-bit) or a
  `movabs` (64-bit, `BIG`). AArch64: every value is an `ldr Xd, literal`
  that the JIT turns into one movz/movn or keeps as a load from the
  function's literal pool; frame and thread fields are the 12-bit offset
  of one ldr/str; helpers are `bl`, through a 16-byte veneer when out of
  reach. The generator (`rvm/stencils/src/main.rs`) compiles the file for
  both machines (ELF objects, also for macOS), cuts each function out,
  records its holes and writes `stencils_ARCH.bin` and `tables_ARCH.rs`.
  All are committed: nightly is needed only to change a stencil, and
  Teramim itself builds with stable. The CI job `stencils` compiles them
  again and fails when the committed files differ.
- **Compiling** a function is one pass over its bytecode: pick a stencil
  per instruction, copy its bytes into an executable arena, patch the
  holes, drop a trailing jump to the next piece (a two-way branch is
  inverted when that makes its last jump the droppable one). No IR, and
  register allocation only for loops (below); memory is the machine code
  plus one small vector.
- **Likely path first.** The generator cuts each stencil in two: the blocks
  that follow each other from the entry (the compiler puts the likely side
  of a branch next; `UNLIKELY!` says so where it does not), and the rest:
  helper calls, errors, unknown callees, half of the bytes. The JIT places
  the first parts one after another and the others behind them, so the
  processor fetches only code that runs. On AArch64 a test-bit branch
  reaches 32 KiB: there the others follow every 16 KiB of code. Hoot's
  compiler takes 0.81 of the time it took, 24 small programs 0.93.
- **One copy per function of what every slow path does.** After a helper
  call the answer is the same everywhere: go on, or leave with an error,
  an unwind or a tail call. So a slow path puts the address of its
  continuation in a register and jumps to the function's `S_slow_join`
  (`S_call_join` after a call, `S_unknown` and `S_unknown_tail` for a
  callee that is not compiled code). `NOT_CALLED` travels in the low bits
  of the instruction's address. The machine code of Hoot's compiler went
  from 54 MB to 35, at the same speed or slightly better.
- **Literal pool (AArch64)** after the body; a body over 1 MiB (out of
  `ldr literal` reach) gets a second copy before it.
- **Pinned slots.** The hottest body slots of a function (static read
  counts, times 8 per loop depth) live in registers as well as in the
  frame (written through, read again after a helper that may write the
  frame). x86-64: 4 pins; each stencil has a variant per location of its
  operands (frame or register), 6,049 variants. AArch64: 6 pins in
  x22..x27, registers C helpers keep; a stencil has a variant per alias
  pattern of its operands (at most 15, 938 in all) and the JIT renames
  the pin registers in the instruction fields (the generator checks, by
  compiling with the pins rotated, that only register fields change).
  Six, not seven: a seventh pin makes LLVM use x29 in slow paths and
  save x29/x30 at entry in every stencil. `RVM_STENCIL_PINS` (0 to the
  machine's count, default all).
- **Fast paths inline, the rest through helpers.** Fixnum and flonum
  arithmetic and compares, raw (unboxed) operations, type tests, pairs,
  vectors and structs (inline store when the object is outside the
  barrier's gate or the value is no heap object),
  characters of ASCII strings (a small helper does the other strings),
  bytevectors (not slices),
  variables, closures, allocation; calls to compiled closures and
  applicable structs. An operation, store or test whose inline path fails
  calls `h::slow(thread, frame, &instruction)`, which runs the instruction
  as the interpreter does (`jit/helpers.rs`).
- **Primitives.** A known callee (a top-level binding, `Func::call_hints`)
  is called behind one compare. Short forms decide common cases without
  the primitive: char compares and predicates, buffered `read-char`,
  `peek-char`, `write-char`, `even?`/`odd?`, fixnum `+ - * < > <= >= =`,
  `max`, `min`, `quotient`, `remainder`, `modulo`, `zero?`, `1+`, `abs`,
  `not`, `null?`, the `number?` family, `eq?`/`eqv?`/`equal?`, `assq`,
  `memq`. The same table (`stencil::fast_table`, by primitive id) serves a
  primitive object called as an unknown callee or tail callee
  (`(filter even? l)`, a reducer `+`); 0 from a short form means the
  primitive runs.
- **Writing a stencil:** see "Extending" in `rvm/stencils/stencils.rs`, then
  `cd rvm/stencils && cargo run --release` and commit the tables.
  Pitfalls: a 32-bit hole is zero-extended (a negative immediate needs
  `SI`/hole `IS1` or `BIG`); the compiler assumes a hole's address is not 0, so a
  hole that can be 0 goes through `SMV`. AArch64: any asm that says it
  touches memory, after a helper call, stops LLVM's shrink-wrapping and
  puts an x30 save at entry, on the fast path (error exits use
  `EXIT_ST`, pin reloads `nomem` asm); so do an asm operand that is a
  symbol (`sym`; the hole's name is in the asm's text instead) and a slow
  path that joins the fast path again (allocation is `alloc_then!`). The
  generator refuses a stencil that does it.
- **To look at it:** `./lab cost` (docs/lab.md) shows the machine code of the
  hottest loop, and the functions that were refused.

**Loops in registers** (`rvm/src/jit/loops/`, 2026-12-23)
- **Why.** A stencil stores its result in the frame, so a hot loop is a
  chain of stores and loads however much is known about its types.
  Declared types alone gave 0 to 5x; with the loop in registers the same
  programs gain 1.2 to 8x, and most gain without any declaration.
- **What.** A second, small code generator for loops whose instructions
  are all simple: no calls, no allocation (`supported`). It runs when a
  function is compiled by either tier and puts its code after the
  stencils of the same function, which stay complete.
- **One rule connects the two.** The back edge (and an OSR entry) of such
  a loop goes to its register code. Every way out writes the changed
  slots back to the frame, reloads the pins and jumps to the stencil of
  the pc where it goes on. An operand of another kind, an overflow, an
  error or a pending poll are such ways out too, to the stencil of the
  *same* instruction: checks come before effects, so it runs again from
  its start, and the slow path exists once. The next back edge enters
  again. Nothing else in the system knows about this code: no stack maps,
  no safepoints, no return addresses in it.
- **Webs.** The definitions of a slot that reach a common use are one
  value and get one register, inner loops first, or stay in the frame.
  Raw doubles live in float registers. A web that only ever holds flonums
  is a raw double too, and becomes a tagged value when it leaves.
- **Facts.** A forward pass knows which slots hold fixnums or flonums at
  each instruction, from constants and results. A fact about a value from
  before the loop is checked once, at the entry; if it fails, the
  stencils run the loop.
- **Held objects.** A vector, string, bytevector or structure that the
  loop indexes and never replaces is checked at the entry. Its data
  address and length stay in registers (objects never move), so an access
  is a bounds check and a load.
- **Two machines:** `x86_64.rs` and `aarch64.rs` are encoders of about 40
  operations each. AArch64 publishes with `stlr`, as `PUBLISH` does.
- **Tests:** `tests/diff/loops.scm` (every operation on every kind of
  operand, changes of kind in a hot loop) and half of the programs of
  `tests/fuzz/tiers.py`.
- **Limits:** a loop with a call, an allocation or a primitive without an
  instruction runs on stencils as before. Functions over 4,000
  instructions are not looked at.

**What the compiler does for such loops**
- **Checks before the loop.** Guile's type inference reads plain tests,
  if the branch that fails is a `throw`, which it knows not to return
  (`error` is a call like any other). It peels a loop, and so moves checks
  out of it, only if the loop has one exit besides single `throw/value`
  terms: one value and a constant message.
- **Records that are not made.** An accessor right after a constructor
  is folded by CSE: the vtable read gives the vtable the structure was
  made with, `(eq? x x)` is true, the field read gives the stored value
  (`language/cps/cse.scm`, `rvm/lower-effects.scm`). The structure is
  then unused and goes (`tests/diff/records-not-made.scm`).

**Tier 2: speculative inlining** (`rvm/src/jit/spec.rs`, P3 of the
speculative-compilation plan, 2026-12-21)
- **When.** At the second step (`jit::tier_two`) the frame that got hot is
  live.
  A call whose callee comes from a slot written at most once (an
  argument, a free variable reached through `FreeRef` chains, a constant,
  a top-level box, a call hint) takes the procedure in that slot now as
  its prediction. Closures and primitive objects only; generic functions
  (applicable structs) are not inlined.
- **What.** Bytecode to bytecode: per call site a guard (`BrCode`: a
  closure of that code; `BrConst`: that primitive), then the callee's
  clause for the argument count with its slots renamed above the frame
  (`frame_len` + at most 1024 slots, covered by the stack margin), its
  returns turned into a move and a jump, its own calls inlined the same
  way (depth 6; a closure not inside itself, but another closure of the
  same code is: two `mapping` steps in one pipeline). Primitives with a
  short form become `PrimFast`; other pure primitives a `PrimCall`. The moves that set up the call's frame
  are dropped when the inlined code can read the sources directly.
- **Stopping inlined code.** Inlined code calls only what it inlines (a
  tail call excepted: made for real from the call site) and has no polls
  or loops, so no collection or other frame can see it and it can stop
  anywhere. While it has stored nothing others can see, a failed guard
  jumps to the site's bail block (the original setup, `Call` and `Recv`)
  and an error (its pc carries `spec::BAIL`) makes the interpreter
  continue the frame at the call (`spec::bail`): the plain call raises
  the error, or dispatches a GOOPS method, as before. After a store
  (P4: `set!` of a captured variable, `vector-set!`, a struct field), the
  call cannot run again: a failure there is a deoptimization point
  (`BAIL | DEOPT | index`) and `spec::materialize` writes the inlined
  calls' real frames (headers, and each slot from where tier 2 kept it),
  then the interpreter goes on in the innermost callee at the failing
  instruction, or at the setup of the failing inner call. A call inside
  inlined code that cannot be inlined (a cache to fill, an error to
  report), a `throw` and a return of several values are deoptimization
  points too, even before a store: running the whole call again would
  hide that the path is taken, and a common one then cost a miss each
  time until the function was recompiled the same way 16 times (deriv's
  `map`). Once inlined code deoptimized at a call (`spec::left`: the
  path is common), the next compile leaves the procedure out instead.
- **Variants.** A call site inlines up to 4 procedures, newest first:
  the one the frame shows, then those it inlined before (root words per
  site, `spec::seen`) that differ in shape (closure code, and the code
  of procedures in its free variables, two deep). While nothing was
  stored, a variant that cannot go on starts the next one; the last
  one's failures go to the bail block. A procedure that cannot be
  inlined becomes a guard and a jump past the bail block's miss count:
  it is called for real and stops nothing.
- **GOOPS methods.** A generic at a call site stands for the methods its
  dispatcher cached for that many arguments (`goops::cached_methods`,
  while its table is a list: at most 8 entries), each a variant. The
  guards: the callee is the generic and its procedure is that dispatcher
  (once for the generic's methods in a row; a miss skips them), the
  classes of the arguments the entry keys on (`ClassOf`, loaded once
  into slots above the frame), then the method is inlined with itself in
  slot 0. Adding a method makes a new dispatcher, so old code misses and
  is compiled again. A generic called from inlined code is inlined only
  when one method is cached. Generic, dispatcher, method and classes are
  kept alive with the code (root words).
- **Primitive calls in inlined code** move their arguments into a row
  when they are not in one (`PrimCall`), instead of staying real calls,
  which lost the call hint and were slower than baseline code.
- **Same function, same pcs.** Tier 2 is compiled under the function's
  own id; each instruction names the function pc it stands for
  (`stencil::Src`), so return addresses, stack maps, debug tables,
  continuations and the interpreter only ever see the function's own
  code. Tier-2 bytecode is never interpreted or cached.
- **Phase changes.** Every bail block and deoptimization point counts
  its misses (`BailCount`); after 512 the function drops its native
  code, runs interpreted, counts up again and is compiled from the frame
  live then. A compile that finds a procedure of a new shape at some
  call site, or follows a deoptimization, is progress (a site remembers
  what it tried also when it inlined nothing, else it looks new to every
  compile); 3 compiles
  without either (guards that miss in ways variants do not tell
  apart), and the function keeps the code it has. Each compile takes four
  times the misses of the one before.
  Code already running finishes as it is.
- **Known gap:** a rebuild that finds nothing to inline leaves baseline
  code for good.
- **Knobs:** `RVM_SPEC=0` turns tier 2 off; `RVM_SCHEDULE=hot=1` makes it follow
  the plain code soon. `./lab cost` (docs/lab.md) says why a call was not
  inlined, and where inlined code went on in the plain code.

**Costs and unknowns**
- No optimization across instructions outside register loops (scheduling,
  global register allocation, compare-and-branch fusion). Known gaps: return value and count through memory,
  the thread pointer saved at every call, write-through stores, cold paths
  inline between hot ones, only 4 pinned slots (6 on AArch64).
- Emitted code is larger than an optimizing compiler's (slow paths inline
  in every stencil): 9.2 MB on x86-64 and 7.8 MB on AArch64 for the
  `compiler` benchmark's 403 functions.
- Executable memory is append-only and never freed, like the code table.
- **AArch64 executable memory:** one 128 MiB arena (macOS: `MAP_JIT`,
  write protection toggled per thread around patching, the
  `allow-jit` entitlement), instruction cache flushed after each
  function. Code more than 128 MB from a helper reaches it through a
  veneer.

## 10. Parallel runtime

Decided 2026-12-06 (R12): the VM targets structured parallelism over
mostly-immutable data with per-task heaps, after
[MPL](https://github.com/MPLLang/mpl) (parallel ML). The bar is tests and
benchmarks: every mechanism below ships with a model, properties and a
speedup curve, or it does not ship.

Seven parts, in order of how much each decides the outcome.

### 10.1 Execution model

- **Fast path: structured tasks.** `par`, futures, `par-map`,
  parallel loops over vectors and arrays, and fibers. A task has a parent,
  and a fork has a join. The heap and the scheduler both rely on that
  structure.
- **Compatibility path: raw Guile threads** (`call-with-new-thread`,
  mutexes, condition variables). They keep Guile semantics. Each raw
  thread is the root of its own task tree. They work; they are not where
  the speed is.
- A heap belongs to a **task**, not to an OS thread. Workers run tasks.

### 10.2 Heap tree

One heap per task, arranged as a tree that mirrors the fork-join tree.

- A heap is a list of 32 KiB blocks. Allocation is a bump pointer in
  the running task's current block, the same fast path as today with the
  pointer taken from the task instead of the thread. Holes are runs of
  free 16-byte granules (nofl's layout; Immix's 256-byte lines were
  replaced in 2026-12: they kept up to 13x the live bytes in use, and the
  heap budget is now computed from live bytes).
- **Fork:** each child gets an empty heap whose parent is the forking
  task's heap. A fork that is never promoted to a real task (10.5) creates
  no heap.
- **Join:** the child's block list is appended to the parent's. O(1), no
  copying.
- **Local collection:** a task collects its own heap without stopping any
  other task. Roots are its stack, its dynamic state and the remembered
  pointers into its heap from ancestors.
- **Root heap:** symbols, code, top-level variables, constants, and
  whatever was published to it. Collected by a stop-the-world parallel
  mark over all tasks, expected to be rare for structured programs.
- **The invariant (disentanglement):** a task holds pointers only into its
  own heap and its ancestors' heaps. Pointers up the tree are free.
  Pointers down the tree (an ancestor object made to point at a
  descendant's object by a store) are recorded by the write barrier.
  Pointers across the tree (into a concurrent task's heap) are
  entanglement and need 10.3.

### 10.3 Entanglement in Scheme

MPL was built for ML, where mutation is rare. Scheme mutates pairs,
vectors, boxes and hash tables everywhere, so this is the part with no
precedent that I know of, and the main risk of the whole section.

Entanglement has one cause: task A stores a pointer to its own object X
into an object S that a concurrent task B can reach, and B loads it. The
store is always visible to the write barrier.

| Case | Mechanism | Cost |
|------|-----------|------|
| X is deep-immutable (10.4) | **Publish by copy.** At the store, copy X into S's heap and leave a forwarding pointer. Both copies have the same contents forever, so no load needs a barrier. `eq?` resolves forwarding in its slow path (pointers differ, both are heap objects). A's next local collection drops the old copy | Proportional to the part of X not yet in an ancestor heap |
| X is mutable, candidate 1 | **Pin on publish.** At the store, mark X and everything mutable reachable from it as pinned; stores into pinned objects pin their targets. Pinned objects are not moved or freed by A's local collection and are released at the join, or by a root collection for tasks that never join | Proportional to the published structure, paid once. No read barrier |
| X is mutable, candidate 2 | **Read barrier, as MPL does.** A load from a mutable object checks whether the result lies outside the loader's ancestor chain and pins it then | A check on every pointer load from a mutable object, in single-threaded code too |

Publish by copy is decided. Between the two candidates for mutable
objects the choice is by measurement (spike M5.1, open decision 1).
Candidate 1 is the default because the standing rule is that
single-threaded code must not pay for parallelism.

Raw threads and fibers that share mutable state entangle by design. For
them pinned objects live until a root collection. Channels publish what
they send: an immutable message is copied to the root heap once, a
mutable one is pinned.

**One door, one step** (`heap/share.rs`). Whether an object is shared can
change between a look and the store that follows it. So nobody looks and then
stores: one procedure does both, and the publishing that the store causes.
The same file pins, lets a heap join a global one, and changes the head of a
chain that threads share.
- The raw slots of an object are private to `object/mod.rs`. What goes around
  the door is either no reference (`Word`) or goes into a new object (`init`).
- A hash table gives its buckets only through its lock (`Locked`).
- The unit tests run this same code under Loom, in every order that the C11
  memory model allows. CI also holds the steps of two real runs against
  `Publish.tla` (`tests/trace.py`).

**The owner of a heap** (`heap/own.rs`). One task allocates in a heap, folds
it into the one above and continues there. The right to do so is a value,
`Own`. It is made with the heap, cannot be copied, and is in one place: the
thread that runs the task, what a thread keeps of a task it suspended, or the
heap below of the same task. Who steals a fork gets the `Own` of a new heap,
and nothing of the maker's. A collector gets at the same state with
`Stopped`, the value that stopping the world gives.

### 10.4 Deep immutability

A second header bit next to the literal read-only bit: `F_DEEP`
("deeply immutable": this object and everything reachable from it never
changes). Bit 19; bits 20 to 23 are reserved for the collector (all spare:
pin bits moved to a side table, one bit per 8 bytes beside the mark bits,
when pairs lost their header).

- **Set at construction, O(1):** the constructor sets it when the object
  is itself immutable and every field is an immediate or already deep.
- **In the core:** symbols, keywords, chars, all numbers, literals
  (constants are deep by construction), and closures whose captures are
  all deep and include no assigned variable.
- **Not in the core:** records from `define-immutable-record-type`.
  Verified on Guile 3.0.9: `struct-set!` still mutates them, so marking
  them deep would diverge from Guile. Open decision 2.
- **Extension project:** `freeze`, immutable constructors for pairs and
  vectors, and persistent vectors and maps as hidden layouts behind
  `vector?` and hash tables (storage strategies). The core guarantees the
  hooks: the bit, forwarding-aware `eq?`, and a slow-path dispatch in
  `vector-ref` and friends that a second layout can use. The fast path for
  flat vectors does not change.
- **What the bit buys, each a single test at run time:** publish by copy
  (10.3), "safe to hand to another task", "a read of this is not an
  effect" (10.6), a cacheable structural hash.

### 10.5 Scheduler: work stealing with heartbeat promotion

- One deque per worker, randomized stealing.
- **A fork is latent by default.** `par` records a promotable mark in the
  frame and runs the first branch inline. Cost when nothing else happens:
  one push and one pop. This is lazy task creation, first built for a
  Scheme (Mul-T, 1991).
- **Heartbeat:** a timer sets each worker's safepoint poll flag at a fixed
  interval (start at 100 microseconds; tune by benchmark). At the poll the
  worker promotes its oldest latent fork to a real, stealable task with
  its own heap. Overhead is bounded by the interval however fine-grained
  the forks are, with no granularity threshold for the programmer to tune.
- The poll already exists in compiled code for GC handshakes (section 5),
  so heartbeat adds no instruction to the fast path.
- At a join, a branch that was not stolen runs inline; otherwise the
  worker steals other work while it waits.
- Blocking primitives enter the "in native" state and release their
  worker.

### 10.6 Purity inference and automatic parallelism

- **What `(%pure? f)` promises:** calling `f` now, with any arguments,
  writes nothing that existed before the call, does no input or output,
  jumps to no prompt and changes no binding outside of the call. Raising
  an error, reading mutable memory and running forever are allowed. So is
  what ends with the call: a prompt of its own (`let/ec`, `while`), an
  error it catches, a parameter it binds. Clocks, `random`,
  `gensym` and the current thread count as effects: a second call answers
  differently. `#t` is a promise; `#f` means "not proven". (Which
  procedures have no effect is undecidable, so some `#f` are needless.)
- **A summary per clause of each function** (`passes/effects.rs`), made
  when the unit is compiled and stored with its code: the objects it
  writes to, the calls it makes and what it returns, in terms of its
  parameters, captured variables, top-level bindings, the objects it
  allocates, what other calls return and what objects hold. Writing to
  an object of its own is no effect. Whatever is not listed as harmless
  is an effect: a new operation, a primitive without flags. A clause that
  tests a parameter for `#f`, `'()`, a string or a character has a summary
  more for arguments that decide the test, so `(f x #f)` is not blamed for
  what `f` does with a procedure there.
- **The answer is computed when asked:** the walk over the calls starts
  from the procedure and reads what each captured variable, top-level
  binding and object it can reach (a record, pair, vector or variable box)
  holds at that moment, so `(lambda (l) (map g l))` is pure when `g` is,
  and `((step-run s) x)` when the procedure in the record `s` is. Calling
  the result of a call follows what the called function returns:
  `((compose f g) x)`. No answer is kept, so a redefinition, `module-define!` or a new
  method leaves nothing stale. A name that is not resolved yet is looked
  up in the module tables without running Scheme; where only running code
  can tell (a module binder, an unbound name) the answer is `#f`. The walk
  gives up after 2000 functions; `(%pure? f n)` after `n`. A function
  takes two or three microseconds, so a loop allows as many as cost a
  quarter of the time it still takes.
- **What was found in a data structure:** `((assq-ref table op) x)`, or a
  loop over a list of procedures, may call any procedure that is in there.
  The value is then not one place but "something that this object holds",
  at a `car`, a field or anywhere (`Within`). At the question every
  procedure at such a place, in what the object reaches at that moment, is
  looked at (up to 4000 objects and 100 procedures, else `#f`). One with
  an effect is enough for a `#f`, whatever the key. A recursion over
  concrete data is one question for all of it, for the same reason.
- **A loop's own data:** `(%pure? f #f data ...)` tells that the first
  arguments are elements of `data`, a list or vector each (`#f` for one
  that is not). The loops of the runtime do, so `(map run steps)`, where
  the records in `steps` hold procedures, is as pure as these are.
- **Handlers and prompts:** a handler runs in the call that installed it,
  so `catch`, `with-throw-handler` and `with-exception-handler` count as
  calling both the thunk and the handler, on something unknown.
  `abort-to-prompt` counts as a write to its tag: no effect if the call
  made the tag. `raise-continuable` goes on with what a handler returns,
  maybe one from outside the call: not proven.
- **`(%effect-of f)` says why not:** the calls that lead to the effect,
  `f` first (procedures, or the names of ones that do not exist yet, `#f`
  for one without a name), then the operation, a symbol, or what stopped
  the proof, a string. It is `#f` for a pure procedure.
- **`(%effect-of f #t)` counts reads too:** it is `#f` only if, besides,
  the answer depends on nothing but the arguments and what they hold. That
  is what a cache of results needs. Whatever else a function sees comes
  from its top-level bindings, its captured variables and the primitives
  that read the state (`READS_STATE`: fluids, the locale, address hashes,
  weak tables), so there is no need to look at each read: every function
  on the walk must have only sources that never change. A top-level
  binding is one if no loaded code has a `set!` for it (each unit lists
  the ones it assigns) and its value is a number, symbol, procedure, record
  type, regular expression or literal. A vector, hash table, record, or a
  list or string made at run time is not, whether or not anything changes
  it.
- **Captured variables** need one more analysis, when the unit is compiled
  (`passes/captures.rs`): a closure holds an assigned variable in a box,
  but also one of definitions that refer to each other (a record type and
  its constructor), and functions share theirs in pairs and vectors. It
  follows these objects through the unit and tells the ones that are filled
  in once, where they are made, and that no other code sees.
- **Not covered:** redefinition (`define` again, `module-set!`, new
  methods, printers and procedure properties), as for `%pure?`; the address
  in the text of an object that the call itself made; and that two calls
  return two objects, but a cache one.
- **Text:** output is a write to the port, so output to a string port of
  its own is no effect, except for what prints the objects: any object may
  hold a record or a GOOPS instance, so every printer there is in the
  program must be pure. `format` to a string is pure in most programs, and
  not where a record type's printer, a method of `write` or the getter of
  a computed slot has an effect. Reading from a string or bytevector port
  of its own is a write to that port, too.
  Two things do not count: printing a module without a name gives it one,
  and `(ice-9 format)` prints a report about a bad format string before it
  raises the error.
- **GOOPS:** a generic function is as pure as its methods; a primitive
  that methods extend (`+`, `equal?`) counts as pure if they are.
  Generics of user-defined generic classes are not looked into.
- **By declaration:** `(%stand-in! f model)` makes the analysis look at
  `model` where `f` is called. It is for procedures of the runtime and of
  Guile's library that relink or fill objects of their own in ways the
  analysis cannot follow: the merge of `sort`, the parallel `vector-map`,
  `string-trim`, `delete-duplicates`, `format`, the vlists that
  `alist->vhash` fills. A library declares its caches with it: a regular
  expression that keeps its automaton's states, a table of time zones. The
  model must return what the procedure may return, and read what it reads.
  A call inside one file goes straight to the code, without a look at the
  declaration, unless the name is defined as the value of
  `(%stand-in! (lambda ...) model)`.
- **Primitives** answer by their flags (`PURE`, `ALLOCATES`), which
  `tests/diff/pure-primitives.scm` checks against what they do.
- **Use:** `map` over one list or two (boot-9's and SRFI 1's), the
  `vector-map` and `vector-for-each` of R6RS, R7RS and SRFI 43,
  `vector-map!` and `array-map!` (the loops in kernel.scm).
- **A loop divides itself once it proves long.** It starts in order, on
  its own thread, and looks at the processor's tick counter after 1, 4,
  16... elements. When 50 µs have passed and, at that pace, what is left
  takes 300 µs or more, it asks `%pure?`, once. On `#t` the rest is cut
  into chunks (at most 8 per thread, each of 40 µs or more), and the
  chunks run as a tree of latent forks, offered to idle workers without
  waiting for a heartbeat. So the size of the loop does not have to be
  guessed from the number of elements, and a short loop never pays for the
  question.
- **What a short loop pays** (`rvm/src/runtime/loops.rs`): one primitive
  that answers `list?` and whether to look at the time at all. It says no
  for fewer than 64 calls of a function without loops or calls, and for 15
  of 16 loops over a function whose last loop of that length was over in
  no time.
- **Chunks do not link old objects to new ones.** A heartbeat gives a task
  a new heap, and an object that one of an older heap refers to is
  published with everything it reaches. Chunk loops therefore build their
  results from the back, and the join keeps no result in the future
  (`%join`). Before that, `map` of an allocating function over 100,000
  elements took twice as long in parallel as in order; now 0.4 times.
- **`fold` cannot run its calls out of order, but parts of them.** The
  compiler (`runtime/modules/rvm/split-fold.scm`) cuts the body of a
  `lambda` given to `fold` with one list: *early* is what the body always
  computes without looking at the accumulator, *late* is the rest. In
  `(+ (price x) acc)` only the sum is late. A long fold over a pure body
  runs early in chunks and late in order, on its own thread, so the body
  need not be associative and a floating-point sum keeps every digit. It
  takes a call that does not depend on the accumulator, a `lambda` written
  in the call to `fold`, and 60 ns or more per element: below that, handing
  the result to another core costs what it saves. Whether the name is SRFI
  1's `fold` is asked when it runs.
- **Libraries with loops of their own** use the same engine through
  `(teramim parallel)`: when to look at the time, whether to divide what is
  left, and `in-chunks`, which hands over the results in order, each as
  soon as it is there. So a chunk that never returns does not keep an
  earlier one from raising an error or from ending the loop.
- **Semantics kept identical to sequential code:**
  - A chunk that raises stops the chunks after it. The results before it
    count, and the loop goes on in order from there, so the error is
    raised where and how the sequential loop raises it: a handler of
    `with-exception-handler` runs inside it, once, and may return.
  - What a signal handler throws while a chunk runs is raised as soon as
    the chunk is found to have nothing wrong with it.
  - Workers are cancelled at their next poll when an earlier element
    raised, so a later element that never terminates does not hang the
    program.
  - Capturing a continuation inside a parallel body is an effect; such a
    body runs sequentially.
  - Workers read the forking task's dynamic state (parameters, fluids) as
    a read-only snapshot.
  - A floating-point `reduce` is never reordered. Reordering is allowed
    only for primitives on a fixed list of associative operations over
    exact numbers.

### 10.7 Fibers

- One stack object per fiber (section 3, constraint 4), switched in O(1)
  instead of copied.
- A fiber is a task: it has its own heap and runs on the same workers,
  M:N.
- The Guile Fibers library API is the compatibility target. It runs first
  as a library over prompts, then on the native scheduler.

### 10.8 Shared runtime state

Nothing on a hot path takes a lock or writes shared memory.
- Symbol table: lock-free for a running program (`Intern.tla`). A symbol
  the program makes (`string->symbol`, `gensym`, `read`) is an ordinary
  heap object, pinned so that every task may find it. The table does not
  keep it: a global collection takes out the ones nothing holds. A symbol
  that Rust or code names, a keyword or a top-level variable is kept for
  good (`object::intern`, `keep_symbol`): those places are no roots.
- Code table: append-only (`CodeTable.tla`).
- Top-level variable cells: immortal, resolved to a cell once per site.
- Dynamic state: per task.
- No reference counts anywhere, so sharing an object never writes to it.

**Quiet points** (`sync/`). The locks that Rust code takes are of one kind,
which knows two things that std's do not tell.
- Whether this thread holds one. At a poll, on the way into and out of native
  code, at a call of a Scheme procedure and in a wait for a condition it must
  hold none, in every build: if it does, it stops with the line that took the
  lock. Who keeps something for longer than that takes it out of its place
  (the line editor) or has a turn (`handshake::Turn`).
- Whether any thread holds or wants one. All locks are behind one gate. A
  fork closes it and waits until nobody is inside, so the child finds every
  lock free. There is no list of locks to hold across a fork, and no order.

A value made at its first use (`OnceLock`, `LazyLock`) counts as a lock while
it is being made. What the gate does not see: locks inside C libraries other
than the allocator's.

### 10.9 Verification

| Spec | Models | Safety | Before |
|------|--------|--------|--------|
| `HeapTree.tla` | Fork, join, local collection, publish by copy, pinning, root collection | No task ever dereferences memory that another task's local collection moved or freed; a join preserves reachability; every down-pointer is in a remembered set | M5.1 |
| `HeapTreeDynamics.tla` | Promote (split and reservation), steal, finish merge by merge, collapse, join, abandoned forks, detached root heaps of raw and worker threads | No two tasks allocate in one heap; child counts equal live children plus reservations; root heaps are never merged. With the base-heap guard off it finds the P15 corruption | M11 |
| `Heartbeat.tla` | Latent forks, promotion, stealing, join, cancellation | Each branch runs exactly once or is cancelled; a join completes only after both branches | M5.1 |

| #   | Property | From |
|-----|----------|------|
| P11 | Generated parallel programs print the same as their sequential form, for any worker count, under a seeded scheduler and with heartbeat intervals down to one poll | M5.2 |
| P12 | Random fork, join, allocate, mutate, publish and collect sequences leave the heap tree equal to a flat model heap (extends P5) | M5.3 |
| P13 | A procedure that `%pure?` calls pure leaves the program's state and output as they were and answers the same again, also after a redefinition; one made of pure parts is called pure; over generated programs | M3.2 |
| P14 | `eq?` and `eq?`-keyed tables give the same answers with publish-by-copy forced on every store | M5.3 |
| P15 | Same output with local-collection stress on (collect at every poll) | M5.3 |

P16 (2026-12): positions and sizes passed to primitives, in range, out of
it and at the limits of machine integers, give Guile's answers and errors.

**Benchmarks and gates.**
- Single-thread gate: the parallel build on one worker is at most 5%
  slower than the sequential build on the M4 benchmark set. A mechanism
  that fails the gate after two optimization passes is replaced, not
  shipped.
- Speedup curves from 1 to all cores, on ports of a subset of
  [parallel-ml-bench](https://github.com/mpllang/parallel-ml-bench) and on
  allocation-heavy list and tree programs, against our own sequential
  build and against stock Guile's `par-map` and futures.
- No speedup number is promised here. MPL's authors report beating Java
  and Go at 72 cores and staying within 2x of C++; that is ML, their
  benchmarks, their claim.

### 10.10 Costs and risks

- **A custom collector.** MMTk has one plan per process and no notion of
  per-task spaces (assumed; not verified against MMTk internals). The
  heap tree is our own code behind the `heap` interface, reusing Immix's
  block and line layout. (MMTk stayed as the baseline build until
  2026-12-08, when it was removed: the heap tree passed its gate.)
- **Research-grade.** MPL is the result of several PhD theses. Entanglement
  under Scheme's mutation rate is untested anywhere.
- **Fallback if M5.1 fails its gate:** MMTk LXR or GenImmix with the
  heartbeat scheduler on top. Scaling then stops where stop-the-world
  nursery collections dominate.
- Weak tables, guardians and finalizers must work across heaps and across
  joins.
- The write barrier grows: a pointer store must compare the heap depths
  of the two objects (block metadata lookup) unless a cheap filter
  (immediate, same block) passes first.
- The JIT inlines the allocation and barrier fast paths; both change with
  the collector.

## Milestones

**M1: fib and friends.** Done; see [milestone-1.md](milestone-1.md).
Delivered: export script, CPS loader, bytecode compiler, interpreter,
guaranteed tail calls, 29 differential tests, first benchmarks. Not
delivered, though the first plan implied it: stack maps and slot reuse.

**M2: control, GC and JIT.** Four steps, in dependency order.
- **M2.1 Restructure** (no new features; all tests stay green): the three
  refactors in 8.5; liveness analysis, slot reuse and stack maps; read-only
  bit for literals; self-tagged flonums; primitive errors as Guile
  exceptions (key plus arguments). Property harness and program generator, with P1, P6 and P7.
  JIT groundwork J1 to J4 (section 9).
- **M2.2 Control:** prompts, `abort-to-prompt`, `call/cc`, `dynamic-wind`,
  fluids, parameters, catchable exceptions, with the `boot-9.scm` excerpts
  in the prelude. Done before the GC so the binding is written once,
  against the final stack and continuation shapes. Properties P2 and P3.
  JIT groundwork J5.
- **M2.3 GC:** `Safepoint.tla` first, then the MMTk binding with non-moving Immix, then GenImmix. Handles
  for primitives, safepoint polls (re-enable Guile's loop instrumentation),
  thread-local allocation buffers, GC stress mode in the test harness.
  Properties P4 and P5; safepoint test under a deterministic scheduler.
  JIT groundwork J6.
- **M2.4 JIT** (assumed placement; runs alongside M3, which does not
  depend on it): Cranelift baseline JIT on VM frames, tiering by counters,
  x86-64 and AArch64. Property P10 (J7). Benchmarks against stock Guile
  with its JIT on.

**M2 status, 2026-12-07: done** (PRs 3 to 7). All four steps shipped with
properties P1 to P7 and P10, `Safepoint.tla` checked in CI, and a shuttle
schedule test. Deviations from the plan above, found in the fidelity check:
- Winders all run before dynamic-stack entries are reinstated (the prelude
  does the winding; `%resume` then pushes entries and copies the slice).
- Exceptions, `catch`/`throw`, parameters and `call/cc` live in the
  prelude over a dozen control primitives, mirroring `boot-9.scm`.
- Stack maps come in three kinds: call maps (by return pc), poll maps and
  label maps (for frames that raised mid-label). J6 dropped (section 9).
- GC only at safepoint polls, so no handles (section 4). Immortal objects
  (top-level variables, constants) live outside MMTk and the slot loader
  skips them.
- Default plan is non-moving Immix; GenImmix and StickyImmix pass every
  test and property including GC stress (`MMTK_PLAN`). Switching the
  default waits for the M4 benchmarks.
- "In native" state is implemented in the handshake but not yet entered by
  blocking primitives: there is one mutator thread until M3.2.
- Numerics are a plugin (`runtime/numbers.rs`); the string layout is in
  the kernel.
- Guile `-O0`/`-O1` compile through the baseline compiler and never produce
  CPS, so the exporter supports levels 2 and 3 only.
- Guile bugs and quirks met along the way are logged in
  [guile-bugs.md](guile-bugs.md).

**M3: `boot-9.scm` loads.** This is the bulk of the project, not one step.
- **M3.1 Runtime, single-threaded:** strings, chars, symbols, hash tables
  (including weak ones), guardians and finalizers, ports, numeric tower
  (bignums and rationals on `dashu`),
  records and structs, modules. First task: measure which of the 878
  primitives `boot-9.scm` actually needs, and size the rest of M3 from that.
- **M3.2 Threads and parallel groundwork** (re-scoped 2026-12-06):
  - Compatibility threads on the MMTk baseline: native threads, mutexes,
    condition variables, atomic boxes, per-thread fluids, "in native"
    state for blocking primitives, and a multi-threaded differential set
    with schedule-independent output. `Intern.tla`, `CodeTable.tla` and
    `Continuation.tla` first; property P8.
  - Groundwork for section 10, so M5 is not a retrofit:

    | # | Item |
    |---|------|
    | G1 | `F_DEEP` set by every core constructor that qualifies (10.4); `eq?` slow path that can resolve forwarding |
    | G2 | Heap interface takes a task context: allocation from the task's heap, `fork` and `join` hooks (no-ops on MMTk), a publish hook in the write-barrier slow path |
    | G3 | Every pointer load from a mutable object goes through one accessor in the interpreter, the JIT and the primitives, so a read barrier can be compiled in for the M5.1 spike |
    | G4 | Symbol table, module table and top-level cells are process-wide, lock-free for readers, behind small APIs |
    | G5 | Effect summary per function in the code table and the whole-program top-level immutability pass (10.6); property P13 |
- **M3.3 Buffers:** bytevectors and SRFI-4 vectors as typed pointer-free
  buffers behind a handle with a residency flag; per-function CPS store kept
  at run time. `Residency.tla` first.

**M3 status, 2026-12-07: done** (PRs 9 to 18). `boot-9.scm` and the
modules a script loads run unmodified; 47 differential tests match stock
Guile; properties P8 and P13 and all specs (`Intern`, `CodeTable`,
`Continuation`, `Safepoint`, `Residency`) are checked in CI. Deviations
found in the fidelity check:
- Arrays (`make-array` and the generalized-vector API) and the GOOPS
  builtins (`scm_init_goops_builtins`) are deferred to M4: nothing in the
  boot path needs them.
- Start-up is 0.4 to 0.5 s (Guile: 0.02 s): every run recompiles boot-9
  and the modules a script loads from cached CPS. The compiled-code cache
  planned for M4 is the fix.
- Calls through top-level bindings (every call under boot-9, which
  compiles units as non-declarative) go through a per-site cache cell;
  native code calls a compiled closure directly, without `dispatch`.
- Single-value receives bind a rest list Guile never reads; the backend
  drops it (`DROP_REST`) and the JIT receives inline.
- Blocking primitives enter "in native" only when called through the
  general call path (their frame is published); `read` on a port enters it
  only under non-moving plans. Port objects are not locked: concurrent use
  of one port from several threads is undefined, as in Guile.
- A GC requester waits for the phase to be idle before running (bug found
  under multi-threaded GC stress); `Safepoint.tla` models it.
- Blocking primitives reread their stack arguments with a volatile load
  (`interp::thread::reread`): a plain read through the `&[Value]` slice
  was served from a register and kept the pre-collection address (P8
  crash under GenImmix stress).
- Hash tables lock per table (a spin lock in payload 4) once a second
  thread exists. Guile locks weak tables; rvm locks all tables because a
  lookup can rehash after a moving collection. Without it, Guile's
  `thread-join-data` weak table lost entries (lost joins, hangs).
- G1: captured closures with free variables never count as deep (a
  `letrec` group is initialized after allocation). Forwarding-aware `eq?`
  is compiled in only with the `forwarding` feature.
- G5: the effect summary is computed on CPS before top-level lowering;
  callees through top-level bindings are resolved when the summary is
  asked for.
- M3.3: buffers of up to 512 bytes keep their bytes inline (no finalizer,
  movable); larger ones live off the GC heap, 64-byte aligned, freed by a
  finalizer, and request a collection every 64 MiB. The residency word is
  in place; without a device plugin every buffer stays host-resident.
- The CPS is kept parsed (`Arc<Program>` per unit), not serialized: it
  costs about 4 MB at boot, so lazy re-parsing was not worth it.

**M4: correctness at scale, then single-thread speed.** A real slice of
Guile's test-suite passes; r7rs-benchmarks run. Then, each measured on
those benchmarks: Guile level 3 as the default and, if the measurement favors
it, escape analysis with scalar replacement (R5); interpreter tuning
(16-byte instructions, superinstructions), binary CPS and a compiled-code
cache for start-up time. Also the thread baseline for M5: speedup curves of
`par-map` and futures on the MMTk build, ours and stock Guile's.

**M4 status, 2026-12-07: done** (PRs 19 to 29).
- Guile's own test-suite (3.0.9, 176 files, run file by file against
  stock Guile's results): 37,653 of Guile's 38,900 passes at level 3
  (37,663 at level 2); 57 files match exactly. Most of the rest needs
  `eval` (M6), or checks error message texts and `defined?` on bindings
  that `-O3` removes.
- r7rs-benchmarks (`bench/r7rs.sh`, 56 programs, Guile 3.0.9
  `compile-file -O3` with its JIT vs rvm at level 3, wall seconds incl.
  start-up, one run each, 2 programs at a time on 4 cores): rvm is faster
  on 34 (ctak finishes only on rvm: 60 s; Guile times out at 300 s), 1.34x
  faster by geometric mean over the other 55. Largest gains: sumfp 12x,
  fibfp 9x, ray 7.8x, nucleic 7x, fft 5x, fibc 4.9x (self-tagged flonums
  in the float programs; `call/cc` in fibc and ctak). Still slower: array1 (5.6 s vs
  1.4), pi (0.70 vs 0.18) and chudnovsky (bignums on dashu), wc and
  parsing (character I/O), bv2string, ack, compiler, gcbench, sum, takl
  and ntakl (calls), between 0.26x and 0.8x.
- Level 3 is the default (`RVM_OPT_LEVEL=2` for level 2): 6% faster by
  geometric mean over 56 programs, 18 faster by more than 10%, 5 slower.
- Escape analysis: not built (Decided; measurement in section 4).
- Interpreter tuning: instructions were already 16 bytes (checked by a
  compile-time assertion). Superinstructions were not built: hot code runs
  native, and the interpreter loop is about 1% of the compiler benchmark's
  profile.
- Binary CPS and the compiled-code cache: start-up with a warm cache is
  about 50 ms (Guile: 20 ms; M3: 450 ms).
- Thread baseline (`bench/par/run.sh`, taskset, median of 3, seconds,
  4-core container):

  | program | cores | Guile 3.0.9 | rvm |
  |---------|-------|-------------|-----|
  | par-map, 64 x fib 30 | 1 / 2 / 4 | 0.85 / 0.41 / 0.21 | 0.77 / 0.42 / 0.25 |
  | futures tree, fib 36 | 1 / 2 / 4 | 0.22 / 0.12 / 0.07 | 0.25 / 0.15 / 0.11 |
  | par-map, allocating | 1 / 2 / 4 | 2.36 / 2.02 / 3.04 | 2.66 / 1.58 / 0.75 |

  Speedup at 4 cores: Guile 4.0x, 3.1x and 0.8x; rvm 3.1x, 2.3x and 3.5x.
  Guile's allocating case gets slower with more cores (its collector
  serializes allocation); rvm's thread-local allocation scales. M5.2 has
  to beat the rvm column.
- Arrays, GOOPS builtins (classes for every built-in type, primitive
  generics on `+`, `<` and the other arithmetic operators) and the
  dynamic FFI (`(system foreign)`, `dynamic-link`) are in.

Deviations found in the fidelity check:
- Units loaded from the compiled-code cache do not keep their CPS, and the
  cache key covers the source file, the exporter, the level and the rvm
  executable, but not the macros a file imports from other files.
- Primitive generics dispatch on the general call path and on the inline
  arithmetic and comparison instructions (on a wrong-type error, with
  the frame resumed after the method returns).
- The FFI has no libffi. A call out goes through a variadic function
  pointer: eightbytes for the integer registers, for the vector
  registers and for the stack, which covers scalars on x86-64 and
  AArch64 and, on x86-64, structs by value (classified by the System V
  rules in `runtime/foreign.rs`; small struct returns come back in two
  registers, large ones through memory). On other machines a struct
  type raises an error. `procedure->pointer` makes a C function: a
  32-byte stub (its own page) that loads the callback's index and jumps
  to `callback_regs`, a naked function per architecture that saves the
  argument registers; `callback_entry` reads the arguments back by the
  same placement rules as a call out and calls back into the
  interpreter above the frame of the foreign call
  (`run::call_from_native`); the callback's code and its procedure live
  as long as the process. C frames cannot be unwound: a throw in a
  callback is caught at the callback's edge, C runs on to its return
  (later callbacks of that call do nothing), and the foreign call then
  throws it; a continuation captured in a callback cannot be re-entered
  after it (continuation barrier), where Guile copies the C stack; a
  callback on a thread that Scheme did not start aborts. A foreign call
  runs as native code: collections do not wait for it. Checked against a
  C compiler by `rvm/tests/ffi.rs`.
- The exporter adds Guile type inferrers for the high-level primcalls it
  keeps (`vector-ref`, `string-length`, `car`, ...), since Guile's own
  inferrers only know the lowered forms.
- The JIT compiles on the thread that found the function hot (stencils
  take microseconds; the Cranelift JIT before 2026-12-20 needed
  background threads).
- Heap sizing is our own live-ratio trigger with pause-cost feedback
  (section 4), not MMTk's MemBalancer.

**M5: parallel runtime** (section 10, R12). Each step ends with its
properties green, its benchmark curve recorded and two optimization passes.
- **M5.1 Specs and spike:** `HeapTree.tla` and `Heartbeat.tla`. Prototype
  both entanglement candidates (10.3) far enough to measure the
  single-thread gate on the M4 set; settle open decision 1. If neither
  passes, take the fallback in 10.10 and skip M5.3.
- **M5.2 Scheduler:** work stealing, latent forks, heartbeat promotion,
  cancellation; `par`, futures and `par-map` on it, still on the MMTk
  baseline. P11. First speedup curves; they are the number M5.3 has to
  beat.
- **M5.3 Heap tree:** per-task heaps, local collection, O(1) join,
  publish by copy, pinning, root collection, weak tables and finalizers
  across heaps. P12, P14, P15.
- **M5.4 Automatic parallelism:** pure `vector-map`, array loops and
  `par-map` bodies as latent forks, with the error, cancellation and
  dynamic-state rules of 10.6.
- **M5.5 Fibers:** one stack per fiber, M:N on the workers, the Fibers
  library API as the compatibility test.

**M5 status, 2026-12-07: done** (PRs 30 to 32). All five steps shipped.
Measured on a 4-vCPU cloud VM where no runtime got past about 3.5x on 4
cores, timing noise about 10%.
- **Gate (10.9):** the heap-tree build runs the 56 r7rs programs in 0.93x
  the time of the M4 MMTk build (geometric mean, one run each; slowest:
  array1 1.25x, cat 1.20x, fibfp 1.16x). All 56 print their result. Against
  Guile's JIT: faster on 35 of 55, 1.40x geometric mean (M4: 34, 1.34x).
- **Guile test-suite:** 37,571 pass lines; no file does worse than with
  the M4 build run through the same harness. Known issue: `threads.test`
  hung once in 10 runs, in "don't hang when joined thread terminates in
  SCM_TICK" (`join-thread` with a pending async). Not reproduced in 36
  runs of that case alone; whether it predates M5 is unknown.
- **Speedup** (`bench/par/run.sh`, wall seconds on 1, 2, 4 cores):

  | Program | Guile 3.0.9 | rvm |
  |---------|-------------|-----|
  | `par-map`, 64 x fib 30 | 1.02, 0.56, 0.29 | 0.98, 0.63, 0.33 |
  | futures tree, fib 36 | 0.28, 0.16, 0.10 | 0.34, 0.24, 0.15 |
  | allocating `par-map` | 2.83, 2.18, 3.74 | 3.52, 1.99, 0.99 |
  | plain `vector-map` of a pure function (10.6) | 1.05, 1.10, 0.98 | 1.10, 0.72, 0.44 |
  | a future at every call of fib 27 | 1.81, -, 15.1 | 0.23, -, 0.12 |

  On coarse CPU-bound forks rvm scales like Guile and no better (3.0x
  against 3.5x on `par-map`; 2.9x both on the futures tree at fib 39),
  and like the M4 thread baseline. The gains are where Guile does not
  scale at all: allocation (3.6x against 0.8x), fine-grained forks (a
  latent fork costs about 0.3 microseconds; Guile's futures take 15 s for
  what rvm does in 0.12 s) and unannotated `vector-map`.
- **Fibers** (`bench/fibers`, 4 threads, incl. start-up): 200,000 channel
  round trips 0.92 s (about 2 microseconds a message), 60,000 fibers
  spawned and joined 1.15 s, a chain of 10,000 fibers x 20 messages
  0.75 s. A bare fiber switch is 0.07 microseconds; the rest is the
  operations layer in Scheme. No reference numbers: the Fibers library
  could not be installed in the build environment.
- **Open decision 1, settled: pin on publish.** The read barrier
  (feature `read-barrier`, removed 2026-12-08: a header test on every
  field load, no slow path) costs 2.6% geometric mean on 11 r7rs programs and up to 22%
  (graphs); pin on publish costs sequential code nothing.
- **Open decision 2, settled: immutable records are not enforced.**
  Guile allows `struct-set!` on them and compatibility wins; they are not
  deep-immutable.

Deviations from section 10, all deliberate:
- **No publish by copy (10.3).** The collector does not move objects, so
  a pin is one side-table bit and a list entry; copying would add forwarding
  to `eq?` and the hash tables for no gain. Every published object is
  pinned, deep or not. P14 runs with a pin forced on every store instead.
  `F_DEEP` is maintained as in 10.4; nothing is copied on its account.
- **Pin rule.** Only objects in task heaps are pinned. Objects of the
  root heap and of a raw thread's base heap are never collected locally,
  so they need no pin; those heaps are collected with the world stopped.
- **Parallel marking is not built.** A global collection marks on one
  thread.
- **Dynamic state of a fork (10.6):** a fork always runs in the dynamic
  state of the point where it was made. Guile's futures see whatever
  state the thread that runs them has (docs/guile-bugs.md, G9).
- **Cancellation is cooperative:** a cancelled task stops when it next
  starts a leaf of the fork tree. An element that never terminates is
  not interrupted if it already runs on another worker. (Fixed in M11:
  see "M11 status".)
- **Automatic parallelism covers `vector-map` with one vector** from
  `(rnrs base)` and `(scheme base)` (extended in M11: see "M11 status"). `(srfi srfi-43)`, several vectors,
  array kernels and reordered reductions are not done. `RVM_NO_AUTOPAR=1`
  turns it off.
- **Fibers (10.7):** replaced in M11: see "M11 status". (At M5 the
  scheduler was our own Scheme, without preemption or suspending I/O.)
- **Workers** are the default: cores minus one, plus the main thread.
  `RVM_WORKERS=0` gives the sequential runtime.
- **Known cost:** `RVM_SCHEDULE=beat=1` (promote at every poll, a test
  setting) is about 75x slower than the default on the futures tree.

Knobs added in M5: `RVM_WORKERS`, `RVM_PIN_ALL=1`,
`RVM_NO_AUTOPAR=1`, `RVM_FIBER_STACK_WORDS`, `RVM_PROP_TIMEOUT`,
`RVM_TRACE_ERRORS=2`. `RVM_COST=FILE` has the fork, steal and wait counts
(`stat tasks`). (The MMTk build, `--no-default-features`, was removed on
2026-12-08.)

**M6: self-hosting.** First `eval`, run-time `load` and run-time macros, the
way stock Guile does them: psyntax plus `eval.scm` plus a port of the
memoizer. Then Guile's compiler on our VM: `compile` and a compiling REPL.
Redefinition must invalidate top-level immutability and purity facts and
recompile dependents (10.6).

**M6 status, 2026-12-08: done** (PRs 33 to 36). Measured on the same
4-vCPU cloud VM; timing noise about 10%.
- **`eval`, run-time `load` and macros,** as stock Guile does them:
  psyntax expands, `rvm/memoize.scm` (a Scheme port of `memoize.c` and
  of `convert-assignment` from `expand.c`) memoizes, Guile's own
  `ice-9/eval.scm` runs the result. Both load on the first `eval`.
  `primitive-load` of a script compiles it (non-declarative, in the
  current module) when it runs at top level, and evaluates it form by
  form otherwise.
- **Compiler and REPL:** Guile's `compile` runs on rvm. `(rvm compile)`
  replaces the tree-il language's compiler chooser: tree-il to CPS with
  Guile's passes, rvm's lowering (`(rvm lower)`, the same module the
  exporter uses). The text of the lowered CPS is what the bytecode
  language holds here, and `load-thunk-from-memory` runs rvm's backend on
  it, so `compile-file`, `load-compiled`, `eval-string` and Geiser
  (`tests/geiser`) go Guile's way unchanged. `rvm` with no
  arguments starts Guile's REPL (`top-repl`), compiling each form the
  same way. Start-up after two
  optimization passes: `(compile ...)` in a fresh process 0.08 s
  (Guile 0.07), REPL to first result 0.10 s (Guile 0.06). The passes:
  the effect and type tables the lowering adds are compiled ahead
  (`rvm/lower-effects.scm`, `rvm/lower-types.scm`) instead of being
  expanded with `eval` at every start (100 ms); the CPS pipeline loads at
  the first compilation; the modules a program loaded last time are
  read in parallel at start (`prog-*` manifests in the code cache).
- **Self-hosting:** rvm runs `export/export.scm` itself
  (`RVM_EXPORTER=rvm`). The CPS it writes is Guile's, byte for byte,
  except psyntax session ids, gensym counters and the file name in
  source vectors. 58 of 76 files of a fixpoint check were identical;
  the other 18 differ only in the order of case dispatch, which follows
  symbol hashes.
- **Redefinition (10.6):** compiled code holds no purity facts, so
  nothing is recompiled; `%pure?` (auto-parallelism) reads the bindings
  each time it is asked.
- **Guile test-suite** (reference: Guile's evaluator, as `check-guile`
  runs it, 40,096 pass lines; procedure printing, addresses, file
  descriptors and temporary names normalized): 38,991 match, up from
  36,684 before M6 (raw: 38,518, up from 36,225); 84 files match fully,
  up from 58; no file does worse. The `eval` tests deferred from M4 pass
  except frame and stack introspection. What is left, by size: `numbers`
  (148, number printing and inexact corner cases), port internals
  (`ports`, `r6rs-ports`: Guile's buffer objects), GOOPS class lists of
  types rvm does not make classes of, `filesys` and `sandbox` (hang:
  `setitimer` and signal delivery), `types` (reads Guile's object
  layout through the FFI), Guile bytecode and ELF (`rtl`, `dwarf`,
  `cross-compilation`), sockets.
- **Parallel benchmarks** (`bench/par/run.sh`, seconds on 1, 2, 4 cores,
  rvm): `par-map` 0.89, 0.48, 0.33; futures tree 0.28, 0.19, 0.13;
  allocating `par-map` 2.85, 1.62, 0.79; `vector-map` 0.85, 0.50, 0.28.
  All at or below the M5 numbers.
- **r7rs-benchmarks:** all 56 print their result. Against Guile's JIT,
  one noisy run of all: faster on 34, 1.36x geometric mean (M5: 35,
  1.40x). Alternating runs against the M5 build on six call-heavy
  programs (tak, fib, takl, ack, lattice, nboyer) differ by less than
  the noise.

Deviations, all deliberate:
- **Default exporter is still stock Guile.** A cold cache needs Guile:
  rvm's compiler is itself loaded from the code cache, and the first
  export of the compiler's own modules runs on Guile. `RVM_EXPORTER=rvm`
  makes every later export self-hosted.
- **Programs compile at -O3, declaratively,** like `compile-file`, not
  like `guile FILE`. A program that names a reflective operation
  (`eval`, `module-ref`, `defined?`, `@@` and others) is compiled without
  sealing its private bindings, so they stay visible by name. A program
  that only hands a name to a library as data (a quoted list, a syntax
  object) keeps that one definition; names that are only compared or that
  an error report carries do not count (`compute-quoted-symbols` in
  `runtime/modules/language/tree-il/letrectify.scm`).
- **Frames are a stub.** `make-stack` returns one frame with no
  procedure, arguments or source; `,bt` prints that frame. Signal
  handlers are recorded and never delivered. Guile's bytecode, ELF and
  `load-thunk-from-memory` are absent (rtl, dwarf, `cross-compilation`
  tests).
- **Stack overflow:** `call-with-stack-overflow-handler` ignores its
  limit; the handler runs when the VM stack overflows, after unwinding.
  While an overflow is handled the limit moves into the reserved
  margin, half of what is left each time.
- **`#nil`** now differs from `#f` in one bit, so a truth test is one OR
  and one compare; `null?` accepts it.

**M7 status, 2026-12-08: done** (PRs 38 to 44; 40 relicensed the
repository to LGPL-3.0-or-later; 41 and 43 applied the lean-codebase
principle). Measured on the 4-vCPU cloud VM.
- **Guile test-suite ratchet in CI** (`tests/guile-suite`). The harness
  runs each file of Guile 3.0.9's test-suite in its own process with a
  300 s limit. It compares the normalized pass lines against the
  reference (stock Guile, `--no-auto-compile`). CI fails when a
  reference line outside `known-differences.txt` stops matching.
  - The first CI runs never finished: every file recompiled rvm's
    compiler into an empty per-file cache (210 s a file). Now the cache
    is shared, and each file takes seconds.
  - Result: rvm matches 40,543 of 42,948 reference pass lines (94.4%).
    75 of 173 files match fully. (M6 counted 38,991 of 40,096 with a
    different reference run; the new reference includes every file.)
  - The 2,412 lines rvm does not match are triaged in 24 buckets. Each
    bucket has an owner milestone: M8 2,168, M10 41, excluded 203. The
    largest buckets are port internals (621 lines), strings, SRFI-13/14
    and Unicode (470), SRFI-1 linear update (393) and sockets (102).
- **Excluded: 203 lines, above the 150 the plan assumed.** Guile
  bytecode and ELF 115, Guile object layout (`types.test` and the like)
  63, the C API 25. Each line is listed by name with its reason. Nothing
  else is excluded.
- **Self-hosted by default:** rvm exports CPS with its own compiler.
  Stock Guile is needed only for stage 0 of the bootstrap.
  `RVM_EXPORTER=guile` selects stock Guile.
  - Case-dispatch order no longer depends on symbol hashes
    (`language/cps/switch.scm`).
  - Export children run with every `RVM_*` variable stripped except the
    cache and optimization-level ones: a schedule is the program's.
- **Bootstrap image** (`rvm --image build|install|restage|update`,
  `tools/bootstrap.sh`).
  - Stage 0 is stock Guile. Stages 1 to 3 are rvm. Stage 2 and stage 3
    are byte-identical. Stage 1 cannot be: its macros carry Guile's
    psyntax session ids.
  - `tera --image update BASE OUT` makes the image of this tree from the
    image of an earlier one: it exports the files that changed, then the
    files that import one whose code changed, until no code changes; every
    file when the compiler changed. The files the compiler cannot start
    without are exported by an earlier tera (`RVM_STAGE0`), as stage 0 is
    by Guile. The result is byte for byte what the bootstrap gives.
    `./lab build` uses it (docs/lab.md).
  - The `fresh-machine` CI job (M12; it replaced `no-guile`) unpacks
    the release archive, which carries the stage-2 image, in a container
    with neither Guile nor Rust and passes all diff tests against
    recorded outputs and check-guile.
- **Bundles** (`tera bundle`, `interp/bundle.rs`, `(teramim bundle)`): an
  installed tree with `share/tera/code`, the compiled code of each of its
  files under the file's own name. Where that directory is, there is no
  cache, no compiler and no version to compare: a file has its code there or
  is evaluated. Code that says where its file is (`current-filename`) says
  `(%%rvm:here%% "NAME")` in a bundle and in what a library ships, and gets
  the name of the place where it is found.
- **Code cache:**
  - The key covers the macros and modules a file was expanded against,
    so editing a macro recompiles its users (`tests/cache.sh`). A file
    is its content: a changed modification time only makes tera read the
    file to compare. The key also covers a hash of rvm's primitives: the
    compiler folds constants with them, so a changed primitive means a
    cold cache (about 3 min of 4-core time).
  - `RVM_CACHE_LIMIT` evicts the least recently used entries, but never
    the compiler's own. `rvm --cache show|clear`.
  - Cold starts in parallel processes serialize on a lock file.
- **Imports are compiled ahead, in parallel** (`export-imports!` in
  `export/export.scm`, `tests/imports.sh`). The loader starts an exporter
  for one file, and what that file imports used to be exported on demand,
  one new process after another. The exporter now reads the import forms
  first (and quoted module names, for `resolve-interface`), follows them
  through the files that are not in the cache, and exports each in a fork
  of itself, one per processor, a file after its imports, the longest way
  to the end first. Meanwhile it compiles a module for nothing, so that
  later forks start with the compiler's code compiled. Why forks: a file's
  expansion changes the process (modules, macros, literals shared between
  files), and in one process 2 of 35 files compiled to something else.
  The reading is a hint: what it misses, or what fails, takes the way on
  demand, which also decides what happens in an import cycle.
- **`threads.test` hang:** 2,000 full runs, none bad. The isolated
  join-in-`SCM_TICK` case ran 10,000 times, none bad. What looked like
  hangs under stress were out-of-memory kills: each VM thread
  allocated its 256 MiB stack through mimalloc's zeroing path, which
  wrote every page. Stacks are now `MAP_NORESERVE` mappings.
- **Benchmarks** (`bench/harness.py`). Median of 5 alternating runs,
  wall time including start-up, peak RSS. Results are saved after each
  program, and a run can be resumed. Baseline:
  `bench/baselines/cloud-vm-4.json`. Set B has 23 programs, each with
  Guile's output as its expected result.
  - Set A: rvm faster on 32 of 56, geometric mean 1.30x.
    The slowest are `pi` 0.23x, `chudnovsky` 0.43x and `array1` 0.45x
    (bignums, arrays).
  - Set B: rvm faster on 6 of 23, geometric mean 0.76x.
    The slowest are `goops` 0.04x and `pi-digits` 0.09x. `hello` is
    0.44x (start-up, 20 ms against 9 ms).
  - Peak RSS is 5 to 8x Guile's (geometric mean). rvm's floor is about
    80 MB even for `hello`.
  - These are M9's targets.
  - Rerun check: **not met.** Between two full runs, the rvm/Guile ratio
    of 46 of 79 programs moved by 5% or less and 65 by 10% or less
    (median 3.8%). Allocation-heavy programs moved by up to 2x. For
    example, rvm's `earley` took 4.6 s, then 9.8 s, then 3.9 s, with the
    same binary and cache. Within one run, the times cluster. Probing
    `earley` gave 3.7 to 5.4 s with the same 4 collections each time:
    the variance comes from the host (page-fault and memory cost, CPU
    steal), not from rvm's work. The baseline therefore pools three
    runs (`harness.py merge`: 10 to 15 samples per program, median),
    and the harness records the hypervisor's steal time per program.
    A flagged program is rerun before it counts as a regression.
- **Guile bugs found:**
  - G11: srfi-18.test sends itself SIGUSR1 when compiled.
  - G12: `(* x -1)` is rewritten to `(- 0 x)`, which gives `0.0` for a
    flonum zero. Fixed in rvm's copy of `type-fold.scm`.
  - G13: `join-thread` returns before the thread has exited. Fix
    planned for M8.

Deviations:
- **The benchmark ratchet is not a GitHub CI job.** One full run takes
  about 4.5 hours, and the baselines belong to the 4-vCPU VM's machine
  class. GitHub's runners are another class. Milestone threads compared
  two full runs on the VM before merging speed-relevant work. (Now
  `./lab race` compares two builds, docs/lab.md.)
- **Excluded lines: 203, not under 150** (see above).
- **Optimization passes for M7's own code:**
  - Pass 1 was the suite harness's shared cache (210 s to seconds per
    file).
  - Pass 2 was the mapped VM stacks: 3.3 GB to under 150 MB of RSS per
    threads.test run.
  - Program speed and memory are M9.

**M8 status (runtime completeness, done 2026-12-09).**
- **Suite:** known differences 247 of 42,948 reference pass lines
  (excluded 206, M10 41); the M8 bucket is empty.
- **Command line.** The binary is `tera` (the crate stays `rvm`).
  `tera FILE ARG...` exports FILE while the VM boots. Every other
  command line, and FILE itself when auto-compilation is off, runs
  `runtime/shell.scm`: guile's `scm_shell`, which hands the arguments to
  Guile's own `(ice-9 command-line)` and evaluates the form it returns,
  after the meta switch (`\` and the script's second line). So every
  guile option exists and means what Guile's parser says. `--version`
  and `--help` name Teramim through Guile's packager fields.
  `--no-auto-compile` and `GUILE_AUTO_COMPILE=0` make `load` evaluate a
  file form by form (`%rvm-auto-compile?` in the kernel); modules found
  on the load path are compiled either way, and `%load-should-auto-compile`
  stays `#f` so that boot-9's `load` never writes Guile bytecode.
  `--dump`, `--cache` and `--image` are tera's own tools.
  `tools/tera-guild` (module `(rvm guild)`): `compile` fills the code
  cache, or with `-o` writes what a library ships (below),
  `disassemble` prints rvm code, `list`, `help`.
- **Shipped code** (`take_shipped` and `ship` in `load.rs`,
  `tests/shipped.sh`). A library ships exported CPS, not `.rvc`: that is
  the same for every machine and does not change with the backend. The
  file is a cache entry without the paths of a machine: the source and
  the dependencies are named as `%load-path` finds them, with their
  content. Taking one makes it the entry of the cache, in the place where
  the exporter would have run, and nothing after that knows of it. The
  entry is marked, so that building a package does not copy the code of an
  installed build. Teramim's own modules are not among the dependencies:
  the format's number (`CODE_FORMAT`) stands for them, or every release
  would refuse the code of the one before.
  Measured, first run on 4 cores, Teramim's library already compiled: 30
  files of Goblins 11.9 s from source, 1.2 s shipped, 0.07 s cached; the
  45 test files of Goblins 43.7, 16.0 and 11 to 12 s. Making the machine's
  code in parallel, in forks of the exporter as for missing imports, was
  slower (1.6 s): most files take less time than their fork.
- **check-guile.** `tests/guile-suite/check-guile.sh` runs Guile's own
  `guile-test` driver on `tera` the way `check-guile` does: one process,
  the evaluator. 172 of 176 files (the four in `check-guile-skip.txt`
  cannot run their top level here), about 70 s, 42,883 passes, 55
  failures, 59 errors; CI requires the totals and a floor of passes
  (`check-guile-passes.txt`). The harness (`check.sh`) stays the
  ratchet: one process per file, test files compiled.
- **`(ice-9 readline)` is not in M8** (2026-12-09):
  Guile's module is GPL (guile-readline) and cannot ship, so it needs a
  module of our own over a Rust line editor; it moves to M10 with the
  REPL and debugger work.
- **`equal?`** asks its generic about two instances of one GOOPS class,
  wherever they meet: inside a structure, in `member`, `assoc`, `delete`
  and in hash tables. Native code cannot call a method, so the comparison
  answers `NeedsGeneric` there (`object::equal_with`) and the primitive
  redirects to its Scheme version (`%equal-by-generic` in kernel.scm),
  which starts over. Comparisons without instances stay native.
- **CI:** `guile-suite` and `bootstrap` are required checks; the suite
  job stops at the first test file with a regression. The local loop
  runs chosen test files (`check.sh OUT NAME.test...`, CLAUDE.md).
- **GOOPS** has a class for every named vtable, port type and
  libguile smob that exists here; guardians are applicable structs.
  A generic dispatches through a native dispatcher (a struct with
  `F_DISPATCH`, `runtime/goops.rs`): it searches the generic's cache of
  effective methods linearly up to 8 entries and through a hash index
  beyond, where Guile builds one closure per class combination. Our copy
  of `oop/goops.scm` (runtime/lib) builds it; adding an entry keeps the
  dispatcher's identity. Interpreter, `dispatch` and the call stencils
  all resolve it. Each unknown-callee call site the JIT compiles has a
  two-word cache (`goops::SiteCell`, root words): an entry naming a
  generic, its dispatcher and up to 4 (method, class) rows, checked
  inline against the first argument's struct vtable; the dispatcher's
  helper refills it (at most 8 times, then the site stays on the
  dispatcher). A row is valid while the generic keeps that dispatcher.
- **Hash tables** use libguile's sizes and its grow and shrink rule (a
  table prints its size). **Procedure metadata** (docstrings,
  properties) travels from the CPS to the code object.
- **Bytevectors:** `bytevector-slice` shares storage (a slice names
  its owner and an offset, as shared substrings do); literals are
  read-only; integers of any width. **Dynamic states** are real:
  `with-dynamic-state` pushes a dynamic-stack entry that holds the state
  outside the extent, as a fluid binding holds the value it replaced.
- **Continuations** (`continuations.c`, `dynstack.c`): a full
  continuation is reinstated in two steps, first the stack slice, then
  each winder of the extent it enters, run on the reinstated stack
  before its dynamic-stack entry is pushed. A fluid binding of a
  captured extent is a box shared by the live entry and the copy, so a
  re-entered `parameterize` sees the value the extent had when it was
  left. `with-continuation-barrier` pushes a barrier entry: a full
  continuation may be called only where the innermost barrier is its
  own, and a delimited one that contains a barrier is not resumable.
- **`load`** expands a file in the module it is loaded from: the
  exporter's fresh user module gets that module's imports, and a file
  whose loader defines macros of its own, or that defines more than
  one module (G20), is evaluated form by form.
- **Quoted data** follows Guile's evaluator (G14).
- **Ports** follow libguile's model: every port has byte buffers that
  Scheme code can read (`(ice-9 ports internal)`, suspendable ports),
  encodings other than UTF-8 and Latin-1 go through iconv, and soft,
  custom binary and transcoded ports are one kind of port whose stream
  is a vector of Scheme procedures. A primitive never calls Scheme
  (section 3): when a buffer must be filled or flushed by such a
  procedure, the primitive redirects to a kernel procedure that does it
  and calls the primitive again.
- **Sockets and name lookups** (`socket.c`, `net_db.c`, `poll`) wrap
  libc one call each.
- **`primitive-fork`** forks while the other threads are stopped at a
  safepoint, so the child's heap is consistent. In the child the other
  threads no longer exist: the JIT compiler thread is restarted, and
  parallel constructs run on the one thread.
- **Top-level name caches** are per name and procedure, not per name
  and file, which gives the evaluator's answer when a module gains an
  import in the middle of a file (G15).
- **Asyncs and signals** (`async.c`, `scmsigs.c`): each thread has an
  interrupt record (pending signals, queued thunks, how to wake it).
  A poll that finds work leaves the procedure as an error would, and
  the interpreter calls the kernel's async runner above the interrupted
  frame, then executes the poll again; native code needs no new exit.
  The C signal handler only writes the signal number to a pipe; one
  Rust thread reads it and marks the target thread. An async,
  from a signal or another thread, ends every wait, and what waited goes
  on where it was. There are two ways to wait: on a condition variable of
  the runtime (`sleep`, locks), which the marking thread notifies, and in
  a system call, always made through `asyncs::wait`, which it ends with a
  signal of its own (EINTR). That signal can come just before the call
  starts, so a helper thread repeats it until the call is over. `wait`
  has no other result for an async than `Interrupted`, so a primitive
  cannot forget it. It then runs the async through a redirect and is
  called again; what it did before the wait is kept: a reader puts back
  what it took from the port, output that is not written stays in the
  port's buffer and the kernel writes it (as for ports made in Scheme),
  and `sendfile`, `system*` and `wait-condition-variable` go on in a
  second primitive that gets their state (`asyncs::resume`). Delivery at a poll is
  edge-triggered, so the runner's own polls do not start a second one.
  `spec/Asyncs.tla` models this. It found that asyncs still queued
  when one left non-locally were not announced again (they ran at the
  next mark or sleep); the runner now announces them on the way out.
  Guile drops them (G22). Queued thunks run newest first, as in Guile.
- **Numbers** follow `numbers.c` where it is observable: the reader of
  number syntax is a port of libguile's, function for function (`#`
  digits, exponent markers, polar forms, the out-of-range exponent
  error); complex arithmetic treats a real operand as having no
  imaginary part and divides with scaling; the transcendental functions
  take complex arguments with libguile's formulas; `expt` with an
  integer exponent squares. There is one NaN, so `eqv?` on immediate
  flonums stays bit equality. Two of Guile's compiler passes assumed
  heap flonums or the compiler's own answer and are adjusted (G16, G17).
- **Strings and characters** take their data from where Guile takes
  it. Case mapping, general categories, normalization, combining
  classes and character names come from libunistring, linked like
  libguile links it. The standard SRFI-14 sets are Guile's own static
  tables (`runtime/charset_data.rs`, written by `tools/gen-charsets.scm`),
  and `char-alphabetic?` and its siblings are membership of those
  sets, as in `chars.c`: the sets are older than the machine's Unicode
  library and the two disagree on about 4,000 characters. Strings own
  their characters, except those made by `substring/shared`: such a
  string is a length, an owner and a start, told apart by a header
  flag in the one function that finds a string's characters.
  `symbol->string` and `substring/read-only` give read-only strings.
- **Resource limits:** `gc-stats` reports real counters and
  `call-with-stack-overflow-handler` lowers the stack limit for its
  extent, which is what `(ice-9 sandbox)` needs to stop a runaway
  program. A handler that returns (a number of words of Guile's VM
  stack to add) does not resume the call: the overflow error is raised.
  Listed as an exclusion (2026-12-09).
- **Collected ports:** a port that is collected while open comes back
  through a guardian and is closed after the collection, which flushes
  it, as libguile's port finalizer does; a revealed file port stays
  open. **Weak vectors** are a type of their own (a length and a
  weak-value table).
- **Cold start:** stage 0 compiles rvm's copies of Guile's compiler
  passes once with stock Guile instead of interpreting them at every
  export, and a quoted constant is written once per file. A cold cache
  fills in about one minute (5.5 minutes before the fix).
- **Modules that import each other** (since 1.1.9): an exporter reads
  which files a file imports and which of them import each other in a
  circle (`missing-imports`, export.scm). A circle is one job: a process
  evaluates all its files once, and then forks once for each file to
  compile it, as Guile compiles a file in the process that loaded the
  others. What an exporter finds by no reading, such as an autoload that a
  macro uses, it evaluates: an exporter starts no other for a file of the
  program. Before 1.1.9 it did, each of those started more, and for
  modules that bring each other in by autoload this had no end (Guix:
  200 processes until the memory was full; 12 files are enough).
- **Files that do not compile** (since 1.1.9): what they compile to is a
  call that has the evaluator run them (`evaluated-text`, export.scm), so
  that they are in the cache like the others, with what they depend on.
  The evaluator prints Guile's warning once it has run the form that the
  compiler could not. Such files are common in Guile programs: a macro
  that calls a procedure of its own file, or whose expansion contains a
  procedure. Only the tools that need code (`tera-guild compile`,
  `tera bundle`) give an error.

- **Speed against M7.** All 79 programs of sets A and B ran on the M8
  binary (3 runs). The cloud VM was about 20% faster that day than on
  the baseline day (median time against the baseline: A 0.80, B 0.85),
  so the programs that stood out were run again, alternating with the
  M7 binary built from its tag. One was really slower: `io-read-lines`
  2.2x (`read-line` took one character at a time through the new port
  code). Outside the sets, text in the C locale was up to 8x slower than
  M7 (the encoding is ASCII there, which goes through iconv, one call
  per character) and a string port cost 500 ns to make (55 ns in M7).
  Two passes: `read-line` moves a run of buffered ASCII at once; iconv
  answers for one-byte inputs are remembered per encoding (each
  conversion starts from the reset state, so an answer depends only on
  its input); string ports get 64-byte buffers instead of 1,024. After:
  `io-read-lines` 0.9x of M7; in the C locale `read-char` 0.9x and
  `display` 0.3x of Guile's time, `read-line` 0.35x; a string port
  150 ns. Not fixed: start-up is 1.7 ms longer than M7 (`hello` 20.5 ms
  against 18.8 ms, minimum of 60 runs), because the kernel is a quarter
  larger; start-up is M9 work. The benchmark harness runs under
  Python, which sets a UTF-8 locale for its children, so sets A and B
  never measure the C locale.

**M9 status (single-thread speed and memory, done 2026-12-14).** PRs 54
to 60. Measured on the 4-vCPU cloud VM against Guile 3.0.9 compiled at
`-O3`, 3 alternating runs per program (the criteria say 5; one run of
both sets takes two hours), results in
`bench/baselines/m9-cloud-vm-4.json`. The record-allocation change of
PR 60 came after that run.

| Criterion | Target | Result |
|---|---|---|
| Set A faster | 50 of 56 | 48 (ack and sboyer are at 0.98x) |
| Set A, none below | 0.9x | 5 below: array1 0.48, chudnovsky 0.67, pi 0.73, string 0.75, gcbench 0.81 |
| Set A geometric mean | 1.8x | 2.05x |
| Set B faster | all but bignums | 20 of 23: hello 0.52, repl 0.50, bytevectors 0.70 |
| Start-up (hello) | at or below Guile | 13 ms against 6.5 ms |
| Peak RSS, geometric mean | 1.25x | 3.5x (set A 4.1x, set B 2.5x); 70 of 79 programs above 2x |
| Test-suite ratchet | unchanged | unchanged (247 known differences) |

The misses, each with what explains it:
- **array1 (0.48x).** Guile at `-O3` deletes the vectors the program
  never reads (0.8 s, 9 MB; at `-O2` Guile needs 2.5 to 4.6 s, Teramim
  3.0 s). Teramim keeps `make-vector` and `vector-set!` as high-level
  primcalls that carry their type check, so dead-code elimination
  cannot drop them. Candidate: split the checks from the operations in
  the primcalls `(rvm lower)` keeps.
- **string (0.75x).** 35% of the time is `memmove`: strings are flat
  UTF-32, four times Guile's bytes for Latin-1 text. Candidate: narrow
  storage (the string representation decision of M8, postponed again).
- **gcbench (0.81x; 0.88x after PR 60).** Marking is 1.0 s of 2.1 s, 41
  collections. The heap grows to 2 times the live size, not 3 as before
  M9: that choice costs 10 to 18% on programs that allocate a lot and
  saves 13 to 44% of their RSS. With 3 the program runs in 1.8 s
  against Guile's 1.86 s.
- **pi, chudnovsky, hello, repl, bytevectors.** All run under 0.3 s.
  Start-up is 13 ms (1.4 ms process start, 5 ms code and constants from
  the cache, 6.5 ms running the boot files; flat profile), and code
  that runs for a tenth of a second is interpreted while it is being
  compiled (pi: the interpreter and Cranelift are the top of the
  profile). Candidates: a boot heap snapshot or a code image that
  needs no relocation (plan step 7, not built), cheaper compiles (plan
  step 9, not done).
- **slatex (0.90x).** Inside the noise of the machine: 4.3 to 4.7 s
  for Teramim and 3.9 to 5.4 s for Guile across the day.
- **Peak RSS.** A program that does nothing needs 23 MB (Guile 16):
  the Rust allocator holds 18 MB after boot, the first heap is 8 MiB.
  The JIT adds 7 MB and more with the size of the code, and on
  programs with large functions the compile is the peak (`compiler`:
  39 MB without the JIT, 680 MB with it; see section 9). A limit on the
  size of compiled functions was tried: `compiler` 316 MB and 10%
  slower at 8,000 instructions, and not adopted, because the functions
  it leaves interpreted are hot ones. Pairs are 24 bytes against
  Guile's 16. 1.25x needs headerless pairs, a smaller allocator base
  and a JIT that makes less IR; none of it is in M9.

Decided during M9: no boot heap snapshot in M9;
heap growth factor 2 and first heap 8 MiB; two compiler threads (speed
over RSS); array1 and narrow strings left as candidates; G21 (loop
hoisting of box reads) stays open for M11.

**M10 status (debugging and introspection, done 2026-12-15).** PRs 61
and 66.

| Criterion | Target | Result |
|---|---|---|
| Test-suite differences | only listed exclusions | 208 known differences, all EXCLUDED; the M10 bucket is empty |
| Backtrace from JIT code | every frame Guile names | `rvm/tests/backtrace.rs`: interpreter, JIT and eager JIT print what `guile FILE` prints |
| statprof, named procedures | 95% of samples | peval, nboyer, tak: every sample in a named procedure |
| Frame metadata, set A | at most 2% slower | geometric mean 0.994 against main before M10 (3 alternating runs; the machine moves single programs by 10%) |
| Frame metadata, code cache | at most 10% | 9.8% (compiled code 8.1%, exported CPS 11.3%) |

- **Debug tables.** Every function carries one byte blob (`Func.dbg`,
  `rvm/src/code/debug.rs`): name, source positions by pc, arities, the
  clauses of a `case-lambda`, and the names of the slots by pc range.
  Nothing reads it until a tool asks (`%function-debug`), so it costs
  cache size and no run time. Addresses for the tools are function id
  times 2^24 plus pc; a primitive is 2^56 plus its index.
- **Frames** are read from the two header words every frame has
  (section 3), so the walk is the same for the interpreter and the JIT
  and needs nothing from native code. A primitive that raises gets a
  frame of its own, so that it is in the backtrace as in Guile. A
  stack (`make-stack`) is a copy: `frame-local-set!` raises. Bindings
  list the named slots that hold Scheme values; unboxed locals and the
  free variables of a closure are left out.
- **`runtime/lib`** holds modules that only Teramim loads and is first
  on its load path: `(system vm debug)`, `(system vm frame)`,
  `(ice-9 readline)`, `(system base types)` (its interface only:
  `scm->object` raises, since no object here has libguile's layout).
  `runtime/modules` is also read by stock Guile at stage 0. A replacement exports what Guile's module exports, with the
  same kinds (records where Guile has records), because Guile's own
  modules are compiled against it.
- **VM hooks.** `run::run` picks one of two instances of the same
  engine (`engine::<DEBUG>`). The debug one runs while the trace level
  is above zero or a hook is running; it never enters native code, and
  the two hand over at a poll. So code that is not traced pays nothing:
  the poll flag is the only thing JIT code looks at. Events: apply at
  the entry of a function, return after the values are placed, next and
  abort at the start of a label. Each calls the kernel's
  `%rvm-run-hooks` in a frame of its own (`RA_HOOKED`), which hands the
  frame to Guile's hook lists. Traps, `,trace`, `,break`, `,step`,
  `,next`, `,finish`, statprof's call counts and `(system vm coverage)`
  are Guile's own Scheme modules on top of that.
  Different from Guile: hooks fire whatever the engine (Guile needs
  `(set-vm-engine! 'debug)`, and a script that forgets it gets
  silence); the next hook fires once per label, not once per
  instruction (the instruction sets differ; a source line still gets
  its event); kernel procedures are invisible, as the C functions they
  stand for are in Guile; a hook that leaves non-locally gets the trace
  level it had restored.
- **Breakpoints** (`tera --batch`, `runtime/lib/teramim/batch.scm`) are
  places in the code: `Func.stops`, the sorted pcs where a function
  stops, one of the hook events. The debug engine asks it at each label
  start and entry, so the cost does not grow with their number, and a
  function without any has an empty list. A trap of Guile's compares every event with
  its own address instead. `%function-places` gives the pcs where a
  function can stop. `(%batch-debugger! compiled stop)` installs the two
  procedures: one is told of each file of the program after it is
  compiled and before it runs, which is when its breakpoints are set, so
  a file that loads late has them too; the other runs at a stop, in the
  thread that stopped. While there are breakpoints every new thread
  starts in the debug engine and loops are not divided by themselves.
  The program is compiled as for `--debug`; its loops are neither peeled
  nor rotated, because the copy of a turn has no variables to show.
- **`(teramim tls)`** is TLS for `(web client)`, on rustls
  (`rvm/src/runtime/tls.rs`). A connection in Rust turns bytes into bytes
  and never touches a socket; the Scheme module moves them through the
  port it was given. So a TLS port waits as any port does, and threads,
  fibers and the collector need nothing new. After the handshake only
  writing sends (an answer that TLS owes goes out with the next write),
  so one fiber can read while another writes. The cryptography is
  aws-lc-rs, rustls' default: 3.7 MB of binary, and only a C compiler to
  build. ring would be 2 MB less, but has no P-521 and no post-quantum key
  exchange.
  Replaced: `(gnutls)`, Guile-GnuTLS's interface over `(system foreign)`
  (until 1.1.5). It let programs use `(gnutls)` directly, but `https`
  needed libgnutls on the machine.
- **`(ice-9 readline)`** is our module (`runtime/lib/ice-9/readline.scm`)
  with the interface of the Guile manual, over the rustyline crate
  (MIT): line editing, history, completion through
  `*readline-completion-function*`, matching parentheses, the readline
  port, `activate-readline`. The history file is plain lines at
  `$GUILE_HISTORY` or `~/.guile_history`, so Guile and tera share it.
  Since the REPL work (2026-12-23) `top-repl` activates it by itself on
  a terminal; an expression over several lines is one input (one line
  in the history file), with colors from `runtime/highlight.rs`, which
  also color the results. What was typed is the source text of the file
  `<prompt>`, so error reports at the prompt show it.
  `rvm/tests/readline.rs` drives a REPL on a pseudo-terminal.
- **Several clients in one REPL** (2026-12-23). `(teramim nrepl)` is an
  nREPL server that `top-repl` starts on a socket file; `tools/tera-repl`
  (`(teramim nrepl-client)`) is a client of it. A connection has a thread
  that answers everything but evaluations; a session has a thread that
  evaluates, and outlives its connections. `(teramim repl)` holds what
  the terminal and the sessions share: the source text each client typed
  (`<prompt>`, `<NAME>`; the text of `<NAME>` outlives the session, as the
  functions defined there do) and the open errors. An open error is a stack
  object, which copied its frames, so the code that failed has ended and
  no thread waits. An interrupt is an async on the session's thread that
  checks there that the job still runs. `rvm/tests/nrepl.rs` runs several
  clients at once.
- **Live code** (2026-12-23). Guile's command line picks the debug VM
  engine for a REPL and for `--debug`. Here that means: the program's own
  files compile "live". The environment string of the export starts with
  `live`, so the two forms of a file have two cache entries. The module is
  not declarative, so every call goes through its variable, and the CPS
  text says `(keep-arguments)`, so liveness keeps the arguments of a
  function, and its closure, until it returns. A tail call to `error` is
  not one, so its caller has a frame.
- **Going on from a frame.** `%call-in-frame` (kernel.scm) makes a
  delimited continuation of the copied stack of an error, from a frame out
  to the prompt of its evaluation (`%frame-continuation`), and runs a
  thunk in it: the call again, or the values to return. It can do so many
  times and on any thread. For this each entry of the dynamic stack knows
  the frame that made it. The call goes through the variable that held
  the function when the error happened, so it finds a new definition.
- **Interrupts at the REPL.** An interrupt runs an error handler where it
  lands, and the handler opens a prompt there. So the loop, the error
  handler and what holds a lock of the REPL (`exclusively`) run with
  asyncs blocked; reading, a command, an evaluation and a reload let them
  in (`interruptible`, `(teramim repl)`), each inside a catch.
- **Reload and save** (`(teramim definitions)`). The loader notes the
  program's files (`%note-live-file!`). Of each file the REPL keeps the
  forms that run now. A reload compares them with the text on disk and
  runs the definitions that differ, and the functions that moved, so that
  errors show the right line. A thread looks at the files every 0.3 s and
  takes one that is the same twice; an evaluation looks first and takes
  what is there. A definition typed at a prompt is a change until the
  form in its file is equal to it.
- **Language server** (`(teramim lsp)`). One more client of the REPL: it
  turns LSP requests into the operations of `(teramim nrepl)`, on a
  connection to the REPL of the directory, or to itself over a socket
  pair. `(teramim check)` compiles a text to CPS in a module of its own
  and collects the errors and warnings, so a check runs nothing but
  macros. `rvm/tests/lsp.rs` is its editor.
- **Assembler and friends** (plan step 6) needed no work:
  `(system vm assembler)`, `(system vm linker)`, `(system vm elf)`,
  `(system vm dwarf)` and `with-target` run as Guile's Scheme
  (`tests/diff/assembler.scm` compiles to bytecode for two targets and
  reads the ELF and DWARF back). A `.go` file of Guile's on the compiled
  load path is ignored; the source is loaded.
- **`load` compiles again.** Since M8 a file loaded from a script was
  run by the evaluator (20 to 30 times slower): boot-9 gives
  `(guile-user)` an autoload of the compiler, which the kernel took for
  an import it could not name for the exporter. Found by profiling a
  loaded benchmark. The definitions of a loaded file are kept (only the
  program itself is sealed at `-O3`).
- **The test-suite has two modes.** The reference was always Guile's
  evaluator (`--no-auto-compile`), and because of the `load` bug tera
  evaluated the test files too. `run.sh` now says so (`GT_COMPILED`
  unset: evaluate; `1`: compile).
- **statprof** lists Scheme procedures only: a primitive gets a frame
  when it raises, not when it runs, so its samples go to its caller.
  Guile lists `reverse` or `assq` as lines of their own.

Open after M10, found by running the suite compiled against compiled
Guile (40,987 reference lines; 273 do not match, 208 of them the known
exclusions and 68 more class lists in goops.test that depend on what
was loaded): a file that does not compile stops tera, where Guile
warns and evaluates it (srfi-10.test; done in 1.1.9); variadic numeric primitives
print `#<procedure > _>`, Guile `(#:optional _ _ . _)`; one srfi-18
line that depends on when a top-level name is looked up. A compiled
ratchet in CI (second reference file) is not built.

Decided during M10: rustyline as the line editor;
`frame-local-set!` raises; bindings leave out unboxed locals and free
variables; backtraces are compared with what `guile FILE` prints, not
with Guile's REPL; two more suite lines EXCLUDED (source properties on
a flonum: flonums are immediates here; `current-reader` in
compiler.test: needs `load-thunk-from-memory`); hooks differ from
Guile's as listed above; the suite ratchet stays in evaluator mode.

**M11 status (multithreading, done 2026-12-15, PRs 67-73, 77, 78).**
- A task never folds its base heap into another task's heap (PR 67: the
  abandoned-fork corruption found under GC stress); `race_point()` under
  `jitter=N` (`RVM_SCHEDULE`) and tests/stress/abandoned-forks.scm in CI.
- What a fiber swaps is one `Context` struct (PR 68).
- **Parallel marking:** a global collection marks alone for its first
  65,536 objects, then with `RVM_GC_THREADS` threads (default: the number
  of processors): mark bits and granule live bits are atomic, an idle marker
  takes the oldest half of a busy one's stack (shared only while idle
  markers outnumber the chunks waiting, else a busy stack was shredded
  into one-entry chunks: 1M-pair tree 29 ms on one thread, 20 to 12 ms on
  four; gcbench longest pause 23 to 18-20 ms, Guile 20-21). Sharing is
  paid for by measurement, not by stack shape (PR 77): a marker offers
  work at most every 64 scans, and stops while the chunks taken so far
  average under 1,024 scans; idle markers poll before they sleep (the
  world is stopped, the cores are free) and a share wakes only a sleeper.
  A list keeps the stack at one or two entries: before, markers passed
  single cells around, a futex wake each (paraffins 12.5 s against 3.7 s
  with one marker, 1.3M context switches; now 3.9 s, M10 3.6). Weak processing and the
  sweep stay on one thread. Mark phase at 960 MiB live: 523-596 ms on one
  thread, 207-213 ms on four (`RVM_COST=FILE` has the mark time of each).
  tests/diff/gc-parallel-mark.scm covers weak tables and guardians.
- **Locks:** a mutex's state is one atomic word (the owner); taking a
  free one is a compare-and-swap, and unlock wakes a sleeper only when
  one is counted. A condition variable counts its waiters: signal and
  broadcast with none do nothing. lock+unlock 60 to 32 ns (two primitive
  calls are 16 of it), signal with no waiter 164 to 9 ns (Guile 73 and
  31 ns).
- **Circles of threads:** a thread that has a mutex and is about to sleep for
  another one puts itself in a list (`WANTS`), and first follows owner and
  wanted mutex from thread to thread. If that leads back to it, nobody in
  the circle can wake, and `lock-mutex` raises. A thread without a mutex
  cannot be in a circle and looks at nothing.
- **Loading modules:** a module has a mutex while it is loaded
  (kernel.scm, `%with-module-lock`). Where waiting for it would close a circle,
  the thread goes on with the module as it is, notes that, and waits for the
  rest when its own module is there. Who looks a module up finds it first and
  asks after that whether somebody loads it: the other way round, a load that
  starts in between goes unseen, and half a module is used. boot-9's one lock for all is only for
  the tables of modules.
- **Cancellation interrupts:** a fork records the stolen fork its maker
  ran (its parent); a fork is cancelled when it or an ancestor is. A
  cancel of a running fork sends an async to every thread with a task
  queue; each aborts to the prompt of `%run-stolen` (`%task-escape`) if
  the fork it runs is cancelled and its thunk is inside that prompt
  (`%task-arm!`), so this never happens between the steal and the finish.
  It is not a throw: the fork's own `catch` and handlers must not see it. The same holds
  for every async (a signal handler may throw too): between the steal
  and the finish they wait, except inside that catch. A worker
  between two forks takes its asyncs inside a catch of its own. An escape from the
  fork stops there as well: `%push-task!` puts a boundary on the dynamic
  stack that hides the prompts below it, which belong to whatever the
  thread was doing when it took the fork. Workers run
  with asyncs unblocked. A cancelled fork stays CANCELLING after it
  ends, so forks it made still see it. tests/diff/par-cancel.scm: an
  element that never ends no longer keeps a worker busy.
- **A finished fork's heap leaves its thread:** it becomes part of the
  heap of whoever waits for the fork, and that owner frees what it does
  not reach. So a root of a thread must not outlive the operation it
  serves (the buffer of a port read or write, `ports::with_buffer`).
  A process-wide root (`object::root`, `Root::set`, `root_words`) has no
  such end, and a local collection does not scan it: it publishes the
  value it holds.
  tests/diff/futures-ports.scm, futures-escape.scm, futures-goops.scm.
- **Automatic parallelism, extended:** `vector-map` and
  `vector-for-each` of `(rnrs base)` and `(scheme base)` with any number
  of vectors (unequal lengths go to the sequential loop); `(srfi
  srfi-43)` `vector-map`, `vector-map!`, `vector-for-each`; `array-map!`
  (`array-map-in-order!` stays sequential). One engine: a tree of forks
  over indices that builds chunks (`parallel-build`). `vector-map!` and
  `array-map!` store after all calls, in order; when a call raises, the
  sequential loop runs again (the procedure is pure) so the elements
  before it are stored as Guile stores them. Known difference: a pure
  procedure that reads the target of `vector-map!`/`array-map!` sees it
  unchanged (both leave the order of calls unspecified). 64 calls of
  (fib 28): 0.22-0.24 s sequential, 0.06-0.07 s parallel on 4 cores.
  Array kernels other than `array-map!` and reordered reductions are
  not done.
- **ThreadSanitizer** (tests/tsan.sh, CI job `tsan`): a nightly build
  with std instrumented and the system allocator runs the threaded diff
  tests, also under collection stress and the seeded scheduler; any
  report fails. Its first run found a real race: a thief finishing a
  fork installed the maker's heap on its own mutator for a moment and
  wrote back that heap's bump pointer while the maker could be
  allocating there (`finish_task` now stops at the base heap). mimalloc
  gave only false reports (TSan does not see its synchronization).
- **Runs in turns** (`RVM_SCHEDULE=seed=N`, rvm/src/interp/schedule.rs;
  how to use it: docs/lab.md): one thread at a time runs Scheme, and a
  seeded generator decides at which polls it hands its turn on and to whom.
  - Polls are counted over all threads, and time is that count: 100 ns
    each. A thread that waits for a lock, a fork, a time or a descriptor is
    parked. When all are, the clock goes on to the first time or timer
    (`alarm`, `setitimer`); only if something can come from the world,
    one of them waits for that in real time.
  - Forks are promoted every 64 polls instead of by the heartbeat thread,
    the JIT compiles on the calling thread, steal victims follow the order
    of creation, ticks of fibers count polls, and signals that the program
    sends itself reach their handler at once.
  - A thread that waits for its turn is in native state, so any thread can
    collect.
  - Not repeated: what other processes and the network do meanwhile, and
    the order of threads that wait in the few calls without a descriptor
    (`flock`, `waitpid` for any child).
  - A poll looks at the schedule only on its slow path: without the variable
    it costs nothing (23 benchmarks, 0.996 of the time before).
  - tests/lab/run.py (CI): 8 seeds x 3 runs of a schedule-dependent
    program, each seed always prints the same, and not all seeds do. All programs of tests/diff repeat, and print what
    they print without a schedule.
- **Local collections take the garbage of tasks:** in parallel mode a
  task heap's local budget starts at 1 MiB (was 8 MiB, the same as the
  global floor, so the global budget always ran out first: 149 global
  collections and 0 local ones on bench/par/alloc), the global limit
  grows by 2 MiB per task heap and per further thread that allocated
  since the last global collection (idle workers do not count), and what a local collection frees no
  longer counts toward the next global one. bench/par/alloc on 4 cores:
  149 global collections (93 ms of stopped world) to 1 global and 1,022
  local; 2.96 s on one core, 0.85 s on four (3.5x; Guile 2.58 / 2.95).
- **Coarse scaling (step 2), measured:** par-map of 64 x fib 30 inside
  the program: 0.17-0.20 s on 4 cores against 0.60 s on one (3.0-3.5x);
  all 64 forks stolen, a link of the chain is stolen 0.1-0.2 ms after its
  promotion. What is left: new threads wait 3-5 ms for a CPU at the first
  fork, the 64 equal elements end unevenly on 4 threads, start-up is
  25 ms (Guile 15), and run-to-run noise on this VM is 5-10%. No lock or
  shared counter showed up.
- **Fibers (10.7):** the bundled `(fibers)` is the Fibers library at a
  pinned commit (runtime/lib/fibers, README lists the changes), on the
  native fiber switch: preemption from a runtime tick, suspending port
  I/O and timers through epoll (rvm/src/runtime/epoll.rs), the web
  server. Its own test-suite runs in CI (tests/fibers/run.sh). Still as
  at M5: scheduler threads are not task workers and a fiber has no heap
  of its own. spec/HeapTreeDynamics.tla model-checks the tree's changes of
  shape (abandoned forks, detached heaps); TLC finds the P15 trace without
  the PR 67 guard. A fiber stack reserves 32 MiB of address space (was
  1 MiB: a signal to 10,000 waiters overflowed it). Thread-local fluids
  follow the thread, except a binding a fiber made, which follows the
  fiber.
- **Dynamic states:** a thread's state is a table from fluid to value
  (rvm/src/object/fluids.rs) with only the fluids that differ from their
  default, so a copy (a thread start, `current-dynamic-state`) costs what
  is set, not every fluid ever made. The thread's own table is weak in the
  fluids: a collection takes out the dropped ones. (Fluids had numbers
  that were never reused, and every exception caught makes a fluid: the
  states grew for as long as the program ran.)
- **A fiber runs inside its resumer's prompts** (PR 78): an
  `abort-to-prompt` that finds its tag only in the code that resumed the
  running fiber runs the fiber's unwinders, ends the fiber
  (`%fiber-leave`) and continues the abort in the resumer, as in Guile,
  where a fiber is a delimited continuation on its scheduler's stack.
  Before, `cancel-thread` of a scheduler thread failed when it landed
  in a fiber (upstream `run-fibers` stops its helper threads so).
  tests/diff/fibers-cancel.scm.
- **Exit criteria (4-vCPU cloud VM; bench/par/run.sh, wall s on 1/2/4
  cores, tera vs Guile 3.0.9):**
  - Coarse CPU-bound: parmap 0.66/0.37/0.19 vs 0.88/0.45/0.24; futures
    0.22/0.13/0.08 vs 0.24/0.14/0.09. Wall time at or below Guile: met.
    Speedup at 4 cores at least Guile's: futures 2.75x vs 2.67x met;
    parmap 3.47x vs 3.67x missed (tera's one-core time is 25% lower, and
    its 25 ms start-up, Guile 15 ms, is part of every run).
  - Allocating par-map: 2.96/1.55/0.85 (Guile 2.58/2.13/2.95): 3.48x on 4
    cores against 3.5x: missed by 0.02x (within noise).
  - No global lock on a hot path: none found while measuring step 2;
    `perf` is not available in the container, so the plan's perf check
    was not done.
  - Marking 2.5-2.8x on 4 threads at 960 MiB live; gcbench longest
    pause 18-20 ms vs Guile 20-21 ms: met.
  - Set A against the end of M10 (wall time, median of 3, all 56
    programs): geomean 1.02 with the default workers, 0.99 with
    `RVM_WORKERS=0`. The 2% bound is met with workers off and missed by
    a hair with them on; single programs move 10-25% between runs on
    this VM (primes 1.41x in the sweep, equal to M10 when rerun), so the
    difference is below what it can measure. CPU time is higher where
    collections are big: parallel marking spends 8-13% more CPU on the 7
    heaviest programs (wall 0.87x); with `RVM_GC_THREADS=1` they are
    0.99x of M10.
  - Fibers: the library's suite passes (11, 1 skipped as on Guile);
    bench/fibers ping 0.90 vs 1.31 s, spawn 2.28 vs 5.47 s, chain 0.89 vs
    0.90 s (a tie); 10,000 echo connections: met; a fiber in an infinite
    loop does not stall the others (preemption.scm): met.
  - 1,000 runs with no hang: threads.test and future.test 1,000 each (0
    bad); Fibers suite: 1,000 rounds of its 9 fast tests (0 bad); basic
    and concurrent-web-server (64 s a round together) were not run 1,000
    times.
  - TLA+: every spec checks in CI, HeapTreeDynamics.tla included;
    cancellation through asyncs is not in a spec.
- **Not done from the plan:** fibers on the task workers with a heap per
  fiber (10.7: scheduler threads are their own; no per-fiber heap);
  mutex lock+unlock 32 ns against the 20 ns target (16 ns of it is two
  primitive calls; inlining them in the compiler is the next step);
  concurrent marking (step 1: only if pauses still mattered; they are at
  Guile's level); the perf check.

**M12 status (release, done 2026-12-15, PRs 81 to 85).**

- **Install (step 1, PR 81).** `make install` and the release archive
  put the binary, the runtime and a bootstrap image under a prefix; the
  first run fills the code cache from the image: the compiler and every
  module of the library (`export/libraries.scm`), so that a first use of
  one compiles nothing. `interp::load::Layout`
  decides once, from where the executable is, whether the tree is an
  installed one or the source tree. CI job `fresh-machine` runs the
  archive in a container with neither Guile nor Rust.
- **Robustness (step 4).**
  - *Code cache.* Every cache file (exported CPS, compiled code,
    manifests) ends with an 8-byte checksum; one function reads cache
    files and one writes them. A file whose checksum fails is a missing
    entry: it is rebuilt. Cost at start-up: not measurable (300 runs of
    hello, with and without the check: 15.6 and 15.4 ms at the tenth
    percentile). `tera --cache verify` checks every file.
  - *Decoders.* The CPS reader and parser and the compiled-code decoder
    refuse what they cannot read instead of indexing past the end
    (`ir::cps::at`, label bounds checked once after parsing).
    `tests/fuzz/cache.sh` damages cache files (part 1: any damage, the
    program must run as always; part 2: damage under a correct checksum,
    the decoders must not crash). What a correct checksum over wrong but
    well-formed CPS does in the compiler is not checked.
  - *Reader.* `tests/fuzz/reader.sh` gives the same almost-valid texts
    to `read` on Guile and on tera and compares data, rendered error
    messages and positions. It found differences (array and
    bytevector element errors, `integer->char` messages, `simple-format`
    checks, `#{ }#` printing of Unicode spaces, `#2(#nil)`, `#c64`
    printing), all fixed, and four Guile bugs (G30 to G33).
  - *Soak.* `tests/soak/soak.scm` runs a mix of allocation, ports,
    continuations, forks, futures, threads and fibers in one process and
    compares resident memory between the middle and the last third of
    the run. It found two leaks, both fixed: a finished thread was never
    collected (thread objects were immortal, so the weak table of thread
    results kept every result, and each thread's last heap block stayed
    in use: 576 MiB after 8,000 threads, now 59 MiB); and a thread's
    iconv descriptors were never closed (10 KiB per thread that wrote
    text). Thread objects are ordinary heap objects now, roots while the
    thread runs (`threads::scan_roots`).
  - *Not fixed, by design or for lack of time* (docs/manual.md, "Memory
    that is never returned"): run-time compiled code is immortal; a finished thread leaves its interrupt record (about 160
    bytes: the task queue, tickers and wake closures hold it without a
    count). Compiling one very large procedure in the JIT takes much
    memory for a moment (`format` from `(ice-9 format)`: 9,425
    instructions, peak resident memory 330 MiB against 33 MiB with
    `RVM_JIT=0`).
  - *Long runs.* CI runs each fuzzer for 60 s and the soak for 120 s on
    every pull request. `.github/workflows/nightly.yml` runs each for
    five hours every night: a hosted job ends after six hours, so the
    plan's "24 CPU-hours" and "24 hours" add up over nights and are not
    one run.
- **Platforms (step 2, PR 83).** CI job `platform` runs the release
  archive on Linux AArch64 (`ubuntu-24.04-arm`): install checks, 104 of
  104 differential tests, the whole test-suite ratchet. It found that
  `runtime/cvars.scm` held x86-64's values of C constants (open flags
  differ on AArch64): 292 of them now come from the machine (`%cvar`,
  a table built from the libc crate in `runtime/posix.rs`). Structs of
  up to 16 bytes with an integer field now pass through the FFI on
  AArch64; larger and all-float structs raise an error there.
  macOS arm64 was done afterwards: docs/macos-arm64.md.
- **Load paths and the code cache (1.1.9).** An entry of the cache is for one
  load path, as the path decides which file an import with macros names. It
  also serves another path that finds the same files under the same names
  (`env_on_path` in `rvm/src/interp/load.rs`): each entry says what it was made
  from. Before, every new `-L DIR` compiled the whole program again.
- **Ecosystem (step 3, PR 84; since 1.1.9 `tests/corpus`).** At first five
  libraries ran their own tests, with a hand-written list of files and with
  files written by `sed` in place of `configure`. What we had not listed we did
  not see. `tests/corpus/run.py` takes unmodified projects, builds them
  as their authors say, runs every test file on stock Guile and on tera, and
  fails when one that passes on Guile does not on tera. Goblins needs a C
  extension and has `tests/goblins.sh`; Fibers has `tests/fibers/run.sh`. The
  SRFI tests Guile ships are in the suite job.
  guile-sqlite3 found that unsigned 64-bit arguments from 2^62 up were
  refused (`to_ulong`, 21 callers).
- **Documentation (step 5).** [manual.md](manual.md): install, what is
  left out, what differs, settings, the cache, memory never returned.
  `tools/guile-bug-report.sh` prints a G entry as a report for
  bug-guile@gnu.org (26 confirmed entries; none sent).
- **Final audit (step 6).** R1 to R12 each have tests or specs in CI
  (property tests in rvm/tests/props.rs, 9 TLA+ specs, the suite and
  diff ratchets). The deviation paragraphs of M2 to M7 were reread.
  Lifted by later milestones: MMTk (removed in M7), the stock-Guile
  default exporter (M7), frame stubs (M10), serial marking (M11). The
  others still describe the code. Not re-verified line by line against
  the code.
- **Exit criteria.**

  | Criterion | Result |
  |---|---|
  | Fresh machine, no Guile: install, script, REPL, `check-guile` | met: CI job `fresh-machine` (Ubuntu container with neither Guile nor Rust) |
  | Three platforms at parity | 3 of 3 since docs/macos-arm64.md: x86-64 and AArch64 pass the whole suite ratchet; macOS arm64 passes the differential tests and the whole Guile suite ratchet (docs/macos-arm64.md) |
  | Every target library passes its own tests | met for the six libraries; the SRFI suites are in Guile's suite |
  | No crash from 24 CPU-hours of fuzzing; flat soak | not proven: longest runs 150 s locally and 60 s per PR; the nightly workflow adds up five hours a night from now on. No crash found after the fixes; soak flat after two leak fixes |
  | Earlier exit criteria hold | the ones met before still hold; the ones missed before are still missed (below) |

- **Earlier criteria on the release build** (4-vCPU cloud VM, median of
  3 alternating runs, Guile 3.0.9 `-O3` with its JIT):
  - Set A (bench/baselines/m12-cloud-vm-4.json): faster on 51 of 56
    (M9: 48), geometric mean 2.15x (M9:
    2.05x). Below 0.9x: array1 0.52x, pi 0.68x, chudnovsky 0.73x,
    slatex 0.85x (rerun of 7). Target "none below 0.9x": missed, as in
    M9.
  - Set B: faster on 18 of 23, geometric mean 1.62x. Slower: hello
    0.52x, repl 0.53x, bytevectors 0.70x, match 0.89x, rationals 0.97x.
    Target "all but bignums": missed (M9: 20 of 23).
  - Against the M9 baseline, tera's times are 0.93x by geometric mean
    over the 79 programs; Guile's on the same run are 0.97x (the
    machine). slatex is 7% and match 15% slower than at M9 on reruns
    (match runs 70 ms).
  - Start-up: hello 17 ms against Guile's 9 ms. Missed, as in M9.
  - Peak RSS ratio by geometric mean: set A 4.0x, set B 2.5x (target
    1.25x). Missed, as in M9.
  - Parallel (bench/par/run.sh, wall s on 1/2/4 cores): parmap tera
    0.57/0.31/0.18, Guile 0.78/0.43/0.21; futures 0.18/0.11/0.07,
    Guile 0.22/0.13/0.07; allocating par-map 2.43/1.39/0.74, Guile
    1.83/1.85/2.20. Wall time at or below Guile's except allocating
    par-map on one core (as in M11). Speedup at 4 cores: parmap 3.2x
    (Guile 3.7x), allocating par-map 3.3x (target 3.5x): missed, as in
    M11.
  - Guile test-suite: the ratchet holds on x86-64 and AArch64 (208
    excluded lines).
- **Not taken from the handed-over list:** compile-failure fallback to
  the evaluator, compiled-mode suite ratchet, variadic primitive arity
  printing (M10); start-up, RSS and array1 (M9); mutex cost and per-fiber
  heaps (M11). Error message texts outside the reader still differ from
  compiled Guile in about half of 260 probed cases; there is no ratchet
  for them.

**After M6:** milestones M7 to M12 (stand-alone rvm, full test-suite
parity, speed, debugging, multithreading, release) are planned in
[final-push.md](final-push.md).

**Outside this plan ("extend Guile" project):** the array API, the
expression graph engine of 8.4, the kernel compiler, SIMD and GPU backends,
and the immutable data API of 10.4 (`freeze`, immutable constructors,
persistent vectors and maps as hidden layouts).
This plan only guarantees they need no change to the core.

## Decided

- **Flonum representation:** float self-tagging, 2026-12-06. See section 3.
- **Bignums and rationals:** the [`dashu`](https://crates.io/crates/dashu)
  crate, 2026-12-06. Pure Rust, MIT/Apache, builds with `cargo` alone, and
  includes rationals. Accepted costs: about 7 times slower than GMP on
  huge numbers (one third-party benchmark; close for small bignums), and
  digits live in a Rust allocation outside the GC heap, so each bignum
  needs a finalizer and its memory is invisible to the collector unless
  reported. It sits behind the numeric primitives, so it can be swapped.
- **Huge integers:** from 250 words (about 4,800 digits) on, products are
  Teramim's own (`runtime/huge.rs`, `runtime/ntt.rs`), 2026-12-26, and so
  are division, square roots, powers, reading and printing, which come down
  to products. dashu's transforms are scalar 64-bit integer arithmetic; ours
  keep residues of 49 bits in doubles, where AVX2 and NEON multiply several
  at once. Milliseconds for 4 million digits, against dashu and GMP 6.3:
  product 25, 193, 48; reading 82, 454, 133; quotient 115, 861, 150;
  printing 278, 1380, 306. Not GMP: slower here, and it needs a C
  build. An x86-64 processor without AVX2 and FMA keeps dashu for all.
- **Unicode data:** libunistring, 2026-12-09. It is
  the library Guile uses, so case mapping and categories match on the
  same machine; Rust's tables follow another Unicode version and have
  no character names. Cost: one C library at run time (LGPL, present
  wherever Guile is).
- **Shared substrings by a header flag, not a string buffer object,**
  2026-12-09. libguile makes every string a view of
  a separate buffer, which also gives copy-on-write `substring` and
  one-byte storage. That costs every string an indirection and a second
  object; revisit in M9 with memory numbers. Until then `substring`
  copies and all strings are UTF-32.
- **Strings are UTF-8 with a sampled index,** 2026-12-14.
  Replaces the entry above: a string points to a buffer, and the
  buffer is UTF-8. Design, measurements and what was rejected:
  [utf8-strings.md](utf8-strings.md). A new index table, 2026-12-25,
  that machine code reads: loops over accented text stay in registers.
- **JIT:** Cranelift baseline JIT on VM frames, 2026-12-06; replaced by stencils 2026-12-20. See section 9.
  Template JIT, copy-and-patch and a speculative optimizing JIT were the
  alternatives. Its placement (groundwork in M2, JIT as M2.4) is assumed.
- **No `eval` before M6,** 2026-12-06. Facts checked in Guile 3.0.9: stock
  `eval` does not use the compiler. It is `primitive-eval` in
  `ice-9/eval.scm` (723 lines of Scheme): expand with psyntax, rewrite with
  `memoize-expression` (C, `memoize.c`), run as nested closures. An earlier
  slow `eval` by porting the memoizer was possible and was declined.
  Consequences: `boot-9.scm` calls `primitive-eval` in two places, one at
  expansion time (runs on stock Guile) and one in a deprecated
  `record-constructor` path (fails on our VM until M6). The share of
  Guile's test-suite that needs `eval` is unmeasured and is out of reach
  for M4.
- **No escape analysis in M4,** 2026-12-07, by measurement (section 4,
  "M4 measurement"). At level 3 on r7rs-benchmarks the allocations are
  pairs and closures that escape, and captured continuations; full-heap
  tracing of large live sets costs more than allocation. The pass list
  still makes it addable; revisit when the M5 heap tree changes the cost
  of allocation.
- **Parallel runtime after MPL,** 2026-12-06. See section 10. Per-task
  heap tree with our own collector, deep-immutable bit, heartbeat work
  stealing, purity inference, fibers. Accepted: it is research-grade, and
  it is judged only by tests and benchmarks (10.9). Changing Guile's
  defaults (immutable pairs, as Racket did) was rejected: compatibility
  wins. Immutability enters through the deep bit and extension types.

## Open decisions

None. Decisions 1 (pin on publish) and 2 (immutable records are not
enforced) were settled in M5; see "M5 status".
