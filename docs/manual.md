# Teramim user manual

Teramim runs Guile 3.0.12 programs. The command is `tera`; it takes the
options of `guile`. This page lists what a Guile user has to know:
what differs, what is left out, and the settings.

## Install and run

- `make install PREFIX=...` or unpack a release archive anywhere: the
  tree needs no Guile and can be moved (README, "Install").
- Nothing named `guile` or `guild` is installed, so Guile can stay on
  the same machine. The commands are `tera` and `tera-guild`.
- Libraries installed for Guile under the same prefix
  (`PREFIX/share/guile/site/3.0`) are found. `GUILE_LOAD_PATH` and `-L`
  work as in Guile.
- The first run of a user takes a few seconds: the compiler and the
  library's modules come out of the bootstrap image into the code cache. After that `tera hello.scm`
  starts in about 15 ms (Guile: about 7 ms).
- A source file is compiled the first time it runs and its code is
  cached, as with Guile's auto-compilation. `GUILE_AUTO_COMPILE=0` and
  `--no-auto-compile` run files in the evaluator, as in Guile.

## What is left out

Guile's own test-suite passes except for 208 result lines, all in these
groups (`tests/guile-suite/known-differences.txt` lists every line):

| Group | Lines | What it means for a program |
|---|---|---|
| Guile bytecode and ELF | 107 | `.go` files are not loaded or written; `load-thunk-from-memory` and the assembler's output do not run. tera has its own compiled form and cache. |
| Guile object layout | 83 | Code that looks inside libguile's objects sees nothing: `scm->object` of `(system base types)` raises an error; `%string-dump` and stringbuf sharing show nothing of libguile's. |
| C API and C extensions | 15 | No libguile: extensions written in C against `libguile.h` do not load. `(system foreign)` works: `dynamic-link`, `pointer->procedure`, callbacks, structs. |
| Guile bugs fixed here | 2 | Tests that expect the bug. |
| VM stack accounting | 1 | A test of Guile's own stack limit arithmetic. |

Names that are missing from Guile's modules, all about the first two
groups or about how `(oop goops)` dispatches, are in
`tests/exports/left-out.txt`; `tests/exports/check.sh` compares the
exports of every module with Guile's.

Also not there: Windows. macOS arm64 works and has its own ratchet (docs/macos-arm64.md).

## What behaves differently

- **Guile bugs.** docs/guile-bugs.md lists every place where Guile
  was found wrong (G1 to G46, with the version) and what tera does: most are fixed,
  three quirks are kept on purpose (G1, G2, G6), and G35 is the same.
- **Error messages.** The key and the arguments an exception handler
  gets are Guile's in what its test-suite checks. The text of some
  messages differs: Guile words the same error differently in compiled
  code and in the evaluator, and tera matches one of the two, not
  always the same one. Do not match on message text.
- **Unused structures.** A structure that nothing uses is not made, and
  a bad vtable given for it is then not noticed: `(begin
  (make-struct/simple 'not-a-vtable) 1)` is 1.
- **Uncaught errors.** What a program prints when an error reaches the
  top is not Guile's backtrace but Teramim's error report (next section).

## Error reports

An error nobody catches prints a report on stderr
(`runtime/lib/teramim/errors.scm`). It shows the source as it is
written, with line numbers and carets, says what went wrong in the
program's terms, and names the likely mistake, using whatever it can
find:

- **Parens.** A read error re-reads the file: where the indentation and
  the parens disagree is where the mistake probably is. A line that
  starts at or left of the column of a paren still open means a missing
  `)` on the line before; a line indented past a paren that the line
  before closed means a `)` too many there. A line like `* x x` is a
  call without its `(`; a string that runs over lines and holds a line
  of code is missing its closing quote. A syntax error in a form whose
  parens balance also gets the indentation check.
- **Shapes.** `let` without double parens, a binding with no value, an
  `if` with four parts, a `cond` clause without parens, and others.
- **Undefined names.** Typos of names in scope or in the file, a name
  some installed module exports (with the `use-modules` to add), a name
  defined below its use or local to another procedure, names from other
  languages (`print`, `len`, `return`).
- **Bad values.** Which argument was wrong, as written, and its value;
  `()` from going past a list's end, `#f` from a lookup that found
  nothing (naming the lookups in the file), a length used as an index,
  a value called as a procedure; the values of the variables the
  expression names, where the frame still has them.
- **Calls.** The calls that led to the error, outermost first, each as
  written; library frames in one line; a repeated call counted.
- **Stack overflow.** The depth, the innermost 2,000 and outermost 200
  frames with the millions between counted, and the call the innermost
  frames repeat, marked in the source as the runaway recursion.

`NO_COLOR` turns colors off (they are on only on a terminal). A
program that catches an error gets Guile's key and arguments as
before: a read or syntax error in a file that `load` compiles is raised
in the loading program with Guile's `read-error` or `syntax-error`
arguments. The report is a guess at the cause; if the report itself
fails, the error is printed as Guile prints it.
- **Parallelism.** Futures, `par-map`, `parallel` and `n-par-for-each`
  run on a work-stealing scheduler; each stolen task has its own heap.
  A `vector-map` over one vector from `(rnrs base)` or `(scheme base)`
  may run in parallel by itself (`RVM_NO_AUTOPAR=1` turns that off).
  That happens only when the compiler proves the function pure;
  anything else runs in order, as in Guile.
- **Fibers.** `(fibers)` is bundled (upstream commit f08253b with
  patches marked "Teramim:"); it does not need to be installed.
- **Debugging.** VM hooks, traps, `,trace`, statprof and coverage work
  in any engine, not only with `--debug`; statprof lists no primitives.
- **Deprecation summary.** Guile prints "Some deprecated features have
  been used" at exit; tera does not.
- **Reading untrusted text.** `read` of an array literal with a huge
  rank (`#23456789()`) allocates without bound, as in Guile (G35).
- **Foreign structs off x86-64.** On AArch64, `pointer->procedure`
  passes and returns structs of up to 16 bytes that hold an integer or
  pointer; larger structs and all-float structs raise an error.

## Specs: tests and speed from one line

`(teramim spec)` lets a function say what it takes and gives. It is an
addition: programs that do not use it are not affected, and the module
is plain Scheme that also runs on Guile (without the speed).

```scheme
(use-modules (teramim spec))

(define/spec (clamp (x exact-integer?) (lo exact-integer?) (hi exact-integer?)) -> exact-integer?
  #:requires (<= lo hi)
  #:ensures (lambda (r) (<= lo r hi))
  (max lo (min x hi)))

(clamp 'a 0 3)       ; error: argument x is not exact-integer?: a
(check-spec clamp)   ; clamp: 100 inputs passed
```

`-> SPEC`, `#:requires` and `#:ensures` may be left out.

| Spec | Meets it |
|---|---|
| a predicate | what it is true for |
| `(between LOW HIGH)` | an exact integer in the range |
| `(or SPEC ...)`, `(and SPEC ...)` | |
| `(one-of VALUE ...)` | one of the values (`eqv?`) |
| `(list-of SPEC)`, `(vector-of SPEC)` | a list or vector of such elements |

`(define-spec percent (between 0 100))` names a spec; the name is also a
predicate.

**What a call checks**: the arguments, `#:requires` and the result, as
far as that takes constant time. The elements of lists and vectors and
`#:ensures` are checked by the tests only. A call within the function to
itself does not check its result.

**Tests.** `(check-spec NAME)` calls the function with generated inputs;
`(check-specs)` does so for every function with a spec. Both take
`#:count` (100) and `#:seed` (1; the same seed gives the same inputs) and
return `#t` if no promise was broken. A failing input is made as small as
it gets before it is shown:

```
mean: failed after 2 inputs, simplest one found:
  (mean #())
  it raised Throw to key `numerical-overflow' ...
```

Inputs for a predicate of your own need a recipe:
`(define-generator prime? (one-of 2 3 5 7 11))`, or
`(built-by PROCEDURE SPEC ...)` for what a constructor makes.

**Speed.** The compiler uses what the checks leave true. A loop over
values with a `flonum?` or `(between ...)` spec, without calls or
allocation, keeps its numbers in registers, unboxed.

### Packed vectors

```scheme
(define-record/spec point (x single?) (y single?))
(define-packed points point?)

(define v (make-points 1000000 (make-point 0.0 1.0)))
(points-set! v 3 (make-point 2.0 1.0))
(point-x (points-ref v 3))
```

`define-record/spec` makes a record whose fields are checked and do not
change. `define-packed` makes vectors of them that hold only the fields,
side by side: here 8 bytes a point, where a vector of records takes 40.
It defines `make-points`, `points?`, `points-length`, `points-ref`,
`points-set!`, `list->points` and `points->list`.

A field's spec is its size: `(between LOW HIGH)` takes 1, 2, 4 or 8
bytes, `flonum?` 8, `single?` 4 (the number is rounded to single
precision), `boolean?` 1, `char?` 4, and another record its fields. A
packed vector can also hold one of these directly:
`(define-packed samples (between 0 65535))`.

`points-ref` makes a new record, so `eq?` does not hold between two
reads. A record that only its accessors see is never allocated.

## Settings

Environment variables. Guile's own (`GUILE_LOAD_PATH`,
`GUILE_AUTO_COMPILE`, `GUILE_HISTORY`, `GUILE_INSTALL_LOCALE`) work.

| Variable | Default | Meaning |
|---|---|---|
| `RVM_CACHE` | `~/.cache/rvm` | Directory of the code cache. |
| `RVM_CACHE_LIMIT` | 512 | Size limit of the cache, MiB. |
| `RVM_WORKERS` | cores minus one | Worker threads for futures and forks; 0 is the sequential runtime. |
| `RVM_GC_THREADS` | cores | Threads that mark in a collection; 1 uses less processor time on programs that collect a lot. |
| `RVM_HEAP_FACTOR` | 2.0 | Heap size after a collection, as a multiple of what is live (at least 1.1). Lower: less memory, more collections. |
| `RVM_JIT` | on | `0` runs everything in the interpreter (slower, less memory). |
| `RVM_OPT_LEVEL` | 3 | Guile compiler optimization level (2 is Guile's own default). |
| `RVM_NO_AUTOPAR` | unset | Set: no automatic parallel `vector-map`. |
| `RVM_STACK_WORDS` | | Size of the VM stack, in words. |
| `RVM_GC_TRACE` | unset | Set: one line per collection on stderr. |
| `RVM_GC_STATS` | unset | Set: collector and JIT totals at exit. |

The other `RVM_` variables in the source are for tests and debugging of
tera itself.

## The code cache

`tera` keeps exported and compiled code in `~/.cache/rvm` (`RVM_CACHE`
names another directory; `RVM_CACHE_LIMIT` is its size limit in MiB).

- `tera --cache show` lists it, `tera --cache clear` empties it,
  `tera --cache trim` applies the limit.
- Every cache file ends with a checksum. A damaged file (bad disk, cut
  write, edit) is found when it is read, and rebuilt; the program runs
  as if the entry had not been there. `tera --cache verify` checks every
  file and removes the damaged ones.

## Memory that is never returned

Three kinds of memory are kept until the process ends. A program that
runs for days and keeps creating them grows.

| What | Size | Guile |
|---|---|---|
| A symbol (`string->symbol`, `gensym`, the reader, macro expansion) | about 70 bytes plus the name | collected when unused |
| Code made at run time (`compile`, `eval` of a new form, `load`) | about 4 KiB for a small `lambda` through `compile` | kept too; Guile 3.0.9 aborts with "Too many root sets" within 8,000 `compile` calls |
| A thread that ended | about 160 bytes (its interrupt record) | collected |

The thread object itself, its result and its heap are collected.
`tests/soak/soak.scm` checks that everything else stays flat.
