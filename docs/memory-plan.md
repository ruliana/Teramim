# Memory: causes and options

Status: research, 2026-12-15, at `4f8830e` (after M12). Nothing here is
built or scheduled.

Target from M9: peak RSS at 1.25x Guile by geometric mean. Result at
M12: set A 4.0x, set B 2.5x (bench/baselines/m12-cloud-vm-4.json).

## Summary

Peak memory comes from three places, and which one dominates depends on
the program:

| Kind of program | Examples | tera / Guile peak | What dominates |
|---|---|---|---|
| Small (most of set A) | tak, fib, deriv, ctak | 35 to 65 MB / 15.5 MB | the JIT while it compiles (10 to 40 MB), plus a 20 MB base |
| Large procedures | compiler, slatex, read1, dynamic, sum1, scheme | 200 to 720 MB / 16 to 19 MB | the JIT while it compiles one big procedure |
| Allocation-heavy | mperm, earley, nboyer, graphs, paraffins | 1.1x to 5.3x | the GC heap: bigger objects, growth rule, fragmentation |

The JIT is the cause of most of the 4.0x. Cranelift builds about 33 IR
instructions per bytecode instruction, and half of those are in slow
paths. With `RVM_JIT=0`, `compiler` peaks at 41 MB instead of 672 MB.

My take, in order: (1) emit slow paths as one shared call each (J1);
(2) one heap-sizing rule in place of factor, boost and minimum, and
give free blocks back (H2, H3); (3) 16-byte pairs (H1); (4) run code in
place from the mapped cache (B1); (5) decide on a baseline compiler
tier (J2) after J1's numbers are in. Each option below lists what it
adds to Teramim, what it removes, and the trade-offs.

The estimates are mine unless a number says "measured". Reaching 1.25x
needs 1 to 4 and probably 5. Without J2 I expect about 1.6x to 2x
(estimate).

## 1. Where the memory goes (measured)

Method: `/proc/PID/smaps` sampled every 5 ms, each mapping counted by
kind. The GC heap is the reserved range at `0x10_0000_0000` (`0x100_0000_0000` on macOS). "anon" is
the Rust allocator (mimalloc) plus thread stacks. Guile 3.0.9 runs
`-O3` `.go` files. The machine is the 4-vCPU cloud VM. Totals below are
the sampler's peak; the baseline's `ru_maxrss` numbers are a few MB
higher, because a 5 ms sampler misses short peaks.

| Program | tera, JIT on | tera, `RVM_JIT=0` | Guile |
|---|---|---|---|
| tak | 35 MB (heap 1, anon 25) | 23 (heap 1, anon 15) | 10 (anon 2) |
| deriv | 61 (heap 12, anon 40) | 34 (heap 12, anon 16) | 12 |
| compiler | 672 (heap 12, anon 647) | 41 (heap 12, anon 22) | 18 |
| slatex | 304 (anon 280) | 52 (anon 33) | 14 |
| dynamic | 255 (anon 227) | 38 (anon 16) | 18 |
| read1 | 222 (anon 199) | 34 (anon 15) | 13 |
| gcbench | 220 (heap 182) | 164 (heap 144) | 179 |
| graphs | 306 (heap 267) | 236 (heap 211) | 58 |
| nboyer | 1,027 (heap 993) | 723 (heap 703) | 367 |
| mperm | 1,868 (heap 1,765, anon 94) | 1,289 (heap 1,204, anon 78) | 789 |
| earley | 2,312 (heap 2,245) | 2,264 (heap 2,222) | 1,113 |

### 1.1 Base: 20 MB for a program that does nothing

`hello` with the JIT off reaches 20 MB: the binary's code 3.7 MB, shared
libraries 2.5 MB, anon 13.4 MB, GC heap 0.4 MB. Guile's 16.8 MB is
mostly its `.go` files mapped from disk (clean file pages, which the
kernel can drop and other processes share). It has 4 MB of anon.

A sampling allocator profile (one sample per 16 KiB allocated; a
throwaway build, not committed) splits our anon memory at exit:
- decoded bytecode, about 5.4 MB (`code::cache::decode`, `get_func`).
  All 2,317 boot functions are decoded. `hello` calls 206 of them (M9).
- constants made by `instantiate`, about 1.3 MB
- the symbol table (`intern_slow`), about 1.1 MB
- the rest is the allocator's own slack, VM stacks, and small tables.
  The 8 MiB code table is reserved zeroed and mostly untouched.

### 1.2 JIT: compile-time peaks

- One bytecode instruction becomes 33.2 Cranelift instructions and 3.9
  blocks on average (measured on `compiler`: 85,381 bytecode, 2.83
  million IR instructions, 335,561 blocks).
- **49% of IR instructions are in cold blocks** (measured on the first
  5,900 blocks dumped from `compiler`). A typical slow path stores the
  bytecode pc, a count and a value into the thread record, calls the
  trampoline, reloads the frame and jumps back: 15 to 20 instructions,
  repeated at every site.
- Cranelift and regalloc2 need about 650 to 930 bytes per IR instruction
  while they compile. `compiler`'s `dump` (12,891 instructions, 715,217
  IR instructions, 54,260 blocks) peaks at 666 MB.
- It is a peak, not a leak: `compiler` falls from 672 MB to 114 MB once
  its compiles end (measured). Without the JIT it finishes at 41 MB, so
  about 70 MB stays.
- Small programs pay too. In deriv, a 670-instruction procedure compiles
  while the process is at 63 MB. Two compiler threads can compile at the
  same time: with `RVM_JIT_THREADS=1`, deriv peaks at 57 MB instead of
  64 MB. Cranelift's machine code adds 2.4 MB of the binary to RSS.

### 1.3 GC heap

From `RVM_GC_TRACE=1` (live = bytes traced; in use = blocks holding
any live line):

| Program | live at the largest GC | in use | in use / live |
|---|---|---|---|
| earley | 1,942 MiB | 1,995 MiB | 1.03 |
| mperm | 616 MiB | 616 MiB | 1.00 |
| nboyer | 382 MiB | 706 MiB | 1.85 |
| graphs | 85 MiB | 236 MiB | 2.78 |
| gcbench | 51 MiB | 55 MiB | 1.08 |

Four separate causes:
1. **Objects are bigger.** A pair is 24 bytes (header, car, cdr); Guile's
   is 16. earley's live data alone (1,942 MiB) is 1.75x Guile's whole
   peak (1,113 MB).
2. **The growth rule.** After a collection the limit is the bytes in use
   plus live bytes times (factor - 1), where the factor is 2 and the
   headroom is at least 8 MiB. When the last pause took more than 20% of
   mutator time, the headroom grows by up to 2x (`RVM_HEAP_BOOST`). A
   faster mutator trips the boost more often, so **the JIT makes the
   heap bigger**: nboyer's heap is 993 MB with the JIT and 703 MB
   without it. With `RVM_HEAP_BOOST=1` nboyer peaked at 754 MB against
   803 MB in a pair of back-to-back runs, which is a noisy measure. Every
   small program carries the 8 MiB minimum (deriv: 12 MB of heap at 0
   MiB live).
3. **Fragmentation.** Lines are 256 bytes and nothing moves. A block with
   one live line stays in use. graphs holds 2.8x its live data and
   nboyer 1.85x.
4. **Memory is never returned.** A free block is never decommitted
   (there is no `madvise` in `heap/`), so RSS never shrinks. The pages
   of a freed large object are kept on purpose (giving them back cost
   array1 30%).

On mperm, Rust allocations peak at 139 MB during the run and are 48 MB at
exit. The other 90 MB live only while the program runs. The collector's
mark stack (`Marker.stack`, `Vec<usize>`) is the likely holder, but I
have not confirmed it.

### 1.4 Memory never freed

These do not drive benchmark peaks, but they grow a long-running process
(docs/manual.md): symbols (about 70 B each), code compiled at run time
(about 4 KiB per small `compile`, plus executable memory that is
append-only), and an interrupt record (160 B) per ended thread.

## 2. Options

Each option says what it does and where it was done before. Then it
lists the concepts it adds to Teramim, the ones it removes, the
trade-offs, the gain, and my take. A gain marked "est." is not measured.

### JIT

**J1. One shared call per slow path.** A cold block becomes a call to a
shared stub plus a jump back. The bytecode pc, the operands and the
resume point come from a table keyed by the return address, the same
way stack maps already work. HotSpot's C1 and C2 slow-path stubs and its
debug info at call sites work this way; V8's baseline compiler calls
shared builtins for everything that is not trivial.
- Adds: a table from call site to pc and operands; about a dozen stubs.
- Removes: the per-site setup in every cold block (stores to the thread
  record, reload sequences); the `dirty0` bookkeeping for cold calls,
  if the stub flushes from the stack map instead.
- Trade-offs: a slow path does one table lookup (it is cold); less
  freedom to specialise one site's slow path; P10 (interpreter = JIT)
  and GC stress must cover every stub.
- Gain (est.): 30 to 45% fewer IR instructions, and compile memory and
  compile time fall about in proportion. `compiler` from 672 MB to
  about 400 MB; small programs lose 5 to 15 MB.
- **Take: do first.** It is the "special case is the normal case" move:
  today every slow path is its own copy, and after J1 there is one
  shape. It also cuts compile time, which is the start-up miss on pi and
  chudnovsky.

**J2. A baseline tier: machine code straight from bytecode, no IR.** A
single-pass template compiler emits each instruction's machine code
directly, with fixed register use. Cranelift then compiles only hot
procedures, or none. Precedents: V8 Sparkplug (one linear pass over
bytecode, no IR, calls builtins; 5 to 15% faster than the interpreter on
real sites), Wasmtime Winch (single pass, chosen for compile speed),
copy-and-patch (Xu and Kjolstad, OOPSLA 2021; used by CPython 3.13's
JIT; stencils compiled ahead of time and patched at run time), and
Guile's own lightening JIT, which is also a template JIT.
- Adds: a second code generator per architecture (x86-64 and AArch64),
  tier-up policy and counters, a third engine for P10 to compare.
- Removes: possibly the interpreter. If the baseline compiles everything
  on first call, there are still two engines (baseline and Cranelift)
  and no more. Also removes compile-latency workarounds (two compiler
  threads, interpreting a 7,000-instruction procedure for a third of a
  second while it compiles).
- Trade-offs: baseline code is slower than Cranelift's. The 2x geomean
  speed lead depends on how much stays in Cranelift. It needs two
  backends to maintain, and macOS W^X work twice. Copy-and-patch from
  Rust needs a build step that compiles stencils with Clang or LLVM.
- Gain (est.): compile memory becomes a few hundred bytes per
  instruction, so the JIT drops out of the small-program peaks. This is
  the only option that brings set A near Guile, whose JIT is also
  template-based.
- **Take: likely needed for 1.25x, but decide after J1.** If J1 brings
  `compiler` under 100 MB and tak under 25 MB, J2 is a speed decision,
  not a memory one.

**J3. Compile large procedures in pieces** (regions, loops, entry in the
middle). Precedents: HHVM region compilation, LuaJIT and PyPy traces,
HotSpot on-stack replacement.
- Adds: region selection, mid-procedure entries, frame state transfer.
- Removes: nothing.
- Trade-offs: the most complex option. It only helps large procedures.
- **Take: no.** J1 and J2 cover the same programs with less machinery.

**J4. Cranelift knobs.** `regalloc_algorithm = single_pass`: in
Wasmtime's measurement it cut compile time 23% and made code 67% slower
on fib. Wasmtime calls it tier 2 (not fuzzed for long), and it crashed
here in M9. Reusing Cranelift contexts between functions saves
allocation churn but not peak memory.
- **Take: no.** Both are a second path in one place (a size threshold)
  that the principles reject, and M9 already rejected a size cap (10%
  slower).

### GC heap

**H1. 16-byte pairs: pair type in the pointer tag.** The free value tag
`011` marks a pair pointer. A pair is car and cdr with no header. The
pin bit (`F_PINNED`) and the deep-immutable bit (`F_DEEP`) move to side
bitmaps, as the mark bits already are. Precedents: Chez Scheme (pairs
have their own pointer tag and no header), Guile (a pair is two words,
told apart from other objects by the bits of its first word).
- Adds: a second heap-pointer tag; side bitmaps for pin and deep;
  "is this a heap pointer" becomes two tags.
- Removes: the pair header and its store in inline allocation; the
  header load in `pair?`, `car` and `cdr` checks, which become a tag
  test on the value.
- Trade-offs: 34 `header(` and 19 `T_PAIR` sites, plus the JIT's inline
  type tests, must handle the new tag. Anything that reads a type from
  the header must check the tag first. The collector learns the size
  from the reference, which works because nothing walks blocks object
  by object today (marking is precise and sweeping is by line).
  Setting the deep bit on a pair becomes a side-table write. The TLA+
  heap specs don't model headers, so they are unaffected.
- Gain (est.): pair-dominated live data shrinks by a third. earley about
  1.3 GB instead of 1.94 GiB of live data. `cons` writes one word less.
- **Take: yes.** It is the largest single heap item, and it makes the
  common case cheaper too.

**H2. One heap-sizing rule (MemBalancer).** The limit is live plus the
square root of (live × allocation rate / collection speed), times one
constant. Kirisame, Shenoy and Panchekha (OOPSLA 2022) measured 16% less
memory at equal GC time in V8. The authors report it tried in Racket
and being adopted by MMTk, Firefox and Julia.
- Adds: allocation-rate and tracing-speed measurements (we already time
  pauses and mutator time for the boost).
- Removes: `RVM_HEAP_FACTOR`, `RVM_HEAP_BOOST`, the 8 MiB `MIN_HEAP`
  floor and the 20% trigger: three knobs and a branch become one
  formula with one constant.
- Trade-offs: the constant still trades time against memory. Small
  heaps collect more often, and M9 saw +25% time on deriv at 4 MiB; the
  rule has to keep that. It is per process, so it is unaffected by
  per-thread heaps.
- Gain (est.): 15 to 30% on allocation-heavy programs, and the JIT no
  longer inflates the heap. On small programs, a few MB from the floor.
- **Take: yes, early.** Cheap, and it deletes knobs.

**H3. Give free blocks back.** After a collection, blocks that stay
free longer than a delay are `madvise(MADV_DONTNEED)`d (or `MADV_FREE`),
with hysteresis. Precedents: G1 (JEP 346, JDK 12), Go's scavenger, and
mimalloc's purge delay (10 ms in v2, 1 s in v3).
- Adds: a decommitted state per block or chunk, and a delay.
- Removes: nothing.
- Trade-offs: a page fault when a block is reused. array1 lost 30% when
  large-object pages were returned eagerly, so it needs the delay.
- Gain: little on peak RSS (the benchmark metric), a lot on long-running
  processes after a burst.
- **Take: yes, small, after H2.**

**H4. Smaller holes.** Halve lines to 128 bytes, Immix's original size,
or go granule-precise like Nofl (Wingo 2025, the layout of Whippet,
Guile's next collector): free space is reclaimed down to 16 bytes using
one metadata byte per granule.
- Adds: Nofl adds per-granule metadata (1/16 of the heap) and a hole
  search by granule. 128-byte lines double the line-mark bytes.
- Removes: nothing.
- Trade-offs: slower allocation in fragmented blocks; more metadata.
- Gain (est.): part of the gap on graphs (2.8x) and nboyer (1.85x);
  none on mperm or earley.
- **Take: measure 128-byte lines first (one constant).** Nofl only if a
  real program shows graphs-like fragmentation after H1 and H2.

**H5. Compaction.**
- (a) Immix opportunistic evacuation. Needs moving objects: forwarding,
  rehashing `eq?` tables, and pin rules across the heap tree. M7
  removed all of that, and M4 measured copying nurseries slower than
  non-moving Immix (mperm 17.3 to 27.7 s against 12.5 s).
- (b) Mesh (Powers et al., PLDI 2019): two pages whose live objects
  don't overlap are merged onto one physical page by remapping, and
  addresses don't change (Firefox -16%, Redis -39%). It needs a
  file-backed heap and randomized allocation, and works on 4 KiB pages
  where our blocks are 32 KiB.
- **Take: no to both for now.** (a) brings back what M7 deleted. (b) is
  research-grade and helps only graphs-like programs.

**H6. Compressed pointers** (32-bit references in a 4 GiB cage, as in
V8 since 8.0, which reports up to 40% smaller heaps, and Java's
compressed oops).
- **Take: no.** Our value word carries 62-bit fixnums and Guile shows
  that range (`most-positive-fixnum`). Fields of 32 bits would have to
  box fixnums.

**H7. Generational nursery.**
- **Take: no.** M4 measured it slower, and it adds a write barrier.

**H8. Bounded mark stack.** If the mperm 90 MB is the mark stack, use
chunked stack segments that are reused, with an overflow rescan like
BDW's.
- Adds: an overflow path.
- **Take: confirm the cause first.** It is one measurement away.

### Base and start-up

**B1. Run code in place from the mapped cache.** Cache files laid out
so bytecode, tables and constants are used straight from the mapped
file. They would hold offsets, not pointers, and need no decode.
Precedents: Guile's ELF `.go` files (mapped, never decoded), Chez's
vfasl boot files (roughly halved Racket CS start-up), V8's embedded
builtins (9% median heap cut), SBCL cores.
- Adds: a relocation-free layout and a rule for literals in file pages
  (copy on write for literal identity, G14).
- Removes: `cache::decode`, `get_func`'s copies, most of
  `instantiate`, and most of the 5 ms instantiate step of start-up.
- Trade-offs: `Func` can no longer own `Box`ed slices; it borrows from
  the map. The cache layout becomes part of the binary's contract (the
  cache key already includes the binary). It is a large change to
  loading.
- Gain (est.): 5 to 7 MB of anon become file pages, and only pages that
  run are touched. hello about 14 MB. Start-up about 5 ms faster (M9
  miss).
- **Take: yes, after H1.** It is the image planned at the start
  (Factor's model). It also fixes start-up.

**B2. Decode lazily** (decode a function on first call; V8's lazy
deserialization found 30% of builtins used per site). It adds a "not
decoded" state to every function.
- **Take: no.** B1 does the same without the extra state.

**B3. Boot heap snapshot** (V8 snapshots, Emacs's portable dumper,
Factor images): the heap after boot (modules, the symbol table) mapped
from a file.
- Adds: a snapshot writer, relocation, and snapshot objects as an
  immortal space.
- **Take: later, as step two of B1.** It is the larger half of the
  start-up gap.

**B4. Allocator settings.** mimalloc's purge delay (`purge_delay=0`),
arena reserve. Cheap to try. Gains only where freed memory is held, not
where it is in use.
- **Take: measure, adopt only with numbers.**

**B5. Start the JIT lazily, and on one thread.** Start compiler threads
at the first hot function. With one thread, deriv went from 64 MB to
57 MB (measured). M9 chose two threads for speed.
- **Take: lazy start, yes. One thread: revisit after J1.**

### Memory never freed

**L1. Collectable symbols**: a weak intern table, symbols in the global
heap, deep-immutable. Guile does this.
- Removes: the immortal symbol arena.
- **Take: yes, low priority.**

**L2. Collect code**: free `Func`s, code table slots and executable
memory that no closure reaches. Precedents: V8 bytecode flushing,
HotSpot's code-cache sweeper. Needs closures to keep their code alive
for the collector, and a free list in executable memory. Guile 3.0.9
never frees code either.
- **Take: later.** It matters only for `eval`- and REPL-heavy servers.

**L3. Interrupt record as a heap object.**
- **Take: yes, small.**

## 3. Guarantees

Memory regressions are silent today: no CI job checks RSS. RSS is noisy
on the VM, so I would ratchet deterministic counts instead:
- IR instructions per bytecode instruction, and IR in cold blocks, over
  a fixed program set (`RVM_JIT_TIMES`). Ratchet down after J1 and J2.
- Live bytes and blocks in use at a fixed collection on a fixed program
  (`RVM_GC_TRACE`), for H1, H2 and H4.
- Anon bytes after boot of `hello` (allocator stats), for B1 and L1.
- `tests/soak/soak.scm` already checks that RSS stays flat.

`bench/harness.py compare --rss-tolerance` exists for full runs, but the
runs take about 2 hours, so it cannot be a CI gate.

## 4. Order

1. **J1** shared slow paths, plus the IR ratchet. Then re-measure.
2. **H2 + H3** sizing rule and decommit. **B5** lazy JIT start.
3. **H1** 16-byte pairs.
4. **B1** code in place; later **B3**.
5. **J2** decision with J1's numbers.
6. **H4** if fragmentation still shows; **L1**, **L3**, **H8** when
   convenient.

Not recommended: J3, J4, H5, H6, H7, B2.

## 5. Results as built

- **J1** (PR 92): IR per bytecode instruction 26.1 to 15.0. Set A peak
  RSS geomean against Guile 3.94x to 3.28x; speed unchanged (2.20x
  geomean, 50/56 faster on that run).
- **H2: not built.** MemBalancer's rule (sqrt(live x constant x
  allocation rate / collection speed), smoothed per collection) lost to
  the current rule on 13 GC-heavy programs at every constant tried
  (geomean against the current rule: constant 64 MiB 1.33x time and
  0.83x RSS; 256 MiB 1.13x time, 1.00x RSS; 1024 MiB 1.05x time, 1.36x
  RSS). Two reasons: a small heap is faster than a large one for small
  live sets (deriv 3.8 s at 52 MB, 4.9 s at 114 MB: the allocation area
  stays in cache), and programs whose live data keeps growing (earley,
  paraffins, mperm) collect far more often under a square-root rule than
  under a proportional one. The factor-2 rule, its boost and the 8 MiB
  floor stay.
- **H3** (PR 93): blocks free for a whole cycle, beyond the next cycle's
  budget, are given back (`MADV_DONTNEED`; `MADV_FREE` on macOS). Peak
  RSS is unchanged, time unchanged within noise; after a dead 240 MB
  burst a program falls to 45 MB (main stays at 490 MB).
  `tests/soak/give-back.scm` checks it in CI.
- **H3 fix** (PR 95): the one-cycle delay made programs that refill
  blocks in a changing order fault pages in at every cycle (browse 413k
  minor faults instead of 16k; array1 4.0 s instead of 2.5 s). Blocks now
  go back after a second of being free.
- **H1** (PR 95): pairs are two words with tag 011 and no header; pin
  bits moved to a side table (one bit per 8 bytes, next to the mark bits;
  5 metadata blocks per chunk instead of 3). Against PR 93 on 14
  programs: time 0.86x geomean (part of it the H3 fix), RSS 0.96x;
  earley 2308 to 1560 MB, nboyer 855 to 657 MB, mperm 1744 to 1350 MB,
  all three 17 to 20% faster.
- **B5** (PR 93): the compiler threads already started on the first
  request. New: each compiler thread returns its free allocator pages
  after every function (`mi_collect`): slatex 213 to 163 MB, compiler
  473 to 374 MB, deriv 50 to 47 MB, time unchanged within noise. One
  compiler thread instead of two saves another 5 to 50 MB (slatex 114
  MB) but made compiler 25% slower: not taken. Immediate purging in
  mimalloc (`purge_delay` 0) made array1 1.9x slower: not taken.

- **B1, as built** (deviation from the plan): bodies are decoded from
  the mapped cache file when a function first runs, instead of running
  bytecode in place. Running in place needs a relocation-free bytecode
  format (constants and callee ids are patched at load today); decoding
  lazily reaches the same memory without a format change. Loading still
  checks and decodes every function (the checksum and the decoder's
  bounds checks stay at the input edge), keeps each function's header
  (name, frame size, constants, effects) and drops the body; the body is
  decoded again on first call (`I::Decode`, one instruction at pc 0) and
  the function is installed whole. The file stays mapped and its pages
  are dropped after each decode. `hello` without the JIT 20.0 to 17.3 MB
  (the boot code: 2,361 functions, 208 run); with the JIT, `hello`'s
  peak is the compiler's (about 22 MB both). 12 set A programs: RSS
  0.956x geomean, time 1.004x (noise): tak 28 to 24 MB, triangl 37 to 32,
  diviter 50 to 44. Since 2026-12-22 nothing of a function is decoded
  before its first use, and the pages are dropped every 24 functions
  (section 4 of architecture.md).

- **Reload on use** (after B1): after a call, native code reloads only the
  live slots that may be read before the next call (`read_sets`), not
  every live slot. `compiler`'s 12,891-instruction `dump` reloaded 241
  slots after each of its 978 calls: its IR went 437k to 229k
  instructions. Set-wide IR per instruction 15.15 to 14.68
  (`tests/jit-ir.limit` 14.75). 8 programs: time 1.007x (noise), RSS
  0.973x, compiler 385 to 329 MB. Cranelift's peak for that function
  barely moved: it follows blocks times variables (42k blocks, 291
  variables; the SSA builder's map is dense) more than instructions.
- **Set A after all of the above** (warm cache, 1 run, against the m12
  Guile baseline): peak RSS geomean **2.75x** (3.94x before J1); speed
  2.23x, 50/56 faster. Worst: compiler 17.0x (327 MB), slatex 10.1x,
  read1, sum1, scheme 7-8x. Best: gcbench 1.15x, earley 1.39x. **The
  1.25x target is missed.**
- **J2: not built.** With `RVM_JIT=0`, 8 programs (tak, cpstak, deriv,
  destruc, diviter, triangl, puzzle, compiler) peak at 0.58x their JIT
  RSS (geomean; compiler 0.10x, the rest 0.66x to 0.88x). So even a JIT
  that cost no memory would leave set A near 1.6x to 1.9x (estimate):
  the rest is the 17 MB base (Guile 9 MB) and heap headroom. J2 means a
  second code generator for x86-64 and AArch64 and puts the speed lead
  at risk, for part of a gap it cannot close. What would move the
  numbers next: fewer Cranelift blocks per instruction (compile peaks),
  and the base (boot code and constants in malloc, 6 MB of binary text).

### After the copy-and-patch JIT

Measured on Linux x86-64; memory is peak resident memory. Each line is
against the main of its day.

| Change | Memory | Time |
|---|---|---|
| Off-heap memory counts toward collections, mark stack kept small | 0.90x | 0.98x |
| Live bit per 16 bytes instead of per 256-byte line | 0.91x | 1.03x |
| Early objects, 2 MiB of headroom instead of 8 | 0.8x to 0.9x | no slower |
| Compiled files run from the cache, their CPS not kept (first start) | 340 -> 255 MB | same |
| Fluids forgotten; idle workers add no headroom | 0.90x | 0.98x |
| `sort` in one extra vector (`bench/apps/vectors.scm`) | 142 -> 72 MB | 0.53x |
| Headroom of three times what is alive, twice in large heaps; no more after a long pause (82 short programs) | 0.99x | 1.00x |
| the same, 14 programs of 2 to 15 seconds | 0.94x | 0.98x |

Built or tried, and left out:

- **Generational collection** (sticky mark bits, a log bit per object in
  the write barrier) on 34 programs: memory 1.04x, time 1.00x; with half
  the headroom 0.96x and 1.03x. What survives a young collection and dies
  later stays until a full one, which gives back what the shorter
  collections save.
- **No extra headroom after long pauses**, with the rest of the rule as it
  was: memory 0.85x, time 1.12x (`earley` 1.45x). It needed more headroom
  for everything in exchange (the last two lines of the table).
- **Freed malloc pages returned at once:** memory 0.98x, time up to 1.05x.

- **Headroom by the square root of the live data**, for heaps with 1 to 10
  MB alive: time 0.96x, memory 1.06x on the eight programs that gain most.
- **Whole-program optimization of the binary:** same memory, time 0.98x,
  builds four times as long.

All of it, against Guile 3.0.12 on 2026-12-25: 1.90x its peak memory on
set A (2.07x on 2026-12-22) and 1.57x on set B (1.73x). Against release
1.1.5: memory 0.85x on set B and 0.82x on set C, time 0.99x and 0.94x.
Two programs of set A that keep 1 to 4 MB alive, `conform` and `dynamic`,
take about 9% longer.

What is left: a program that does nothing takes 16 MB (Guile 8): 5.5 of
binary, 4.3 of decoded library code and tables, 2.7 of shared libraries.
Symbols (40 bytes each), code compiled at run time (12 KB per `compile`)
and `procedure->pointer` callbacks (4 KB each) stay until the end.

## Side finding

`RVM_JIT_DUMP=2` crashes (segmentation fault) on `compiler` after
about 68,000 lines of output. It is a debug knob, not investigated.

## Sources

- Kirisame, Shenoy, Panchekha. Optimal Heap Limits for Reducing Browser
  Memory Use. OOPSLA 2022. https://arxiv.org/abs/2204.10455
- Powers, Tench, Berger, McGregor. Mesh: Compacting Memory Management
  for C/C++ Applications. PLDI 2019. https://arxiv.org/abs/1902.04738
- Wingo. Nofl: A Precise Immix. 2025. https://arxiv.org/abs/2503.16971 ;
  Guile on Whippet:
  https://www.wingolog.org/archives/2025/05/15/guile-on-whippet-waypoint-goodbye-bdw-gc
- Blackburn, McKinley. Immix. PLDI 2008.
- Zhao, Blackburn, McKinley. Low-Latency, High-Throughput Garbage
  Collection (LXR). PLDI 2022. https://arxiv.org/abs/2210.17175
- V8 Sparkplug: https://v8.dev/blog/sparkplug ; lazy deserialization:
  https://v8.dev/blog/lazy-deserialization ; embedded builtins:
  https://v8.dev/blog/embedded-builtins ; pointer compression:
  https://v8.dev/blog/pointer-compression
- Wasmtime Winch: https://docs.wasmtime.dev/examples-fast-compilation.html ;
  single-pass register allocator, Cranelift PR 9611 and Wasmtime's
  "tier 2" note:
  https://bytecodealliance.github.io/zulip-archive/stream/217126-wasmtime/topic/single-pass.20regalloc.20production.20readiness.html
- Xu, Kjolstad. Copy-and-Patch Compilation. OOPSLA 2021.
  https://arxiv.org/abs/2011.13127
- JEP 346, Promptly Return Unused Committed Memory from G1:
  https://openjdk.org/jeps/346
- mimalloc options: https://microsoft.github.io/mimalloc/environment.html
- Chez Scheme vfasl (Racket CS boot files):
  https://docs.racket-lang.org/inside/cs-start.html
- Dybvig, Eby, Bruggeman. Don't Stop the BiBOP. IU TR 400, 1994.
