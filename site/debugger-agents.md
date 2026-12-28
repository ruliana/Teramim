# The debugger, for agents

`tera --batch` runs a Scheme program with breakpoints from the command line. It never waits for input. Use it instead of adding `display` calls: there is no edit to make and none to undo, and you can ask several questions in one run.

It is part of [Teramim](https://ruliana.github.io/Teramim/), which runs Guile 3.0.12 programs, since version 1.1.6. `tera --help` has the short version.

## Which command

| You want to know | Do |
|---|---|
| the values at a line, each time | `tera --batch --break 'FILE:LINE log: n={n} sum={(+ n m)}' FILE` |
| the first time that something is wrong | `tera --batch --break 'FILE:LINE if: (not x)' FILE` |
| where an error comes from, also a caught one | `tera --batch --catch KEY FILE` |
| what a function got | `tera --batch --break 'price log: {item}' FILE` |
| what a function returned | `tera --batch --break 'price do: finish' FILE` |
| how it got to a line | `tera --batch --break 'FILE:LINE' FILE` |
| what happens line by line | `tera --batch --break 'price pre: next ;; next ;; locals' FILE` |
| whether another value would fix it | `tera --batch --break 'tax do: (set! rate 2)' FILE` |

An error that nobody catches needs no debugger at first: plain `tera FILE` already shows the calls, the source, the likely cause and the values. Run `tera check FILE` before that; it finds unknown names and wrong numbers of arguments without running anything.

## The form

```text
tera --batch  (--break | --catch) 'WHERE [if: EXPR] [log: TEXT | do: COMMANDS | pre: COMMANDS]'  [-L DIR]  FILE [ARGUMENT...]
```

- WHERE is `FILE:LINE` or the name of a function. After `--catch` it is the key of an error (`wrong-type-arg`), its type (`&message`) or `all`.
- `if:` comes before the action.
- `log:` prints one line and goes on. `do:` runs commands and goes on. `pre:` runs commands and ends the program. With no action it shows the calls, the source and the variables, and ends the program.
- Give `--break` and `--catch` as often as you like, all of them before the program's name. What comes after the name belongs to the program.
- Commands are separated by ` ;; `, with the spaces. Each is an expression, or one of `locals`, `bt`, `up`, `down`, `step` (into calls), `next` (over calls) and `finish` (until the function returns; shows the value).

## Rules

1. **Put the whole breakpoint in single quotes.** The shell must not touch `{`, `(`, `&` or `>`. For a quoted symbol inside, use double quotes outside: `--break "line-total if: (eq? item 'cake)"`.
2. **Prefer `log:` for anything that runs often.** `do:` prints the calls and the source at every stop, which fills your context. `log:` prints one line.
3. **Add `if:` before you add `log:` to a hot loop.** One line for each of 20,000 turns helps nobody.
4. **Read the end of the error output.** A breakpoint that never stopped is named there, with the reason. No output from the debugger is never a silent answer.
5. **Look at the exit status with care.** It is the program's own. It is 0 when the debugger ended the program, although the rest did not run, and 1 when a breakpoint could not be set.
6. **The debugger writes to the error output**, the program to the standard output. With `2>&1` into a pipe, their order can be wrong. Keep them apart: `2>debug.txt`.
7. **A line is where a value is used, not where it is made.** At `(let ((each (price item)))` on line 9, `each` has no value yet. Stop at line 10.

## Example

`shop.scm` prints 10 and then fails, because the second cart has something that the shop does not sell.

```scheme
(define (line-total item count)        ; line 8
  (let ((each (price item)))           ; line 9
    (* count each)))                   ; line 10
```

One run shows every call:

```console
$ tera --batch --break 'shop.scm:10 log: {item}: {count} x {each}' shop.scm
[shop.scm:10] tea: 2 x 3
[shop.scm:10] cake: 1 x 4
[shop.scm:10] tea: 1 x 3
[shop.scm:10] scone: 2 x #f
```

One run shows the bad call, and how the program got there:

```console
$ tera --batch --break 'shop.scm:10 if: (not each)' shop.scm
called from (outermost first):
  shop.scm:19:10
      (total '((tea . 1) (scone . 2)))
  (library code: fold)
  shop.scm:14:18
      (line-total (car line) (cdr line))
...
> locals
  item = scone
  count = 2
  each = #f
stopped here: the rest of the program did not run
```

## Recipes

```sh
# Several questions in one run
tera --batch --break 'price log: price of {item}' --break 'total log: cart {cart}' shop.scm

# Look around from the caller: up goes to the function that called this one
tera --batch --break 'line-total if: (> count 1) pre: up ;; locals ;; bt' shop.scm

# An error that a handler swallows
tera --batch --catch all shop.scm
tera --batch --catch '&message log: {(exception-kind exception)}' shop.scm

# A module on a load path; a line of that module
tera --batch --break 'lib/shop/tax.scm:4 log: {n}/{rate}' -L lib uses.scm

# No file: an expression
tera --batch --break 'tax log: {n}' -L lib -c '(use-modules (shop tax)) (tax 7)'

# Which thread does what
tera --batch --break 'work log: {n} in {(current-thread)}' race.scm

# SRFI 64 tests: run the file with tera, as `tera test` takes no breakpoints
tera --batch --break 'price log: {item}' shop-test.scm
```

- Try a fix without an edit: `do: (set! rate 2)` changes a variable of the module, and the program goes on with it. `set!` on a variable of the function changes only the debugger's copy.
- With `--catch`, the variable `exception` is the error. An error that passes through handlers can be raised again on its way, and is then logged more than once.
- A breakpoint on the name of a function stops at its entry, where the arguments have their values.

## Messages and what to do

| It says | Do |
|---|---|
| `never reached` | the line or function is right, but the program did not go there: put one further out |
| `never stopped: its condition was always false` | print the value with `log:` instead of `if:` |
| `never stopped, its condition failed: ...` | the expression itself is wrong, often a name |
| `never set: the program loaded no function of that name` | wrong name, or a function of the library: use a line of your own file that calls it |
| `never set: the program did not load that file ...` | wrong file, no code from that line on, or a file that defines several modules |
| `no code on that line, stopping at line N` | nothing: it took the next line with code |
| `<error: ... has no value here>` | the variable is not set yet, or nothing uses it any more: take another line, or the argument it came from |
| `a line is needed: FILE:LINE` | add the line |

In version 1.1.6 a `let` variable that holds what a call returned is shown as `tmp`, and its own name has no value. Use `locals` there.

## When to use something else

- **You want to try many things on the same data.** Keep a REPL: `tera-repl serve`, then `tera-repl eval`, `frames`, `retry`. See [docs/agents.md](https://github.com/ruliana/teramim/blob/main/docs/agents.md).
- **The program takes long.** It is interpreted while there are breakpoints: 5 times slower by geometric mean over 22 benchmarks, 1.3 to 40 times for single ones, bare loops being the worst. Each stop adds about 0.1 ms, also when its `if:` is false. Use smaller input, and set your time limit for it.
- **The failure comes and goes.** Log it with `if:`, and compare a run that fails with one that does not. If Teramim itself crashes, that is a case for [the lab](https://ruliana.github.io/Teramim/lab-agents.html).
