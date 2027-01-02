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
- A script can come from a pipe: `tera -s /dev/stdin`, `tera <(...)`. It
  is copied into the code cache and compiled there, and error reports
  name that copy.

## What is left out

Guile's own test-suite passes except for 148 result lines, all in these
groups (`tests/guile-suite/known-differences.txt` lists every line):

| Group | Lines | What it means for a program |
|---|---|---|
| Guile bytecode and ELF | 44 | Files Guile compiled and the output of `(system vm assembler)` do not run. What tera compiles has its own form (see "Compiled files"). |
| Guile object layout | 89 | Code that looks inside libguile's objects sees nothing: `scm->object` of `(system base types)` raises an error; `%string-dump` and stringbuf sharing show nothing of libguile's. |
| C API and C extensions | 5 | No libguile: extensions written in C against `libguile.h` do not load. `(system foreign)` works: `dynamic-link`, `pointer->procedure`, callbacks, structs. |
| Guile bugs fixed here | 8 | Tests that expect the bug. |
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
- **Missing modules.** The import, and the module with a name like it, or
  the directory to give to `-L` when the file is near the program.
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
- **Deadlocks.** Threads that wait for each other's mutexes hang in Guile.
  Here the last of them gets an error, `deadlock: threads wait for each
  other's mutexes`, with the key and the arguments of Guile's `mutex already
  locked by thread`. A wait with a time limit never raises it. Not found: a
  circle with a condition variable, a join or a mutex that any thread may
  unlock in it.
- **Modules and threads.** Threads load different modules at the same time;
  Guile loads one after the other. When threads load modules that import
  each other, the code in the bodies of these modules can find names of the other
  that are not there yet, as in one thread. Once the import returns, both
  modules are whole.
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

**What it costs.** Code compiled this way ran 20% slower over 17
benchmarks, because calls cannot be compiled into their callers: 11 of
them within 15%, those that do little but call functions or read vectors
20% to 40%, and a loop of plain arithmetic four times. `tera
FILE` without `--debug` compiles as always.

## Debugging without a prompt

`tera --batch` runs a program with breakpoints from the command line and
never waits for input: for scripts, CI and coding agents. There is no need
to add prints to the program. `tera --help` has the short version.

```console
$ tera --batch --break 'shop.scm:12 log: n={n} total={(+ n tax)}' shop.scm
[shop.scm:12] n=3 total=8
[shop.scm:12] n=4 total=9
```

- `--break WHERE` stops at `FILE:LINE`, or where the program calls a
  function: `--break price`. A line without code means the next one that
  has some.
- `--catch KEY` stops where an error is raised, also one that the program
  catches. KEY is the key (`wrong-type-arg`), the type (`&message`) or
  `all`.

Both can be given several times, before the program's name. After the
place comes what to do there:

| | |
|---|---|
| nothing | shows the calls, the lines around and the variables, and ends the program |
| `if: EXPR` | stops only when EXPR is true; goes before the others |
| `log: TEXT` | prints TEXT, with the value of each `{EXPR}`, and goes on |
| `do: COMMANDS` | runs the commands and goes on |
| `pre: COMMANDS` | runs the commands and ends the program |

Commands are separated by ` ;; `. Each is an expression, or one of:
`locals`, `bt` (the calls), `up` and `down` (to another call), `step` (to
the next line that runs), `next` (the same, but not into calls) and
`finish` (until the function returns; shows the value).

```console
$ tera --batch --break 'price if: (> n 100) pre: locals ;; next ;; (* 2 n)' shop.scm
$ tera --batch --catch wrong-type-arg shop.scm
$ tera --batch --break shop.scm:12 -L . -c '(use-modules (shop)) (price 3)'
```

- Expressions see the variables of the function and the names of its
  module, and can change those. With `--catch`, `exception` is the error.
  A variable that the rest of the function does not need may have no value
  any more; arguments always have one.
- The debugger prints to the error output; the program's own output and
  input stay as they are.
- The exit status is the program's. It is 0 when the debugger ended the
  program, which it says in its last line, and 1 when a breakpoint could
  not be set. A breakpoint that nothing reached is reported at the end.
- Breakpoints work in every thread, future and fiber. Steps follow the
  thread that stopped. Loops do not divide themselves over the processors
  while there are breakpoints, so the lines come in order.
- Only the program's own files can have breakpoints, not Guile's library,
  nor a file that defines several modules.
- The program runs interpreted: 5 times slower by geometric mean over
  `bench/apps`, up to 40 times for a bare loop. Each stop costs about
  0.1 ms, also when its `if:` is false.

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

`tera check FILE` prints the same problems in a terminal (next section).

## Checking, testing and looking up

Three commands that need no REPL. Each takes `-L DIR`; `check` and `doc`
take `--json`. A program in the current directory named `check`, `test` or
`doc` runs instead, as in Guile.

- `tera check FILE...` prints `FILE:LINE:COLUMN: error: ...` for what is
  wrong, without running the files; only their macros run. It finds every
  syntax error, names that nothing defines and wrong numbers of arguments.
  A paren that is missing hides the rest of its file. The exit status is 1
  with an error; warnings alone leave it 0.
- `tera test FILE...` runs SRFI 64 tests, each file in a process of its
  own, and prints the failures and one line for each file. The exit status
  is 1 when a test fails, an error ends a file, or a file has no test.
  (`tera FILE` exits with 0 when tests fail, as `guile` does.)
- `tera bundle FILE` makes one file that runs without Teramim
  ([Bundles](#bundles)).
- `tera doc NAME` prints what a name is and its documentation, and the
  module to import when it needs one. The exit status is 2 when no
  installed module has the name.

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
- The exit status is 0, 1 when the code failed or `check` found an error
  (warnings alone leave it 0), 2 when the command could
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
| `RVM_CACHE_LIMIT` | 4096 | Size limit of the cache, MiB. |
| `RVM_WORKERS` | cores minus one | Worker threads for futures and forks; 0 is the sequential runtime. |
| `RVM_GC_THREADS` | cores | Threads that mark in a collection; 1 uses less processor time on programs that collect a lot. |
| `RVM_HEAP_FACTOR` | 4.0 | How far the heap may grow before the next collection, as a multiple of what is live (at least 1.1); with more than 128 MiB live, at most 3. Lower: less memory, more collections. |
| `RVM_JIT` | on | `0` runs everything in the interpreter (slower, less memory). |
| `RVM_OPT_LEVEL` | 3 | Guile compiler optimization level (2 is Guile's own default). |
| `RVM_NO_AUTOPAR` | unset | Set: `map`, `fold`, `vector-map` and the like never run in parallel by themselves. |
| `RVM_STACK_WORDS` | | Size of the VM stack, in words. |
| `RVM_COST` | unset | A file that gets, when the program ends, what it cost: processor time by place, memory by who made it, each collection. `./lab cost` ([lab.md](lab.md)) makes a page of it. |

The other `RVM_` variables in the source are for tests and debugging of
tera itself.

## Compiled files

`compile #:to 'bytecode` and `compile-file` make Teramim's own form, and
`load-thunk-from-memory`, `load-thunk-from-file` and `load-compiled` run
it. The first line names the format and the release: a release runs what
it and earlier ones made, while the format is the same. Guile's `.go`
files are refused. With a target named (`with-target`), `compile` still
makes Guile's ELF for that machine.

### Libraries that ship compiled code

A program's first run compiles the libraries it imports, and the code
cache keeps the result. A library that ships its code spares its users
that: the first run of the core of Goblins (30 files) takes 1.2 s instead
of 12.

    mkdir -p ccache
    tera-guild compile -L src -o ccache $(find src -name '*.scm')

writes `ccache/NAME.go` for each module, under the name it has on the load
path. With one source file `-o` can name the file, as `guild compile` of
Guile does, so the build files of a library work with `GUILD=tera-guild`.
`-O LEVEL` works; `-W` and `--target` are taken, but there are no
warnings, and one file serves every machine `tera` runs on.

The files are found where Guile finds its own: in the directories of
`%load-compiled-path`, which are those of `-C DIR` and
`GUILE_LOAD_COMPILED_PATH` and `PREFIX/lib/guile/3.0/site-ccache`.
Guile's files have the same names, so do not install a library for both
into one directory: each would ignore the other's files and compile.

Shipped code is used when it was made from the source file that is there
and from the same versions of the modules that one imports (of other
libraries too, because macros and small procedures of theirs are copied
into the code). What counts is the content of the files, not their time or
their place. Otherwise the source is compiled as if nothing had been
shipped; `RVM_TIME=1` says why, in a line `[shipped]`. At a REPL too: a
module that came compiled behaves as Teramim's own do, and its other
procedures may not see a definition replaced at the prompt. The source
must be installed too. What `compile-file` writes does not say what it was made
from, so only `load-compiled` takes that.

## Bundles

`tera bundle` makes one file of a program, which runs on a machine without
Teramim:

    tera bundle -L src -o shop src/shop.scm
    scp shop server: && ssh server ./shop

The file holds the program, the modules it uses with their compiled code, and
the parts of Teramim they need; not the compiler, unless the program uses it.
A small program takes 9 MB, one with Fibers and a web server 11 MB, one with
the compiler 15 MB. The first run unpacks it into `~/.cache/tera-bundles`
(`$XDG_CACHE_HOME`; without a home directory, a directory of the user's own
under `$TMPDIR` or `/tmp`), which takes about 0.2 s and 30 MB. Later runs
start as fast as `tera shop.scm`.

- `-e FUNCTION` calls a function with the command line, as `tera -e` does. A
  `-e` in the `#!` lines of the program counts too.
- `-a PATH` takes a file or a directory that the program reads. It keeps its
  place next to the program, so `(dirname (current-filename))` leads there.
- `-m '(my module)'` takes a module that nothing names in the files. Which
  modules a program uses is found by reading its files, not by running it: a
  name that it puts together while it runs is not seen.

All arguments of the bundle are the program's, and `(car (command-line))` is
the name it was started by. `GUILE_LOAD_PATH`, `GUILE_AUTO_COMPILE` and the
cache settings do not concern it. `eval` works, and `load` of a file that is
not in the bundle: the evaluator runs it, slower than compiled code.

- A bundle runs on the system and the processor it was made on: Linux with
  glibc 2.35 or later (not musl, so not Alpine), or macOS 15. It needs `sh`,
  `tar` and `gzip`.
- C libraries that the program opens with the FFI are not in it.
- The source of the program is in it, for error reports to show.
- A macro that puts a directory of your machine into the code gets a warning:
  the directory will not be there.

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
When that directory cannot take the 100 MB a first run writes (a
read-only or full disk, no home directory), a directory of the user's
own under `$TMPDIR` or `/tmp` serves instead, and the first run says so.

- `tera --cache show` lists it, `tera --cache clear` empties it,
  `tera --cache trim` applies the limit.
- Every cache file ends with a checksum. A damaged file (bad disk, cut
  write, edit) is found when it is read, and rebuilt; the program runs
  as if the entry had not been there. `tera --cache verify` checks every
  file and removes the damaged ones.

## When the system has no more

- **Memory.** The heap grows to at most three quarters of the memory of
  the machine or the container (plus swap). A program whose live data is
  past that gets `out-of-memory`, which it can catch; Guile grows until
  the system ends it.
- **Address space.** Under `ulimit -v`, the heap takes an eighth to a
  quarter of the limit, and each stack a sixteenth where that is less than
  usual: a program recurses less deep and starts fewer threads. 1 GB is
  enough to start and compile a program.
- **Stack.** A recursion about 22 million calls deep raises
  `stack-overflow`, having used up to 1.8 GB (Guile goes on until the
  memory is gone). With less than 8 GB of memory the limit is lower, in
  proportion, down to 5 million calls and 450 MB. The memory goes back at
  the first collection a second or more after the recursion.
- **Threads.** `call-with-new-thread` raises `system-error` (`EAGAIN`)
  when the system refuses a thread, or at an eighth of
  `/proc/sys/vm/max_map_count` (8,191 with Linux's default). Futures,
  `par-map` and the collector go on with the threads there are.
- **Files.** `open-file` with no descriptor left collects first, which
  closes the ports nothing refers to.
- **Disk.** Output that cannot be written when the program ends gives a
  message and exit status 1; Guile's status is 0.

## Memory that is never returned

Two kinds of memory are kept until the process ends. A program that
runs for days and keeps creating them grows.

| What | Size | Guile |
|---|---|---|
| Code made at run time (`compile`, `eval` of a new form, `load`) | about 4 KiB for a small `lambda` through `compile` | kept too; Guile 3.0.9 aborts with "Too many root sets" within 8,000 `compile` calls |
| A thread that ended | about 160 bytes (its interrupt record) | collected |

The thread object itself, its result and its heap are collected.
`tests/soak/soak.scm` checks that everything else stays flat.
