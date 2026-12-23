# The final push: plan for a complete Guile

Status: plan, 2026-12-08. Follows M1 to M6 in [architecture.md](architecture.md).
Milestones here are numbered M7 to M12 and run in this order, one thread
each.

## Goal

rvm becomes a Guile that a professional can install and use instead of
stock Guile 3.0.9:

1. **100% compatible.** Every pass line of Guile's own test-suite matches,
   and real Guile libraries run unchanged.
2. **Without Guile's current failures.** The confirmed bugs in
   [guile-bugs.md](guile-bugs.md) and the tests stock Guile itself fails
   are fixed in rvm.
3. **Faster in most cases, and in the cases that matter.** Defined below
   as two benchmark sets with numeric targets.
4. **Great at multithreading.** Scales at least as well as Guile where
   Guile scales, and keeps scaling where Guile does not.
5. **Professional level.** No stock Guile needed, installable, a
   `guile`-compatible command line, real backtraces, bounded caches, no
   known hangs or crashes.

## Where we start (after M6, PR 36)

| Area | State |
|------|-------|
| Test-suite | 38,991 of 40,096 reference pass lines match (97.2%); 84 of 176 files match fully |
| Largest gaps | numbers (148 lines), port buffer internals, GOOPS class lists, signals and `setitimer` (`sandbox` hangs, `filesys` times out), frames and stacks, sockets, Guile bytecode and ELF, `types` |
| r7rs-benchmarks | faster than Guile's JIT on 34 of 56, 1.36x geometric mean, one noisy run |
| Slower than Guile | array1 (0.25x), pi and chudnovsky (bignums), wc and parsing (char I/O), bv2string, ack, compiler, gcbench, sum, takl, ntakl |
| Start-up | 50 ms warm (Guile 20 ms); compile 0.08 s (0.07); REPL 0.10 s (0.06) |
| Memory | about 3x Guile on large heaps |
| Parallel | coarse `par-map` 3.0x on 4 cores (Guile 3.5x); allocating 3.6x (Guile 0.8x); global collection marks on one thread |
| Fibers | no preemption, port I/O blocks the thread, no external test-suite |
| Stand-alone | a cold code cache needs stock Guile; no bootstrap image; no install; no `guile`-compatible CLI; cache never cleaned (about 1 GB) |
| Debugging | backtraces show one stub frame; signal handlers never run |
| Known hang | `threads.test`, once in 10 runs |

Two weaknesses of the measurements themselves, fixed first (M7): the
test-suite harness lived in `/tmp` and is not in the repository, and the
benchmark numbers are single runs with about 10% noise.

## Definitions the exit criteria use

**Reference.** Stock Guile 3.0.9, as `check-guile` runs it. The version
stays pinned for the whole plan.

**Parity.** A pass line of the reference matches after the harness's
normalization (procedure printing, addresses, file descriptors, temporary
names). "100%" means the known-difference list is empty except for the
exclusions below.

**Exclusions (the only ones allowed; confirmed by the project owner 2026-12-08:
"100%" means the language, and bytecode and the C API are
infrastructure).** Tests of libguile's
implementation rather than of the language. Guile's bytecode bakes in
Guile's object layout (the reason `export.scm` strips the converters), so
running a `.go` file faithfully means emulating Guile's heap. Excluded,
each listed by test name in the repository with a reason:
- executing Guile bytecode assembled at run time (`rtl.test` cases that
  load and run it) and `load-thunk-from-memory` of Guile ELF;
- `types.test` (reads Guile's object layout through the FFI);
- the libguile C API and C extensions (`load-extension`), out of scope
  since M1.

Everything else in those areas is in scope: the assembler and
`cross-compilation` are Scheme and must run; a `.go` file on the load
path is treated as stale and the source is compiled instead. M7 counts
the excluded lines; the plan assumes fewer than 150. If the count is
higher, M7 reports it before M8 starts.

**Guile bugs.** Confirmed bugs are fixed (G4, G5, G8, G10, G13; G12
fixed in M7; G7 and G9
are already deterministic in rvm). Quirks that Guile documents (G1, G2,
G6) stay as Guile has them: compatibility wins. G3 stays open until
reproduced. Each fix has a diff test with a recorded expected output,
since Guile cannot be the reference. Tests that stock Guile itself
reports as FAIL, XFAIL, UNRESOLVED or ERROR are triaged in M7: each is
either fixed in rvm and logged as a new G entry, or listed as a quirk
with a reason.

**Benchmark set A (most cases).** The 56 r7rs-benchmarks, Guile
`compile-file -O3` with its JIT against rvm, wall time including
start-up, median of 5 alternating runs.

**Benchmark set B (the cases that matter).** Built in M7 under
`bench/apps`, each with a Guile and an rvm number:
- start-up: hello world, `-c` one-liner, REPL to first result;
- compile speed: `compile-file` of `ice-9/boot-9.scm` and of
  `language/cps/` (Guile compiling itself);
- text and I/O: read and write a 100 MB file by line and by char, JSON
  parse and print, string building, regex;
- data: hash tables, association lists, vectors, records, bytevectors,
  string ports;
- dispatch: GOOPS generic calls, `match`, closures and higher-order
  list code, `call/cc` generators, exceptions;
- numbers: fixnum loops, flonum kernels, bignum factorial and pi
  digits, rationals;
- server: HTTP echo with `(web server)`, requests per second and p99
  latency (after sockets, M8);
- memory: peak RSS on every program of sets A and B.

**Machines.** Everything in this plan is measured on the 4-vCPU cloud
VM, where no runtime gets past about 3.5x on 4 cores. Scaling to 16
cores and beyond is a later push (decided by the project owner 2026-12-08); see
risk R1.

## Rules for every milestone

From the standing order:
- one thread per milestone, sequentially, autonomous;
- two optimization passes on anything that is not as fast as it could
  be, before moving on;
- an architecture-fidelity check at the end: deviations fixed or
  recorded in architecture.md under an "Mx status" section;
- every Guile bug found goes into guile-bugs.md with a verified repro;
- merge as you go: CI green plus auto-merge;
- [principles.md](principles.md) (the project owner, 2026-12-08): keep the codebase
  lean (remove what is unused and not planned groundwork), and make the
  special case the normal case instead of adding a branch for it.

Added by this plan:
- **Ratchets.** From M7 on, CI fails when a test-suite line that matched
  stops matching. A set A or B program must not get more than 5% slower
  than the committed baseline. That check runs on the cloud VM, not in
  GitHub CI (amended in M7: a full run takes about 4.5 hours, and the
  baseline belongs to the VM's machine class): `bench/harness.py
  compare bench/baselines/cloud-vm-4.json NEW.json`. Flagged programs
  are rerun before they count.
- **No skipped tests.** A known difference is listed with its bucket and
  the milestone that removes it. The list only shrinks.
- **Fragile parts.** Before touching the collector, fibers or threads:
  the stress runs in architecture.md "M5 status"
  (`RVM_LOCAL_GC_STRESS`, `RVM_HEAP_CHECK=1`, P12, P14, P15).

## Milestones

### M7: ground truth and stand-alone rvm

Nothing later can be judged without trustworthy numbers, and rvm cannot
be called a Guile while it needs Guile.

Steps:
1. **Test-suite harness in the repository** (`tests/guile-suite`):
   driver, comparison, the reference output of Guile 3.0.9, a per-file
   time limit. The known-difference list with a bucket per line. CI job
   with the ratchet.
2. **Triage:** every one of the 1,105 differences in a bucket, with a
   count per bucket and an owner milestone. Stock Guile's own failing
   lines triaged. Excluded lines counted.
3. **Benchmark harness:** median of 5 alternating runs, wall time and
   peak RSS, machine-readable output, committed baselines. Set B
   written.
4. **Self-hosted by default:** `RVM_EXPORTER=rvm` becomes the default.
   Case-dispatch order made independent of symbol hashes, so the
   fixpoint check is byte-identical on all 76 files.
5. **Bootstrap image:** a build produces the pre-compiled boot and
   compiler modules as one artifact (stage 0 by stock Guile, once, kept
   as a release asset; stages 1, 2 and 3 by rvm). A machine without
   Guile builds and runs rvm from it.
6. **Code cache:** the key covers the macros and modules a file was
   expanded against (today a changed macro leaves stale code); a size
   limit with eviction of least recently used units; `rvm --cache`
   subcommands to show and clear.
7. **`threads.test` hang:** reproduce under stress and fix, or 2,000
   clean runs of the case under `RVM_LOCAL_GC_STRESS` and record what
   was ruled out.

Exit criteria:
- CI runs the whole Guile test-suite and fails on any regression.
- The difference list sums to exactly the non-matching lines; no
  "other" bucket larger than 20 lines.
- A CI job in a container with no Guile installed builds rvm from the
  bootstrap image and passes the differential tests against recorded
  outputs.
- Stage 2 and stage 3 are byte-identical. (Stage 1 cannot equal stage
  2: macros in it were expanded by modules Guile compiled, so their
  psyntax labels carry Guile's session id. Amended in M7.)
- Editing a macro in one file recompiles its users (test).
- The cache stays under its limit across the full test-suite run.
- Baselines for sets A and B are committed; rerunning them differs by
  less than 5% per program. (Amended in M7: not met on the cloud VM.
  Whole runs shift by up to 2x on allocation-heavy programs: host
  memory cost and CPU steal. 46 of 79 programs stay within 5%. The
  baseline pools three runs; see architecture.md "M7 status".)
- No hang in 2,000 runs of `threads.test`.

### M8: runtime completeness

Everything in the difference list that is not frames, stacks or the
exclusions.

Steps:
1. **Signals and asyncs:** signal delivery through the safepoint poll
   flag, `sigaction`, `setitimer`, `alarm`, `system-async-mark`,
   `cancel-thread` of a running thread, `call-with-blocked-asyncs`.
   `Asyncs.tla` for delivery against safepoints and fiber switches.
2. **Ports:** Guile's port buffer objects and the suspendable-ports
   interface (`port-read-buffer`, `current-read-waiter` and the rest),
   as M11's fiber I/O builds on them. Encodings and conversion
   strategies checked against `ports.test` and `r6rs-ports.test`.
3. **Sockets and the network modules:** `socket`, `bind`, `accept`,
   `getaddrinfo`, `select`, `poll`; `(web server)`, `(web client)`.
4. **Numbers:** the 148 printing and inexact corner cases
   (`number->string` shortest round-trip, radix, exactness rules).
5. **GOOPS:** classes for every type Guile makes a class of; nested
   `equal?` dispatch on instances.
6. **FFI:** struct arguments and returns, `procedure->pointer`
   (trampolines generated with Cranelift, no libffi dependency).
7. **Stack overflow:** `call-with-stack-overflow-handler` honors its
   limit.
8. **`guile`-compatible command line, installed as `tera`:** (the project owner,
   2026-12-08: the implementation is Teramim and its command is `tera`,
   never `guile`, so it and stock Guile can be installed side by side;
   not `rvm`, which is Ruby Version Manager.) Every option of `guile` and the
   `guild` subcommands that make sense (`compile`, `disassemble` of rvm
   code, `help`, `list`), `GUILE_LOAD_PATH`, `GUILE_AUTO_COMPILE`,
   `--no-auto-compile` (runs the evaluator, like Guile), `-e`, `-s`,
   `-x`, `--r7rs`, shebang scripts. (`(ice-9 readline)` on a Rust line
   editor moved to M10, 2026-12-09: Guile's module is GPL, so it is a
   module of our own, next to the REPL and debugger work.)
9. **Guile bugs:** G4 (one form of `error`'s throw arguments, the
   evaluator's), G5 and G10 (patched copies of the two compiler passes),
   G8 (already absent; test added to CI).

Exit criteria:
- The difference list holds only the "frames and stacks" bucket and
  the exclusions.
- `sandbox.test` and `filesys.test` finish; no test file needs a time
  limit to end.
- Every confirmed G entry has a passing diff test.
- Stock Guile's own failing lines: each fixed or listed as a quirk.
- `check-guile`'s own driver runs under the `guile`-compatible binary
  with no harness of ours in between.
- Set A and B: no program slower than the M7 baseline by more than 5%
  (the signal poll and port buffers are the risk).

### M9: single-thread speed and memory

After M8, so the optimizations are measured against the complete
runtime and guarded by the full test-suite.

Steps, in order of expected gain per cost
([chez-optimization-candidates.md](chez-optimization-candidates.md)):
1. **Inline bump allocation in JIT code** (P1).
2. **Lazy saves instead of write-through** (P1).
3. **Calls:** check placement (candidate 6), then calls as jumps with
   returns through the frame (candidate 3) if the call-heavy programs
   are still behind after 1 and 2. Decide by measurement on takl, ntakl,
   ack, sum; a Fable 5.2 advisor reviews the design before code.
4. **Bignums:** profile pi, chudnovsky and set B first. Small-bignum
   fast paths and digit storage in the GC heap, then a GMP backend
   behind the numeric primitives if dashu cannot reach the target (it
   was accepted as about 7 times slower than GMP on huge numbers).
5. **Character and binary I/O:** `read-char`, `peek-char`, `write-char`,
   `read-line` and bytevector/string conversion inlined against the
   port buffer of M8.
6. **array1 and gcbench:** vector fill and allocation of large objects;
   collector triggers.
7. **Start-up:** boot heap snapshot with a static generation
   (candidate 5), built on M7's bootstrap image.
8. **Memory:** find where the 3x comes from (heap growth policy, block
   retention, bignum digits outside the heap, retained CPS, code cache
   mappings) and fix by size.
9. **Compiler speed:** profile Guile's compiler on rvm (set B) and fix
   the hot runtime paths it uses (hash tables, intmaps, symbols).

Exit criteria (median of 5, against Guile 3.0.9 with its JIT):
- Set A: faster on at least 50 of 56; none below 0.9x; geometric mean
  at least 1.8x.
- Set B: faster on every program except bignums; bignums at least 0.9x.
- Start-up: hello world at or below Guile's time.
- Peak RSS: at most 1.25x Guile by geometric mean over sets A and B,
  no program above 2x.
- Test-suite ratchet unchanged.

A target that is missed after two optimization passes is reported with
the profile that explains it, and the milestone closes; it is not
quietly lowered.

Done 2026-12-14: results, misses and their profiles are in
[architecture.md](architecture.md), "M9 status". Steps 7 (boot heap
snapshot) and 9 (compiler speed) were not done.

### M10: debugging and introspection

After M9, because calls-as-jumps and lazy saves change what a frame is.
Building this first would mean building it twice.

Steps:
1. **Frames:** `make-stack`, `stack-ref`, `frame-procedure-name`,
   `frame-arguments`, `frame-source`, `frame-bindings`, over
   interpreter and JIT frames, from the stack maps. Inlined and
   contified functions reported as Guile reports them.
2. **Backtraces:** on uncaught errors and `,bt`, with file and line;
   the REPL debugger (`,up`, `,down`, `,locals`, `,frame`).
3. **`(system vm program)`:** names, arities, source, docstrings,
   `procedure-property` for compiled procedures.
4. **Tools built on frames and signals:** `(statprof)`, `,trace`,
   `(system vm coverage)`, traps and breakpoints.
5. **Error message texts** that the test-suite checks.
6. **Assembler and friends as Scheme:** `(system vm assembler)`,
   `(system vm dwarf)`, `cross-compilation` run on rvm; `.go` files on
   the load path fall back to source.

Exit criteria:
- **Test-suite: 40,096 of 40,096 minus the listed exclusions.** The
  difference list is empty.
- A backtrace from JIT code names every frame Guile's does, on the
  differential tests that end in an error.
- `statprof` of a set A program attributes at least 95% of samples to
  named procedures.
- Frame metadata costs at most 2% on set A and at most 10% of code
  cache size.

### M11: multithreading

Steps:
1. **Parallel marking** in global collections; then measure whether
   pauses still matter and add concurrent marking only if they do.
2. **Coarse scaling:** find the 3.0x against 3.5x gap on `par-map`
   (stealing, wake-up latency, heartbeat) and close it.
3. **Locks:** uncontended mutex from 70 ns to 20 ns or less; condition
   variables without a futex call when nobody waits.
4. **Fibers:** preemption from the heartbeat; port I/O that suspends
   the fiber (epoll, on M8's suspendable ports); sleep and timers on
   the scheduler; fibers on the task workers with a heap per fiber
   where it measures faster. The Fibers library's own test-suite and
   benchmarks as the reference, fetched at test time.
5. **Cancellation** of a running task through the async mechanism of
   M8.
6. **Automatic parallelism:** `(srfi srfi-43)`, several vectors,
   `for-each` over vectors, array maps. Nothing that reorders effects.
7. **Verification:** detached heaps added to `HeapTree.tla` (today
   argued in a comment); a deterministic scheduler mode for replaying
   interleavings; ThreadSanitizer run of the Rust runtime in CI.
8. **Fragile-part cleanup:** per-thread state swapped by fibers
   gathered into one struct, so a new field cannot be missed by the
   swap or the root scan.

Exit criteria:
- Coarse CPU-bound (`par-map`, futures tree): wall time at or below
  Guile's on 1, 2 and 4 cores, and speedup at 4 cores at least Guile's
  (today 3.0x against 3.5x).
- Allocating `par-map`: at least 3.5x on 4 cores (the VM's ceiling).
- Nothing in the design caps at 4: no global lock or shared counter on
  a hot path (checked with `perf` on the parallel benchmarks), so the
  16-core push starts from measurement, not from rework.
- Global collection: mark phase at least 2.5x faster on 4 threads than
  on 1, on a 1 GB live heap; longest pause on gcbench at or below
  Guile's.
- Single-thread cost: set A within 2% of the M9 numbers with
  `RVM_WORKERS=0` and with the default.
- Fibers: the Fibers test-suite passes; faster than Guile Fibers on its
  own benchmarks; an echo server holds 10,000 connections; a fiber in
  an infinite loop does not stall the others.
- `threads.test`, `futures.test` and the Fibers suite: 1,000 runs each
  with no hang, under stress settings.
- All TLA+ specs check, including detached heaps and asyncs.

### M12: release

Steps:
1. **Install:** `make install` with a prefix, the directory layout
   Guile uses (`share/guile/3.0`, site directories, `%load-path`,
   `%load-compiled-path` mapped to the code cache), the `tera` command
   (no `guile` or `guild` names installed, so stock Guile can stay),
   `pkg-config`-free.
2. **Platforms:** Linux x86-64 and AArch64, macOS arm64, each in CI
   with the full test-suite. Release binaries with the bootstrap image
   inside.
3. **Ecosystem:** unmodified libraries run their own tests. Target
   list: Fibers, guile-json, guile-lib, guile-gcrypt (FFI), Haunt,
   guile-sqlite3 (FFI), the SRFI reference test suites Guile ships.
   Libraries that need C extensions are out of scope and listed.
4. **Robustness:** fuzz the reader, the CPS loader and the code cache
   loader; a corrupt cache entry is rebuilt, never a crash; 24-hour
   soak of the server benchmark and the REPL with stress settings; no
   leak growth over the soak.
5. **Documentation:** a user manual page (what differs from Guile, the
   exclusions, the knobs), an updated architecture.md, and the Guile
   bug log as upstream-ready reports.
6. **Final audit:** every requirement R1 to R12 and every "deviation"
   paragraph in architecture.md checked against the code; every
   criterion of M7 to M11 rerun on the release build.

Exit criteria:
- A fresh machine with no Guile: download, install, run a script, the
  REPL and `check-guile` with the published numbers.
- All three platforms pass the test-suite at parity.
- Every library on the target list passes its own tests.
- No crash from 24 CPU-hours of fuzzing; soak finishes with flat RSS.
- All earlier exit criteria still hold on the release build.

## Risks

| # | Risk | Effect | Answer |
|---|------|--------|--------|
| R1 | Scaling is measured on 4 vCPUs only | Contention that shows up at 16 cores or more stays hidden; "great at multithreading" is proven to 4 cores | Accepted. M11 targets are 4-core targets; scaling beyond is a separate push after M12 |
| R2 | "100%" needs exclusions (Guile bytecode, object layout, C API) | The headline number is 100% of the language, not of libguile | Accepted by the project owner. Exclusions listed by name and counted in M7; reported if above 150 lines |
| R3 | Calls as jumps is a rewrite of the JIT calling convention | Weeks of instability; stack maps, `call/cc`, fibers and overflow handling all touch it | Gate on measurement after the cheap steps; advisor review; behind a feature flag until it wins on set A with the test-suite green |
| R4 | Bignum target needs GMP | A C dependency (LGPL) in a pure-Rust build | Backend behind a feature; default chosen by the numbers; pure-Rust build stays available |
| R5 | Signals meet the parallel runtime | Async delivery at safepoints interacts with pin rules, fiber swaps and forks; new hangs | `Asyncs.tla` before code; stress runs; the hang counters in every exit criterion |
| R6 | Fiber preemption and suspendable I/O | The fragile hand-written swap grows | Step 8 of M11 first if the swap needs new fields |
| R7 | Frame metadata slows JIT code or bloats the cache | M9 gains lost in M10 | 2% and 10% limits as exit criteria; metadata kept out of line |
| R8 | The unexplained `threads.test` hang is a collector bug | Rare corruption or deadlock in production | M7 step 7 before anything is built on top; deterministic scheduler in M11 |
| R9 | Benchmark noise (10%) hides regressions and fakes wins | Wrong decisions | Median of 5 alternating runs from M7; ratchet at 5% |
| R10 | Self-hosting fixpoint: a miscompile of the compiler propagates | A bad bootstrap image | Stage 0 from stock Guile is kept; stage 1 equals stage 2 byte for byte in CI |
| R11 | Staying on 3.0.9 while Guile moves | Compatible with an old release | Version bump is a separate project after M12; the harness makes it a diff of two reference outputs |
| R12 | Ecosystem libraries need C extensions | Some popular packages cannot run | Out of scope; listed in the manual |
| R13 | Memory target: non-moving collector fragments on large heaps | 1.25x not reachable without compaction | Measure in M9 step 8 first; opportunistic evacuation is the fallback and is a collector change (fragile-parts rules apply). Moving support (`eq?` across forwarding, rehash of address-keyed tables, rereading arguments after a blocking region) was removed on 2026-12-08 as unused; evacuation re-adds what it needs from git history |

## Not in this plan

- The "extend Guile" project (multimethods, array API, SIMD and GPU
  backends, immutable data API).
- libguile's C API and C extensions.
- Scaling targets beyond 4 cores (a later push, on a 16-core machine).
- Guile versions after 3.0.9.
- Windows.
