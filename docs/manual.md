# Teramim user manual

Teramim runs Guile 3.0.12 programs. The command is `tera`; it takes the
options of `guile`. This page lists what a Guile user has to know:
what differs, what is left out, and the settings.

## Install and run

- `make install PREFIX=...` or unpack a release archive anywhere: the
  tree needs no Guile and can be moved (README, "Install").
- Nothing named `guile` or `guild` is installed, so Guile can stay on
  the same machine. The commands are `tera`, `tera-repl` and
  `tera-guild`.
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

Guile's own test-suite passes except for 139 result lines, all in these
groups (`tests/guile-suite/known-differences.txt` lists every line):

| Group | Lines | What it means for a program |
|---|---|---|
| Guile bytecode and ELF | 44 | Files Guile compiled and the output of `(system vm assembler)` do not run. What tera compiles has its own form (see "Compiled files"). |
| Guile object layout | 83 | Code that looks inside libguile's objects sees nothing: `scm->object` of `(system base types)` raises an error; `%string-dump` and stringbuf sharing show nothing of libguile's. |
| C API and C extensions | 5 | No libguile: extensions written in C against `libguile.h` do not load. `(system foreign)` works: `dynamic-link`, `pointer->procedure`, callbacks, structs. |
| Guile bugs fixed here | 5 | Tests that expect the bug. |
| VM stack accounting | 2 | Tests of Guile's own stack limit arithmetic. |

Names that are missing from Guile's modules, all about the first two
groups or about how `(oop goops)` dispatches, are in
`tests/exports/left-out.txt`; `tests/exports/check.sh` compares the
exports of every module with Guile's.

Also not there: Windows. macOS arm64 works and has its own ratchet (docs/macos-arm64.md).

## What behaves differently

- **Guile bugs.** docs/guile-bugs.md lists every place where Guile
  was found wrong (G1 to G52, with the version) and what tera does: most are fixed,
  three quirks are kept on purpose (G1, G2, G6), and G35 and G49 are the same.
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

## https

`(web client)` opens `https` addresses and checks certificates, with no
library to install: TLS is rustls, inside `tera`. It speaks TLS 1.2 and
1.3.

- The authorities come from `/etc/ssl/certs`; on macOS, where that
  directory is empty, from Apple's `/etc/ssl/cert.pem`.
  `x509-certificate-directory`, `GUILE_TLS_CERTIFICATE_DIRECTORY` and
  `SSL_CERT_DIR` choose another directory, as in Guile.
- A refused certificate throws `tls-certificate-error`, as in Guile:
  `(host-mismatch #f SERVER (DETAIL))` or
  `(invalid-certificate #f SERVER (DETAIL))`. Guile has a GnuTLS object
  where the `#f` is, and more in its lists. Other failures throw
  `tls-error`, not `gnutls-error`.
- There is no `(gnutls)` module. Guile-GnuTLS is a C extension for
  libguile and cannot load here, so a program that imports `(gnutls)`
  itself does not run.
- The name must be among the certificate's alternative names; a common
  name alone does not count.
- A server's certificate cannot be an authority as well
  (`CaUsedAsEndEntity`), even when it is in the directory. `openssl req
  -x509` makes such ones: add `-addext basicConstraints=CA:FALSE
  -addext subjectAltName=DNS:localhost`.

`(teramim tls)` puts TLS on any port, and waits as that port does, so it
works in threads and fibers. `(tls-client-port PORT HOST AUTHORITIES)`
and `(tls-server-port PORT CERTIFICATES KEY)` do the handshake and return
the port of the decrypted data. `AUTHORITIES`, `CERTIFICATES` and `KEY`
are bytevectors in PEM; `#f` for `AUTHORITIES` accepts any certificate.
Closing the port closes `PORT` too.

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
  A `map` over one or two lists and the `vector-map` of `(rnrs base)`,
  `(scheme base)` and `(srfi srfi-43)` finish in parallel by themselves
  when they take long (about 0.3 ms or more) and the function is proven
  to have no effects: `(%pure? f)` tells. So does
  `(fold (lambda (x acc) (+ (price x) acc)) 0 l)` of SRFI 1: the calls
  that do not need `acc` run in parallel, the sum in order. The results
  and errors are those of the loop in order. Anything else runs in order,
  as in Guile. Libraries can do the same for loops of their own with
  `(teramim parallel)`.
  `RVM_NO_AUTOPAR=1` turns this off.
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
is plain Scheme that also runs on Guile (without the speed). Guile 3.0.9's
compiler can stop with a `match-error` at an index of a packed vector that
is known to be out of range; 3.0.12's does not.

```scheme
(use-modules (teramim spec))

(define/spec (clamp (x exact-integer?) (lo exact-integer?) (hi exact-integer?)) -> exact-integer?
  #:requires (<= lo hi)
  #:ensures (lambda (r) (<= lo r hi))
  (max lo (min x hi)))

(clamp 'a 0 3)       ; error: argument x is not exact-integer?: a
(check-spec clamp)   ; clamp: 100 inputs passed
```

`-> SPEC`, `#:requires` and `#:ensures` may be left out. `#:raises`
says how else a call may end, as a parser's does for a text it cannot
read: `#:raises 'parse-error` for a key, `#:raises parse-error?` for a
predicate of exceptions. `#:pure`, on its own, promises that a call has no effects
(see below). A docstring goes before or after these.

Arguments are written as for `lambda*`, each with its spec, and with a
default after that. One without a spec can be anything:

```scheme
(define/spec (pad (s string?) #:optional (width (between 0 80) 8) #:key (left boolean? #f)) -> string?
  "S with spaces up to WIDTH."
  ((if left string-pad string-pad-right) s width))

(define/spec (total (first number?) #:rest (more (list-of number?))) -> number?
  (apply + first more))

(define/spec element
  (case-lambda
    (((v vector?) (i exact-integer?)) (vector-ref v i))
    (((v vector?) (i exact-integer?) default) (if (< -1 i (vector-length v)) (vector-ref v i) default))))
```

An optional or keyword argument without a default is `#f` when it is not
given, as in `lambda*`, and `#f` then meets its spec.

| Spec | Meets it |
|---|---|
| a predicate | what it is true for |
| `(between LOW HIGH)` | an exact integer in the range |
| `(or SPEC ...)`, `(and SPEC ...)` | |
| `(one-of VALUE ...)` | one of the values (`eqv?`) |
| `(list-of SPEC)`, `(vector-of SPEC)` | a list or vector of such elements |
| `(pair-of SPEC SPEC)` | a pair of such a car and cdr |

`(define-spec percent (between 0 100))` names a spec; the name is also a
predicate. It may stand within its own lists, vectors and pairs, the
simplest alternative first:
`(define-spec tree (or exact-integer? (list-of tree)))`.

If a module of yours has its own `between`, import these under other names:
`(use-modules ((teramim spec) #:prefix spec:))`, then `spec:define/spec`
and `(spec:between 0 9)`.

**What a call checks**: the arguments, `#:requires` and the result, as
far as that takes constant time. What is in a list, vector or pair and
`#:ensures` are checked by the tests only. A check that fails throws
`spec-error`, or calls your procedure to raise an error of your own:

```scheme
(define (fail who message value) (raise-exception (make-date-error who message value)))
(define/spec (month-name (m (between 1 12))) -> string?
  #:error fail                       ; (fail 'month-name "argument m is not (between 1 12): ~S" 13)
  (vector-ref names (- m 1)))
``` A call within the function to
itself does not check its result.

**Tests.** `(check-spec NAME)` calls the function with generated inputs;
`(check-specs)` does so for every function with a spec, and
`(check-specs #:module '(my module))` for those of one module. All take
`#:count` (100) and `#:seed` (1; the same seed gives the same inputs) and
return `#t` if no promise was broken. A failing input is made as small as
it gets before it is shown:

```
mean: failed after 2 inputs, simplest one found:
  (mean #())
  it raised Throw to key `numerical-overflow' ...
```

A function with `#:pure` also fails its test if Teramim cannot prove that
it has no effects. The message names the calls that lead to the effect:

```
total: not proven pure: total calls note!, which sets a variable
```

`#:pure` checks what automatic parallelism needs: a long `map` of such a
function finishes on several cores. The proof is cautious: it cannot see
which procedure an argument will be, so a function that calls one is not
proven pure. On Guile nothing is checked.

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

## Remembering results

`memoize`, from `(teramim memoize)`, gives a procedure that remembers what
it returned and calls yours once for equal arguments:

```scheme
(use-modules (teramim memoize))
(define fib
  (memoize (lambda (n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))))
```

`define/memoize` defines such a procedure in one step. It is written like
`define*`, with a docstring and `#:optional`, `#:key` and rest parameters
if you want them:

```scheme
(define/memoize (fib n)
  "The Nth Fibonacci number."
  (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
```

That is only right if the call has no effect and the result depends on
nothing but the arguments. The first call warns if Teramim cannot prove
it, and names the reason:

```
;;; WARNING: memoize: not proven to return the same each time: total reads rate
```

- A warning does not mean that it is wrong: a table that is filled once
  and never changed again looks like one that changes.
- Numbers, strings, symbols, lists, vectors and the like are the same if
  `equal?` says so. A list you change after the call is another argument.
- With a record, a hash table or a port among the arguments, or data of
  more than 10,000 parts, your procedure is called each time.
- Arguments count as they are written: with an optional parameter `y` that
  defaults to 2, `(f 1)` and `(f 1 2)` are remembered apart.
- An error is not remembered.
- Equal calls return the same object: do not change it.
- Nothing is forgotten as long as the procedure is in use, so it can grow
  without limit.
- A remembered call takes about 0.1 µs. A procedure that is faster than
  that gets slower.

It is an ordinary module that also runs on Guile, without the warning.

## The prompt

`tera` without a file starts Guile's REPL, with Guile's commands
(`,help` lists them). On a terminal it also has:

- **Editing.** The arrow keys, Ctrl-R to search the history, and Tab to
  complete a name. Enter inside an unfinished expression starts a new
  line of it, and the up arrow brings the whole expression back. The
  history is in `~/.guile_history`, shared with Guile, or in the file
  that `GUILE_HISTORY` names. Ctrl-C drops what you typed.
- **Colors** for what you type and for results. Set `NO_COLOR` to turn
  them off.
- **Short results.** A list or a vector shows its first 50 elements and
  how many are left: `$1 = (0 1 2 ... 250 more)`. The value itself is
  whole, and `,pp $1` prints all of it. Input or output that is not a
  terminal is never cut or colored.

An error prints as an error report, with the line you typed or the line
of the file, and opens a new prompt inside the error. `,bt` and
`,locals` look around there, and `,q` leaves it. With `TERM=dumb`, as
inside Emacs, there is no line editing.

### Changing a program while it runs

The files of your program that a REPL loads, as modules or with `load`,
stay open to change. Library modules do not: they are compiled for speed.
`tera --debug` runs a program the same way.

**From a file.** Save it in your editor, and the definitions that differ
run again within a second, or before the next expression if that comes
first:

```
shop.scm: reloaded tax
```

Definitions that stayed the same do not run, so data that the program
changed stays: `(define orders '())` does not empty the list. Functions
that use a changed macro of the same file run again with it. Expressions
that define nothing do not run, and the REPL says so; neither does a
definition that you delete go away. A file that does not read changes
nothing until it does. Each error prints as an error report.
`,option reload off` stops this, and `,reload` then does it once. A file
that defines several modules, or one that the program reads by itself,
does not reload.

**At the prompt.** Go to the module with `,m (shop)` and type the new
definition. All callers use it. `,changes` lists what the files do not
have yet, with who typed it, and `,save` writes it to them:

```
scheme@(shop)> ,save
  1  tax  replaces shop.scm:3  (terminal, 14:06)
  2  discount  new, for shop.scm  (claude, 14:07)
Save which? (numbers, or all; Enter: none) 1
shop.scm:3: replaced tax
```

A definition goes in the place of the old one, as you typed it. The rest
of the file stays as it is, comments too. A new one goes to the end of its
module's file, or to a file you name. A definition that you change in the
file replaces the one you typed. `,save tax` and `,save all` ask nothing.

**In an error.** The program is stopped where it failed, with the
arguments of each function that has not returned. Fix the function, in
the file or at the prompt, and go on:

- `,retry` makes the failed call again, with the same arguments, and the
  program goes on from there. `,up` and `,down` select another call, or
  name it: `,retry price`. What the call had done before the error is
  done twice.
- `,return EXP` goes on as if the call had returned that value.

**What it costs.** Code compiled this way ran 7% slower over 17
benchmarks, and up to 27% slower for functions that do little but call
themselves, because calls cannot be compiled into their callers. `tera
FILE` without `--debug` compiles as always.

## In an editor

`tera-repl lsp` is a language server: any editor that speaks LSP can
start it. It shows what is wrong as you type (parentheses, syntax, names
that nothing defines, wrong numbers of arguments), completes names, shows
documentation and goes to definitions. It checks a file without running
it; only the file's macros run.

It also offers three code actions. "Run this form" runs the top-level
form at the cursor and shows its value or its error. "Run the file" does
that for the file, saved or not. "Stop what runs" interrupts either.

When a REPL runs in the project's directory, the editor works in that
program: `(tax 3)` run from the editor uses the data and definitions of
your prompt, and an error there is in `tera-repl errors`. Without one, the
server runs the code itself. Tried with Neovim 0.9, Emacs 29 and
VS Code 1.151:

```lua
-- Neovim, init.lua
vim.api.nvim_create_autocmd('FileType', { pattern = 'scheme', callback = function()
  vim.lsp.start({ name = 'tera', cmd = { 'tera-repl', 'lsp' }, root_dir = vim.fn.getcwd() })
end })
```

```lisp
;; Emacs, then M-x eglot
(with-eval-after-load 'eglot
  (add-to-list 'eglot-server-programs '(scheme-mode . ("tera-repl" "lsp"))))
```

VS Code needs the extension that comes with each release:

```console
$ code --install-extension teramim-vscode.vsix
```

There, Ctrl+Enter (Cmd+Enter on macOS) runs the form at the cursor, and
"Teramim: Run the file" is in the command palette. The setting
`teramim.command` names `tera-repl` when it is not on `PATH`.

`tera-repl check FILE` prints the same problems in a terminal; it needs a
running REPL.

## Operating the REPL from other programs

Every REPL started by `tera` accepts connections from other programs of
the same user. They share its definitions and data, and can work while
your prompt is busy. What they run shows above the line you are typing,
after the client's name.

`tera-repl` does one thing in the running REPL and exits:

```console
$ tera-repl eval '(price 4)'
$ tera-repl errors
$ tera-repl frames e1
$ tera-repl eval --in e1 --frame 0 '(* x 10)'
$ tera-repl eval --module '(shop)' '(define (tax n) (/ n 10))'
$ tera-repl retry e1
$ tera-repl changes
$ tera-repl save tax
$ tera-repl load shop.scm
$ tera-repl interrupt
```

`tera-repl help` lists the commands. For programs:

- `--json` gives one line of JSON, with values, output and error apart.
- `--as NAME` picks the session. Each has its own current module, and
  keeps it between commands.
- An error of running code stays open under a name (`e1`), with its
  frames and their variables, until `drop`, or until its session has ten
  newer ones. The errors open at your prompt are in the same list.
  Arguments are always there; other variables only when the code still
  needed them.
- `retry E1` and `return E1 CODE` go on with the program of an error, as
  `,retry` and `,return` do. `--frame` picks the call, by its number or
  the name of its function.
- `changes`, `save NAME...` and `reload` do what the commands of the
  prompt do, and ask nothing. `save` needs `--to FILE` for a definition
  whose module has no file. What reloaded since the last command prints
  before the next one's result, on the error output.
- Values are cut as at the prompt. Each has a name (`$3`) that later
  code can use; `--full` prints all of it.
- `eval` and `load` stop after 30 seconds; `--timeout SECONDS` changes
  that. Code that reads input finds its end.
- The exit status is 0, 1 when the code failed, 2 when the command could
  not run, 3 when it took too long.

`tera-repl serve` is a REPL without a terminal. With several REPLs
running, `tera-repl` takes the one started in the current directory, or
the one that `--repl PID` names.

**Who can connect.** Running code in a REPL is doing anything your user
can do. The connection is a socket file, `PID.sock`, in
`$XDG_RUNTIME_DIR/tera-repl` or `~/.cache/tera-repl`, a directory only
you can enter. `tera-repl port` also opens a port on 127.0.0.1 and writes its
number to `.nrepl-port`, for clients that need one. Every user of the
machine can connect to that port, until the REPL ends.

**The protocol** is [nREPL](https://nrepl.org)'s: bencode messages with
`clone`, `close`, `describe`, `eval`, `load-file`, `interrupt`, `stdin`,
`completions`, `lookup` and `ls-sessions`. Teramim adds to it:

| Operation | Fields | Answer |
|---|---|---|
| `clone` | `name` | the session of that name, new if there is none |
| `eval` | `cut` = 1 | the value cut; `name` has its name |
| `eval` | `error`, `frame` | the code runs with the variables of that frame; `frame` is a number or a name |
| `eval`, when the code fails | | `error`: `name`, `key`, `message`, `at`, `report` |
| `tera/status` | | `pid`, `cwd`, `sessions`, `errors` |
| `tera/error` | `error` | `error`, as above |
| `tera/frames` | `error` | `frames`: `index`, `name`, `file`, `line`, `column`, `variables` |
| `tera/drop` | `error` | closes the error |
| `tera/retry` | `error`, `frame` | as `eval`, with the values of the program |
| `tera/return` | `error`, `frame`, `code` | the same |
| `tera/changes` | | `changes`: `name`, `ns`, `session`, `time`, `code`, `file`, `line` |
| `tera/save` | `names`, `file` | `lines`: what it wrote |
| `tera/reload` | | `lines`: what it did |
| `tera/check` | `code`, `file-path` | `problems`: `severity`, `message`, `line`, `column` |
| `tera/port` | `port` (0: any) | `port` |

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
| `RVM_NO_AUTOPAR` | unset | Set: `map`, `fold`, `vector-map` and the like never run in parallel by themselves. |
| `RVM_STACK_WORDS` | | Size of the VM stack, in words. |
| `RVM_GC_TRACE` | unset | Set: one line per collection on stderr. |
| `RVM_GC_STATS` | unset | Set: collector and JIT totals at exit. |

The other `RVM_` variables in the source are for tests and debugging of
tera itself.

## Compiled files

`compile #:to 'bytecode` and `compile-file` make Teramim's own form, and
`load-thunk-from-memory`, `load-thunk-from-file` and `load-compiled` run
it. The first line names the version; another version refuses the file.
Guile's `.go` files are refused too, and `.go` files on the load path are
not looked for: the code cache does that job. With a target named
(`with-target`), `compile` still makes Guile's ELF for that machine.

## Emacs

[Geiser](https://www.nongnu.org/geiser/) works as it is, with
geiser-guile told which program to run:

```elisp
(setq geiser-guile-binary "tera")
```

Evaluating, compiling and loading a buffer, completion, documentation,
jumping to a definition, and callers and callees (which Guile leaves
empty, G53) all work. `tests/geiser/run.sh` checks them in a batch Emacs.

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
