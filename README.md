<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo/teramim-dark.svg">
    <img src="assets/logo/teramim-light.svg" alt="Teramim logo" width="128">
  </picture>
</p>

# Teramim

[![CI](https://github.com/ruliana/teramim/actions/workflows/ci.yml/badge.svg)](https://github.com/ruliana/teramim/actions/workflows/ci.yml)

**Guile 3.0.12, reimplemented in Rust.** Teramim runs Guile Scheme
programs unchanged, and on most programs it runs them faster than Guile.
The command is `tera`. It takes `guile`'s options and installs nothing
named `guile`, so the two can live on the same machine.

```sh
tera hello.scm          # run a script
tera                    # REPL, with Guile's debugger
tera -c '(display 42)'  # evaluate an expression
```

- **Guile's own Scheme code on a new VM:** psyntax, `boot-9`, the
  compiler and the standard library are Guile's. Teramim replaces
  libguile and Guile's bytecode VM, plus a few modules tied to them
  ([runtime/](runtime)).
- **Faster:** an interpreter plus a copy-and-patch JIT (x86-64 and
  AArch64). Most r7rs-benchmarks programs are faster than on Guile with
  its JIT ([numbers](#performance)).
- **Parallel:** futures, `par-map` and threads run on a work-stealing
  scheduler with per-task heaps and a garbage collector that marks in
  parallel. Fibers is bundled.
- **Compatible:** 99.6% of Guile's own test suite matches, and the rest
  is listed line by line. guile-json, guile-lib, guile-gcrypt,
  guile-sqlite3 and Haunt pass their own tests.
- **Error reports that name the mistake:** an uncaught error shows
  the source as written and the likely cause: a missing `)` found from
  the indentation, a typo in a name, the module that exports it
  ([details](docs/manual.md#error-reports)).
- **Self-hosted:** `eval`, `compile`, the REPL, backtraces, `,break`,
  `,step`, `,trace`, statprof and the FFI (`(system foreign)`) all work.
- **Runs on** Linux x86-64, Linux AArch64 and macOS arm64, JIT on all three.

## What's new in 1.1.9

A release of fixes, found by running the tests of 36 real projects,
unmodified, on Guile 3.0.12 and on Teramim: Guix, Mes, Shepherd, guile-git,
Nyacc, Haunt and others. Anyone can repeat that with
[`tests/corpus/run.py`](tests/corpus/run.py), and every change to Teramim
runs it now, without Guix.

What stopped programs:

- **A file that does not compile runs.** Guile warns and evaluates the file;
  Teramim ended the program. Guix and Mes did not start because of this.
- **Modules that import each other** could compile for ever: a program with
  twelve of them did not start.
- **`guile-git` and `guile-lzlib`** found a function of libguile missing, and
  guile-git could crash when it freed what it had allocated.
- **A generic function called with more than 20 arguments**, as `make` with
  ten keywords is, raised an error.
- **A new `-L DIRECTORY` compiled the whole program again.** Now only what the
  directory changes is compiled.

What gave wrong results:

- **`sendfile` put bytes in the wrong order** when the port had text to write:
  what was displayed before came after the copied file.
- **`select` reported a refused connection** as an exceptional condition too.
- **`dynamic-link` did not raise an error** for a library that is not there.
- **Objects that C libraries free** were freed in another order than in Guile,
  an owner before what belongs to it.
- `stat` and `fsync` refused output ports, `%make-void-port` refused modes that
  Guile takes, and `(backtrace)` raised an error.
- **Futures that store into the same object** could damage memory: a wrong
  value, or a crash later.
- **At the prompt**, `load` did not find a file of the current directory,
  reports could quote the wrong line, and `retry` ran the code from before an
  edit.

Large files compile faster: one with 2,000 definitions in 49 s, was 75. The code
cache holds 4 GB, was 512 MB (`RVM_CACHE_LIMIT`).

## What changed in 1.1.8

**Programs as one file.** `tera bundle -o shop shop.scm` makes a file that
runs on a machine without Teramim. A small program takes 9 MB, one with
Fibers and a web server 11 MB ([manual](docs/manual.md#bundles)).

**The Linux binaries run on older systems**: Ubuntu 22.04 and Debian 12.
They need glibc 2.35 and no other library. (1.1.7 asked for glibc 2.38,
though this page said 2.35.)

Two things behave differently, both as in Guile:

- **A literal is read-only for every procedure.** `array-set!`,
  `array-fill!`, `bitvector-set-bit!`, `get-string-n!` and others raise an
  error where they changed a string, bytevector or bitvector that is written
  in the program. Changing a string this way could damage memory later.
- **Starting a program does not write out buffers.** If your program prints to
  a file or a pipe and then calls `system`, call `(force-output)` first to
  keep the order.

Fixes. All of these are in 1.1.7 too:

- **Wrong answers** of `logand` when it takes the result of another bit
  operation or a subtraction, and that is negative. Guile 3.0.12 has this
  bug in its compiler, and raises an error in the same place.
- **Guardians** could give one object to two threads, or lose one. In
  Fibers this could show as "Bad file descriptor".
- **Text of other threads** could be lost, doubled or out of order in files
  while a program was started, and the start could wait for ever.
- **`cancel-thread` and `system-async-mark`** did not end most waits: reads,
  writes, sockets, `system`, locks. A signal in the middle of a read lost
  what was read already.
- **A module that starts threads while it loads** could hang, and so could
  the first long `map` of a program.
- **A crash on Ubuntu** took five minutes, to write a core dump of the whole
  address range.
- **A crash** when a character with an accent was stored in a string of more
  than a billion characters. It raises `out-of-memory`.

Also: `append` copies each list once, which makes programs that use it a lot
up to 10% faster. For work on Teramim itself, `./lab` measures speed and
memory: `race`, `blame`, `cost`, `gaps` ([guide](docs/lab.md)).

## What changed in 1.1.7

If your program uses threads, futures, fibers or `par-map`, or runs on a
Mac, do not stay on an older version.

- **Fix: memory could keep growing in programs with threads.** While
  `par-map` or futures ran, the garbage of other threads was not
  collected. One of the test programs took 1.4 GB, and now takes 58 MB.
- **Fix: `with-mutex` in fibers.** A fiber could be preempted while it had
  a mutex, and then end with an error or hang when another thread took it
  over.
- **Fix, macOS: starting a child process could fail** when another thread
  closed a file at that moment.
- **Fix: variables without a name in the debugger.** `tera --batch`, frames
  at the REPL and error reports did not know a variable bound to the
  result of a call, as in `(let ((each (price item))) ...)`.
- **Fix: slow TLS** on a socket without a buffer: it read one byte per
  system call.
- **Fix: `tera -c` with a misspelled module** took 45 seconds or more
  to print its error.
- **For work on Teramim itself:** `./lab` builds any version, repeats a run
  with threads exactly, and searches for the schedule that makes a program
  fail ([guide](docs/lab.md)). `RVM_SCHEDULE` replaces the variables
  `RVM_GC_STRESS`, `RVM_LOCAL_GC_STRESS`, `RVM_HEAP_CHECK`,
  `RVM_SCHED_SEED`, `RVM_DET_SEED`, `RVM_HEARTBEAT_US`,
  `RVM_JIT_THRESHOLD` and `RVM_HOT`.

## What changed in 1.1.6

**Two things are gone.** Check these before you upgrade:

- **`(teramim spec)`** (`define/spec`, `define-record/spec`,
  `define-packed`, `check-spec`), new in 1.1.4. A program that uses it
  needs its own copy of the module's
  [files in 1.1.5](https://github.com/ruliana/teramim/tree/v1.1.5/runtime/lib/teramim).
- **`(gnutls)`**. A program that imports it stops working. `https` in
  `(web client)` now needs nothing installed: TLS is part of `tera`, and
  the new `(teramim tls)` puts it on any port. TLS 1.0 and 1.1 are no
  longer supported ([manual](docs/manual.md#https)).

New and better:

- **For agents and scripts:** `tera check FILE...` lists what is wrong in
  files without running them, `tera test FILE...` runs SRFI 64 tests and
  exits with 1 when one fails, and `tera doc NAME` tells which module has
  a name ([guide](docs/agents.md)). A misspelled module gets a line number
  and a suggestion.
- **Breakpoints without a prompt:** `tera --batch --break 'FILE:LINE log:
  n={n}' FILE` prints values while a program runs, and `--catch` stops where
  an error is raised ([manual](docs/manual.md#debugging-without-a-prompt)).
- **Less memory.** Small collections skip Teramim's own modules, `sort`
  uses one extra vector, and symbols, fluids and procedures that nothing
  uses are freed. A program that catches exceptions in a loop no longer
  grows.
- **Large programs**, such as compilers, run and import faster, and
  their machine code takes less memory.
- **Compiling is faster.** Imports compile in parallel, and a file
  whose content did not change is not compiled again.
- **Libraries can ship compiled code** (`tera-guild compile -o`).
- **Huge integers** multiply, divide, read and print several times
  faster: at 4 million digits, faster than GMP, which Guile uses.
- **Loops over text with accents** are 3 to 4 times faster.
- **`define/memoize`**, and `%pure?` proves more functions, so more
  loops run on all cores by themselves.
- **Recursion** goes up to 22 million calls deep, from 5 million.

Fixes:

- **Crash:** a hot loop with a `case` that goes back to the start of the
  loop could end the process.
- **Limits:** when memory, threads, files or disk run out, or the cache
  directory cannot be written, a program goes on or gets an error it can
  catch.
- **Threads** may change the same string, port or environment without a
  lock and without a crash. A cancelled thread no longer leaves a mutex
  locked.
- **`write` of circular or deeply nested data** could take minutes or
  never end.
- **`memoize`** did not warn about a variable that code outside any
  function changes.
- What the test suites of Nyacc, Goblins and Hoot found, which now run
  on Teramim.

## What changed in 1.1.5

- **Fix: memory corruption, crashes and hangs in programs with
  threads.** The collector could free an object that a future had just
  stored (since 1.0.0). Redefining a binding with `eval` while another
  thread loads code could end the process. `wait-condition-variable`,
  `call-with-new-thread` and `primitive-fork` could wait for ever.
- **Long `map`, `fold` and `vector-map` loops use all cores by
  themselves**, when the compiler proves that the function has no
  effects. Results, errors and their order stay Guile's. Short loops run
  in order, as before.
- **`(teramim memoize)`** remembers what a function returned, and warns
  when that may be wrong ([manual](docs/manual.md#remembering-results)).
- **Fix: wrong answers.** Among them: `force` of one promise from
  several threads, methods added to `abs`, `sqrt`, `quotient`, `sin` and
  others, R6RS fixnum and flonum procedures with four arguments or more,
  and `define-generic` in a procedure that runs twice.
- **Fix: a slow first run.** Four compiler modules were missing from the
  image, so the first program with a `case` on five symbols, for
  example, took about 9 s. It now takes about 3 s, and 0.2 s after any
  other program has run.
- **Fix: false errors in loops.** `(if (symbol? p) (symbol->string p) p)`
  in a loop could convert before the test and raise an error. A loop
  with `(if (>= t 0) (sqrt t))` could fail to compile.
- **Fix: `open-output-pipe` inside `with-output-to-string`** failed.
- **More checks before a release:** CI runs every comparison program in
  threads, in futures and under interrupts too, and compares 116,000
  random calls with Guile.

## What changed in 1.1.4

- **Fix: programs with futures or `par-map` could crash.** Memory was
  corrupted when code inside them used a string port, for example
  through `(format #f ...)`, or loaded GOOPS. 1.1.1, 1.1.2 and 1.1.3
  have this bug: upgrade from them. Leaving a future through a continuation or a
  signal handler could also hang.
- **Fix the bug and go on.** After an error at the REPL, `,retry` runs
  the failed call again with your new definition, and `,return` goes on
  with a value. A saved file reloads by itself, and `,save` writes what
  you changed at the prompt into your files.
- **Editors.** Geiser works. `tera-repl lsp` is a language server, and
  `teramim-vscode.vsix` on the release page is the VS Code extension.
- **`https`** works in `(web client)`, through the installed GnuTLS.
- **Specs** (`define/spec`), removed in 1.1.6.
- **Loops without calls or allocation** keep their variables in
  registers.
- **Compiled files:** `compile-file`, `load-compiled` and
  `load-thunk-from-memory` work, in Teramim's own format.
- **Fix: Ctrl-C between two expressions** ended the REPL.
- **Fix: a thread that calls `(gc)` in a loop** kept the other threads
  from running.

## What changed in 1.1.3

- **A new REPL.** `tera` at a terminal has history, completion,
  multi-line editing and colors. An error shows the line you typed, or
  the line in your file, with the bad value marked.
- **Other programs can work in your REPL**, such as an editor or an AI,
  through the new command `tera-repl` or any nREPL client. They can look
  into an open error, read its variables and replace a function typed
  at the prompt while you work.
- **Fix: a program with threads could freeze** while one of them waited
  in `accept`, `connect`, `recv` or `open`: the garbage collector waited
  for that thread.
- **Fix: some valid programs did not compile.** Constants from 2^63 to
  2^64-1 stopped the compiler in arithmetic and comparisons, and so did
  integer operations on a sum with a fraction, such as `(ash (+ 1/3 n) 2)`
  (Guile's own compiler fails there too: G45). A rare "not found" error
  in the compiler is gone.
- **Fix: a variable read before its `define`** was `#<unspecified>` in
  compiled code. It is an "unbound variable" error now.
- **The JIT's templates are written in Rust**, not C. Same speed, and
  Teramim still builds with stable Rust.

## What changed in 1.1.2

- **First run in about 2 s instead of 12.** The bundled image now holds
  the whole library compiled. After that, the first use of a module such
  as `(web server)` or `(fibers)` takes under a second. It used to
  compile the module and all it needs, up to 23 s. The download grows
  from 11 to 17 MB.
- **Compiling long files** takes memory in proportion to their length,
  not to its square.
- **Missing names:** `(system foreign-object)` and some core procedures
  did not exist. CI now compares the exports of all 347 modules with
  Guile's ([the gaps that are left](tests/exports/left-out.txt)).
- **Range checks:** `integer->char` cut its argument to 32 bits, and
  `string-count`, `string-fold` and others did not check their range.
  They answer as Guile does now.

## What changed in 1.1.1

- **Crash and memory-corruption fixes.** Ordinary Scheme code could
  write outside an object (a negative offset in `string-copy!`,
  `substring-move!` or `bytevector-copy!`, a huge `make-array`) or end
  the process (two threads on one port, `equal?` on circular data, huge
  allocations, a wrong argument type). Bad arguments now raise errors a
  program can catch, and threads that share a port no longer crash. A
  table of edge cases and random calls to every primitive run in CI.
- **Corrected memory numbers.** The ratios published for 1.0.0 and 1.1.0
  were too low: the benchmark script counted its own memory, about
  15 MB, in Guile's small programs. The real ratios of 1.1.0 are 2.6x
  (r7rs set) and 2.4x (set B), not 1.9x and 1.7x.
- **Less memory:** 2.1x Guile's (r7rs set) and 1.7x (set B). Regular
  expressions and other memory outside the heap now count towards a
  collection, compiled regexes are reused, and the collector reuses
  holes of 16 bytes instead of 256. `graphs` peaks at 107 MB instead of
  280, and pays for it with 1.25x the time.
- **Faster.** GOOPS calls remember the method at each call site. Hot code
  has closures, methods and primitives inlined into it. String and
  bytevector access, output, multiple values, and optional and keyword
  arguments cost less per call.
- **Start-up.** `hello world` takes about 12 ms, against 20 ms
  for 1.1.0 and 8 ms for Guile on the same machine.
- **Fixes:** `equal?` reaches GOOPS methods inside lists, vectors and
  hash tables; a signal that arrives just before `sigaction` runs the
  handler it arrived under (G41); on AArch64 a thread could see an
  object before its contents; on macOS a stopped timer could still end
  the program; a read from a custom port could go on with another
  port when a signal handler or a port clean-up ran in between.

## What changed in 1.1.0

- **Guile 3.0.12.** Teramim now tracks Guile 3.0.12 (1.0.0 tracked
  3.0.9).
- **New JIT.** Cranelift is gone. The JIT copies and patches
  precompiled machine-code templates (stencils), on x86-64 and AArch64,
  Linux and macOS. Compiling the compiler takes 25 ms of JIT time
  instead of 3 s.
- **Error reports.** An uncaught error prints a report that shows the
  source as written and names the likely mistake.

## Install

Download the archive for your machine from the
[latest release](https://github.com/ruliana/teramim/releases/latest),
unpack it anywhere and run `bin/tera`. The tree needs no Guile and can
be moved.

```sh
# Linux x86-64 (for AArch64: aarch64-unknown-linux-gnu)
curl -LO https://github.com/ruliana/teramim/releases/download/v1.1.9/tera-1.1.9-x86_64-unknown-linux-gnu.tar.gz
tar -xzf tera-1.1.9-x86_64-unknown-linux-gnu.tar.gz
export PATH="$PWD/tera-1.1.9-x86_64-unknown-linux-gnu/bin:$PATH"
tera --version
```

```sh
# macOS arm64, version 15 or later
curl -LO https://github.com/ruliana/teramim/releases/download/v1.1.9/tera-1.1.9-aarch64-apple-darwin.tar.gz
tar -xzf tera-1.1.9-aarch64-apple-darwin.tar.gz
export PATH="$PWD/tera-1.1.9-aarch64-apple-darwin/bin:$PATH"
```

`SHA256SUMS` on the release page has the checksums.

- **Linux:** the binaries need glibc 2.35 or later (Ubuntu 22.04, Debian
  12) and no other library. They do not run on musl (Alpine). On an older
  system, [build from source](#build-from-source).
- **macOS:** the binary is signed ad hoc, not notarized. If you
  downloaded it with a browser, clear the quarantine flag first:
  `xattr -dr com.apple.quarantine tera-1.1.9-aarch64-apple-darwin`.
- **First run:** takes about 2 s on a 4-core VM: the compiler and the
  library are unpacked from the bundled image into `~/.cache/rvm`
  (100 MB). Your own files are compiled the first time they run. Later
  runs load from the cache.
- Libraries installed for Guile under the same prefix
  (`PREFIX/share/guile/site/3.0`) are found. `GUILE_LOAD_PATH` and `-L`
  work as in Guile.

Windows is not supported.

## Try it

A script:

```scheme
;; fib.scm
(define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
(display (fib 30))
(newline)
```

```console
$ tera fib.scm
832040
```

Parallel map, on all cores:

```scheme
(use-modules (ice-9 threads))
(define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
(display (par-map fib '(30 31 32 33)))   ; (832040 1346269 2178309 3524578)
```

Fibers and channels, with no installation step:

```scheme
(use-modules (fibers) (fibers channels))
(run-fibers
  (lambda ()
    (let ((ch (make-channel)))
      (spawn-fiber (lambda () (put-message ch "hello from a fiber")))
      (display (get-message ch)))))
```

The REPL has line editing, colors and Guile's debugger. An error shows
where it is in what you typed, or in the file:

```console
$ tera
scheme@(guile-user)> (define (f x) (car x))
scheme@(guile-user)> (list (f 5))
called from (outermost first):
  <prompt>:2:7
      (f 5)

error: `car` needs a pair as argument 1, but got 5
 --> <prompt>:1:15, in `f`

1 | (define (f x) (car x))
  |                    ^ this is 5

note: `x` is 5

Entering a new prompt.  Type `,bt' for a backtrace or `,q' to continue.
scheme@(guile-user) [1]>
```

Other programs, such as an editor or an AI, can work in the same REPL
while you use it, through `tera-repl` or any nREPL client:

```console
$ tera-repl frames e1
0  f  <prompt>:1:15
     x = 5
1  _  <prompt>:2:7
$ tera-repl eval --as ai '(define (f x) (car (list x)))'
```

The [manual](docs/manual.md#operating-the-repl-from-other-programs) has the rest.

Anything in the [Guile manual](https://www.gnu.org/software/guile/manual/)
works the same way, except what is listed under
[Compatibility](#compatibility).

## Performance

Every release is measured against Guile 3.0.12 with its JIT
(`compile-file -O3`), and this table is made from the results:

[![The latest release's speed and memory against Guile. The site has the same numbers as text.](https://ruliana.github.io/Teramim/performance.svg)](https://ruliana.github.io/Teramim/#speed)

Set A is [r7rs-benchmarks](https://github.com/ecraven/r7rs-benchmarks),
set B is [bench/apps](bench/apps), and `par-map` is
[bench/par/parmap.scm](bench/par/parmap.scm). Means are geometric. Each
program is on [the site](https://ruliana.github.io/Teramim/#speed), and
the raw data is `bench.json` on the release page.

Reproduce with `bench/harness.py run --set ABP` (set A needs
`bench/fetch-r7rs.sh`). These are one machine and one set of runs:
on a shared VM single programs move by 10% or more between runs.

## Why not use Teramim

- **Memory.** Peak resident memory is higher than Guile's on both sets
  ([numbers](#performance)). Code compiled at run time is never freed.
  Causes and plans: [docs/memory-plan.md](docs/memory-plan.md) and
  [docs/manual.md](docs/manual.md#memory-that-is-never-returned).
- **Start-up.** `hello world` takes longer than on Guile
  ([numbers](#performance)). For many short-lived processes, Guile is faster.
- **No C extensions.** There is no libguile, so extensions written in C
  against `libguile.h` do not load. Bindings through `(system foreign)`
  work.
- **No Guile bytecode.** Files that Guile compiled (`.go`) do not load.
  Teramim has its own compiled form, cached in `~/.cache/rvm`, and a
  library can ship files in that form (`tera-guild compile -o`).
- **Young.** Guile has decades of use. Teramim was tested against
  Guile's test suite, differential tests, fuzzers and soak runs, but not
  against years of real programs.
- **macOS** needs version 15 or later, and the binary is not notarized.

## Compatibility

Guile's test suite has 45,141 result lines that pass on Guile 3.0.12.
On Linux x86-64 and AArch64 Teramim matches all but 148 (99.67%). CI
fails on any new difference. Every one of the 148 is in one of these
groups ([full list](tests/guile-suite/known-differences.txt)):

| Group | Lines | What it means |
|---|---|---|
| Guile bytecode and ELF | 44 | files Guile compiled, and the assembler's output |
| Guile object layout | 89 | `(system base types)`, `%string-dump`: code that looks inside libguile's objects |
| C API | 5 | no libguile |
| Guile bugs fixed here | 8 | tests that expect the bug |
| VM stack accounting | 2 | Guile's own stack limit arithmetic |

On macOS arm64, 44,960 lines match (99.60%): the same 148, plus 33
lines where macOS differs from Linux (no abstract Unix sockets, CPU
affinity, `O_PATH`, `clone`/`unshare` or `/proc`; tests that skip
themselves on macOS or need glibc; Apple's French locale). See
[docs/macos-arm64.md](docs/macos-arm64.md).

Other differences a Guile user should know: [docs/manual.md](docs/manual.md).
Bugs found in Guile itself, and what Teramim does about each (G1 to
G66): [docs/guile-bugs.md](docs/guile-bugs.md).

## How it works

Guile's compiler turns Scheme into CPS. Teramim's exporter
([export/](export)) writes that CPS out, and a Rust compiler
([rvm/](rvm)) turns it into its own register bytecode. The VM runs the
bytecode and JIT-compiles hot code by copying and patching
precompiled machine-code templates (stencils, for x86-64 and AArch64).

The runtime is Rust: numbers (fixnums, self-tagged flonums, bignums and rationals via
[dashu](https://crates.io/crates/dashu)), UTF-8 strings with a sampled
index for `string-ref`, ports, threads and a work-stealing scheduler,
and a heap-tree garbage collector that marks in parallel. Guile 3.0.12
compiles the compiler once, to build the bootstrap image. From then on,
Teramim compiles everything itself, including its own compiler.

Design and decisions: [docs/architecture.md](docs/architecture.md).
Rules every change follows: [docs/principles.md](docs/principles.md).

## How Teramim was built

Teramim was written by AI agents (Claude), directed by me,
with no human code review. I had two questions.

### 1. Is rewriting software cheap now, if the tests are good?

The bet: an AI can rewrite a large system if something checks every step
without a person. Teramim had four kinds of checks:

- **Guile's own test suite** as a ratchet: 45,141 result lines that
  pass on Guile. CI fails on any line that stops matching.
- **Differential tests:** 141 programs whose output must equal what
  Guile printed.
- **Property tests:** the computer generates thousands of random
  programs and checks that Teramim gives the same answer as Guile, or as
  a simpler model, every time ([rvm/tests/props.rs](rvm/tests/props.rs)).
- **TLA+ specifications:** precise models of the concurrent parts
  (collector, scheduler, threads), where a tool checks every possible
  order of events before any of it is coded ([spec/](spec), 9 models).

What happened:

- **About a week of work.** The first plan was merged on 2026-12-06 and
  1.0.0 on 2026-12-16, with a five-day pause in between. That covered 89
  merged pull requests, about 42,000 lines of Rust and 5,000 of
  Scheme of its own.
- **Rewrites inside the rewrite were cheap too.** Moving every string
  from UTF-32 to UTF-8 changed the string layout under the whole VM, and
  took 1 hour 51 minutes from the go-ahead to the merge
  ([docs/utf8-strings.md](docs/utf8-strings.md)). The macOS port went
  from a map of 129 compile errors to passing the whole test suite in
  one day.
- **The checks caught what review would likely have missed.** The
  `Asyncs` TLA+ model found that asyncs left queued after one of them
  throws were stranded. The `HeapTreeDynamics` model reproduces a heap
  corruption that a stress test had hit only once. A property test
  found that `(- 0 0.0)` gave `0.0` instead of `-0.0`.
- **Guile itself got tested.** Comparing two implementations found 35
  places where Guile is wrong ([docs/guile-bugs.md](docs/guile-bugs.md)).
- **What the tests did not demand stayed weak.** Nothing failed a build
  on memory or start-up time, and those are the two worst numbers.

### 2. Should we always reach for the state of the art?

The bet: AIs know the research literature, so trying the best known
technique costs little, as long as tests and benchmarks decide whether
it stays. Guile uses the Boehm collector and one heap shared by all
threads. Teramim's parallel runtime follows
[MPL](https://github.com/MPLLang/mpl), a research compiler for parallel
ML:

- **A heap per task, arranged as a tree** that mirrors fork and join.
  A task collects its own heap without stopping the others. A join
  appends the child's blocks to the parent's, with no copying.
- **Adapted to mutation.** MPL relies on ML rarely mutating data. Scheme
  mutates pairs, vectors and hash tables everywhere. MPL checks pointer
  loads with a read barrier. Teramim instead pins an object when a store
  makes it visible to another task, so single-threaded code pays nothing.
- **A deep-immutable bit** in each object header, set at construction,
  marks data that can be shared or copied between tasks freely.
- **Heartbeat scheduling:** a fork costs a push and a pop until a timer
  promotes it to a real task, so fine-grained parallel code needs no
  tuning.
- **Purity inference:** when the compiler proves a function has no side
  effects, a long `map`, `fold` or `vector-map` over it finishes in
  parallel by itself.
- **Kept Guile's semantics:** raw Guile threads, mutexes and
  continuations behave as in Guile. Raw threads were first fitted into
  the task tree. That did not fit (13,352 pins in one benchmark), so each
  now starts in a global heap of its own, and pins dropped to 0.

Result on 4 cores: `par-map` with allocation runs 3.3x faster than on
one core, while Guile's gets slower (1.83 s to 2.20 s). The target was
3.5x. Speed-up past 4 cores is not measured.

### What I learned

- **AIs reason well locally, so they patch.** Given a failing test, an AI
  adds an `if` for the case that failed. After enough of those the code
  turns brittle. Things improved once I wrote down principles every
  change must follow ([docs/principles.md](docs/principles.md)): keep
  the codebase lean, and make the special case the normal case.
- **[Make the special case the normal case](https://human-free-zone.bloggo.blog/posts/make-the-special-case-the-normal-case)
  gave the AI a local trigger for global reasoning.** An `if` that names
  one failing case is a signal to stop and ask which assumption of the
  general path made the case special. Every bug-fix PR states that
  assumption, the move, and how many conditionals it added and removed.
  Examples:
  - *Heap corruption under `par-map`* (PR 67). The assumption was "a
    heap that is its parent's only child was split off by the same task".
    The fix changed the general rule and deleted a branch that only the
    bug could reach.
  - *The collector audit* (PRs 74 to 79). Two encodings for a global heap,
    ownership by convention, and a three-step finish that relied on
    comments for its order were each replaced by one representation. The
    `DETACHED` special case disappeared.
  - *Cancelling a thread that runs a fiber* (PR 78). The assumption was
    "a prompt around running code is on the thread's dynamic stack". The
    fiber's dynamic stack now includes its resumer's, so no
    fiber-specific cancel path was needed.
  - *Regex on macOS.* Instead of a macOS branch around Apple's
    `regcomp`, every platform now uses the gnulib regex that Guile uses.
    The result is one engine with the same answers everywhere.

  It did not stop every patch. Some fixes still add an `if`, kept in one
  place with a comment saying why the general path could not absorb it.

## Build from source

You need Rust 1.85 or later, a C compiler and libunistring
(`libunistring-dev` on Debian/Ubuntu, `brew install libunistring` on
macOS). For the bootstrap image you need either Guile 3.0.12 installed
(`tools/install-guile.sh ROOT` builds it from source; distributions do
not package it yet), or the `tera.rvi` image from a release.

```sh
git clone https://github.com/ruliana/teramim && cd teramim
make install PREFIX=$HOME/.local               # with Guile 3.0.12 installed
make install PREFIX=$HOME/.local IMAGE=tera.rvi  # without Guile
```

`make install` lays out `bin/tera`, `bin/tera-repl` (operates a running REPL),
`bin/tera-guild` (the `guild`
commands that apply), `share/tera` and Guile's site directory under
`PREFIX` (default `/usr/local`; `DESTDIR` is honoured). `make dist`
builds a release archive in `build/`.

Working on Teramim itself: [CLAUDE.md](CLAUDE.md) has the test loop.
`make check` runs the differential tests.

## Documentation

- [docs/manual.md](docs/manual.md): user manual: differences from Guile, settings, the code cache
- [docs/architecture.md](docs/architecture.md): design, milestones and their results
- [docs/guile-bugs.md](docs/guile-bugs.md): bugs found in Guile
- [docs/macos-arm64.md](docs/macos-arm64.md): the macOS port
- [docs/memory-plan.md](docs/memory-plan.md): where memory goes
- [docs/utf8-strings.md](docs/utf8-strings.md): the string representation
- [docs/releasing.md](docs/releasing.md): how to cut a release

## License

Teramim is free software under the GNU Lesser General Public License,
version 3 or (at your option) any later version, the same terms as
Guile: see [COPYING.LESSER](COPYING.LESSER), which builds on the GNU
General Public License in [COPYING](COPYING). Copyright (C) 2026 the
Teramim authors. Before 2026-12-08 the repository was MIT-licensed.

Files copied or adapted from Guile keep their original copyright
notices. Guile's own test suite (GPL) is downloaded by
`tests/guile-suite/fetch.sh` for testing only and is not part of the
repository or of any package.
