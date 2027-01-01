# Teramim for coding agents

`tera` runs Guile 3.0.12 programs. Nothing here waits for input, and every
command has an exit status: 0, 1 when the code is wrong, 2 when the command
could not run. The full manual is [manual.md](manual.md).

## The loop

```sh
tera check shop.scm              # every syntax error, unknown name, wrong argument count
tera shop.scm                    # run it; an error shows the source and the likely cause
tera test shop-test.scm          # SRFI 64: prints the failures, exits with 1
tera bundle shop.scm             # one file, `shop`, that runs without tera
tera doc fold                    # what it is, and the module to import
tera -c '(display (+ 1 2))'      # one expression; prints only what the code prints
tera -s /dev/stdin <<'EOF'       # a program without a file
(display "hello\n")
EOF
```

- `tera FILE` stops at the first error. Run `tera check` first.
- Use `tera test`, not `tera`, for tests: a file with failed tests exits
  with 0 under `tera`, as under `guile`.
- Modules of a project are found with `-L DIR`: `(shop cart)` is
  `DIR/shop/cart.scm`. `check`, `test` and `doc` take `-L` after their name.
- `--json` makes `check` and `doc` print one line of JSON.
- Do not start `tera` without a file: it is a prompt.

## Debugging

Do not add prints to see values while a program runs. Breakpoints on the
command line print to the error output, and leave the program's own output,
input and exit status alone:

```sh
tera --batch --break 'shop.scm:12 log: n={n} total={(+ n tax)}' shop.scm
tera --batch --break 'price if: (> n 100)' shop.scm     # calls, source, variables; then ends
tera --batch --break 'price pre: locals ;; next ;; (* 2 n)' shop.scm
tera --batch --catch wrong-type-arg shop.scm            # also an error that the program catches
```

- A place is `FILE:LINE` or the name of a function of the program.
- `log:` and `do: COMMANDS` go on; `pre: COMMANDS`, or nothing, ends the
  program with 0.
- A breakpoint that cannot be set exits with 1; one that nothing reached is
  named at the end.

All of it: [Debugging without a prompt](manual.md#debugging-without-a-prompt).
Recipes, and what each message means:
[The debugger, for agents](https://ruliana.github.io/Teramim/debugger-agents.md).

## A program that stays

To keep data between steps, or to look into an error, use a REPL in the
background and one command for each step:

```sh
tera-repl serve &                # says where it listens
tera-repl load shop.scm
tera-repl eval '(total cart)'    # definitions and data stay
tera-repl frames e1              # an error stays open: its calls and their variables
tera-repl eval --in e1 '(* n 2)' # with the variables of the place of the error
tera-repl retry e1               # after a fix, make the failed call again
```

- `eval` and `load` stop after 30 seconds; `--timeout SECONDS` changes it.
- `retry` calls the function that failed. When the old version of what you
  fixed was already passed along, as in `(map tax l)`, go further out:
  `tera-repl retry e1 --frame total`.
- Long values are cut; `--full` prints them whole.
- A saved file reloads by itself within a second. Before a `retry` right
  after an edit, run `tera-repl reload`. `--json` works with every command.

Recipes, and what each message means:
[The REPL, for agents](https://ruliana.github.io/Teramim/repl-agents.md).

## Writing the code

- Import what is not in the core: `tera doc NAME` gives the line. Common
  ones: `(srfi srfi-1)` lists, `(ice-9 match)` patterns, `(ice-9 format)`
  the full `format`, `(srfi srfi-64)` tests, `(ice-9 textual-ports)` whole
  files as strings.
- Do not match on the text of an error message; use its key.
- Indent as you mean it. When a paren is missing, the report finds the
  place from the indentation.
