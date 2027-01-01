# The REPL, for agents

`tera-repl` works in a Scheme program that stays open. Each command does one thing, answers and ends, and never waits for input. Definitions, data and errors stay between commands. Use it when the program takes long to load its data, or when you want to fix an error and go on from there.

It is part of [Teramim](https://ruliana.github.io/Teramim/), which runs Guile 3.0.12 programs. This page is about version 1.1.8. `tera-repl help` has the list of commands.

## Start

```sh
tera-repl status                 # exit status 2: no REPL is running
tera-repl serve &                # start one; it stays until you end the process
tera-repl load shop.scm
tera-repl eval "(total '((tea . 2) (cake . 1)))"
```

Start it in the directory of the project, and run the commands there. If the user has a `tera` prompt open in that directory, the commands go to that REPL, and the user sees what you run. Use `--as NAME` there, so that the user knows who it is.

## Which command

| You want to | Do |
|---|---|
| run code | `tera-repl eval CODE` |
| run longer code | `tera-repl eval - < part.scm` |
| run a file | `tera-repl load FILE` |
| see the variables where an error happened | `tera-repl frames e1` |
| run code with those variables | `tera-repl eval --in e1 '(price item)'` |
| do that in a caller | `tera-repl eval --in e1 --frame 1 'line'` |
| make the failed call again after a fix | `tera-repl retry e1` |
| go on as if the failed call had returned a value | `tera-repl return e1 0` |
| take the changes of a file you edited | `tera-repl reload` |
| see what you defined that is in no file | `tera-repl changes` |
| write that to the file | `tera-repl save price` |
| see errors, also those of the user's prompt | `tera-repl errors` |
| find a name, or the module to import it from | `tera-repl complete string-j`, `tera-repl doc fold` |
| find mistakes without running anything | `tera-repl check FILE` |
| stop what you started | `tera-repl interrupt` |

## Rules

1. **After you edit a file, run `tera-repl reload` and then `retry`.** Files reload by themselves within a second, but a `retry` right after the edit can still run the old code.
2. **Put the code in single quotes.** Code with a quote of its own goes in double quotes, `"(total '((tea . 1)))"`, or comes from the standard input with `eval -`.
3. **Read the name of the error.** The first is `e1`. A `retry` that fails again closes that error and opens a new one, with a new name.
4. **`retry` repeats the whole call.** What it had written or counted before the error happens twice. To start further out, name a frame: `tera-repl retry e1 --frame 1`.
5. **Look at the exit status.** It is 0 when it worked, 1 when the code failed or `check` found an error, 2 when the command could not run, 3 when it took too long.
6. **Code that runs over 30 seconds is stopped.** Give it more with `--timeout SECONDS`.
7. **Save what you want to keep.** What you define with `eval` is only in memory. `tera-repl changes` must be empty when you are done.
8. **End the REPL that you started, and no other.**

## Example

`shop.scm` has no price for a scone.

```scheme
(define prices '((tea . 3) (cake . 4)))  ; line 4
(define (price item)                     ; line 5
  (assq-ref prices item))                ; line 6
```

The call fails, and the error stays open:

```console
$ tera-repl eval "(total '((tea . 1) (scone . 2)))"
called from (outermost first):
  shop.scm:14:18
      (line-total (car line) (cdr line))

error: `*` needs a number as argument 2, but got #f
 --> shop.scm:10:5, in `line-total`

10 |     (* count each)))
   |              ^^^^ this is #f

likely cause: a lookup that found nothing. In this file, `assq-ref` (line 6) can return #f.
note: `count` is 2
note: `each` is #f

This error is e1: `tera-repl frames e1' looks into it.
```

Ask there, edit the file, and go on:

```console
$ tera-repl eval --in e1 'item'
$1 = scone
$ sed -i 's/(assq-ref prices item))/(or (assq-ref prices item) 0))/' shop.scm
$ tera-repl reload
shop.scm: reloaded price
$ tera-repl retry e1
$2 = 3
```

`tera-repl` prints whole paths; they are short here.

## As data

`--json` works with every command and gives one line. Values, printed text and the error are apart:

```console
$ tera-repl eval --json '(begin (display "hi") 42)'
{"values":[{"name":"$10","value":"42"}],"out":"hi","err":"","status":"done"}
```

When the code fails, `status` is `"error"`, and `error` has `name`, `key`, `message`, `at` and `report`. Every value has a name such as `$10`, which later code can use. Long values are cut; `--full` prints them whole.

## Messages and what to do

| It says | Do |
|---|---|
| `no REPL is running` | `tera-repl serve &` |
| `several REPLs are running, choose one with --repl` | give `--repl PID` with a number from the list, or go to its directory |
| `interrupted after 30 s` | look for an endless loop, or give `--timeout` |
| `no such open error` | `tera-repl errors` lists them; a session keeps its ten newest |
| `no frame is a call of ...` | that function ended with a call and is gone: take a number from `frames` |
| `FILE: not reloaded` | the file has a syntax error, shown above it; the old code still runs |
| `possibly unbound variable` | a typo, or a name that you define later |

## When to use something else

- **The program is short and has no data to load.** Run `tera FILE`. Starting `tera-repl` takes about 50 ms for each command, more than a small program takes as a whole.
- **You want values at a line, and nothing fails there.** Use [the debugger](https://ruliana.github.io/Teramim/debugger-agents.md): the REPL has no breakpoints.
- **You want tests.** `tera test FILE` starts fresh each time, so nothing you typed earlier can hide a mistake.
- **You measure speed.** Code loaded in a REPL is slower, because its functions can be replaced. Use `tera FILE`.
