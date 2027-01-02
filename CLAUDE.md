# Working on Teramim (agents)

Read docs/principles.md and docs/architecture.md first. For speed or memory
also docs/speed-and-memory.md: the way there, what a change may cost, and what
was tried and dropped.

## Builds

`./lab build` prints the directory of a complete build of the working tree
(docs/lab.md): installed, with a code cache of its own, without Guile.
After a change in `runtime/kernel.scm` it takes seconds, not a bootstrap.
`./lab build 1.1.3`, `pr/212` or a commit is that build. Test scripts take
it from `TERA` (and `RVM`): `export TERA=$(./lab build)/bin/tera RVM=$TERA`.
Any number of builds and runs can go at the same time.

## Debugging

A failure that comes and goes, a crash, or a wrong value: start with
`./lab hunt PROGRAM`. It finds a schedule that fails every time, and the
first wrong value. `./lab run` shows any event of a run and who wrote a value,
`./lab diff` the first event where two builds or two schedules differ
(docs/lab.md). What an older version did right, or faster:
`./lab blame answer PROGRAM --from 1.1.5` (or `time`, `memory`) names the
commit.

## Test loop

While working on a change, run only what the change affects. The full
Guile test-suite belongs to CI (job `guile-suite`, which stops at the
first test file with a regression).

- Guile test-suite, chosen files:
  `tests/guile-suite/check.sh /tmp/gs hooks.test hash.test`
  runs those files and compares them with `reference.txt` and
  `known-differences.txt`. Output of a file: `/tmp/gs/NAME.test.out`,
  `.err`; reference lines that did not match: `/tmp/gs/missing.txt`.
- **`./lab prove` before a push** (docs/lab.md, Saved runs): in a minute, the
  programs of `tests/diff` that the change concerns, alone, inside threads,
  futures and par-map, and under schedules. `./lab prove tests/diff/FILE.scm`
  does all runs of one. A new program needs a recording:
  `./lab record tests/diff/FILE.scm`.
- **`./lab prove --work`** (docs/lab.md, Work and memory; 2 to 5 minutes) after
  a change to the VM, the collector, the compiler or a library procedure: which
  benchmark programs take 1% more instructions or memory. The pull request
  says why, for each that goes up. CI counts too, and comments on what moved.
- **`./lab race PROGRAM...`** (docs/lab.md, Races; 15 s for each) for every
  number about speed: is the change faster or slower than main, and does it
  need less memory. No timing scripts of one's own.
- **`./lab cost PROGRAM`** (docs/lab.md, What a run costs; 10 s) before a change
  for speed or memory: which lines take them, and why. With two builds, what
  moved between them.
- **`./lab gaps`** (docs/lab.md, What to improve next; 20 to 45 s) for what to
  make faster: the calls that take longer than on stock Guile. `./lab gaps
  NAME` before and after a change to a procedure.
- `tests/values/run.py` (6 s): the same random calls on Guile and tera,
  after a change to a primitive or a library procedure.
- `tests/cli/run.py` (45 s): every way to start a program, against Guile,
  after a change to options, load paths, the code cache or ports of the
  process.
- `tests/shipped.sh` (15 s): code that libraries ship, after a change to
  the exported CPS, the operations, primitives or the code cache. When it
  says that older code does not run: docs/releasing.md, Compiled code.
- `tests/bundle.sh` (40 s): programs as one file, after a change to
  `tera bundle`, the loader, load paths or what a start of tera reads.
- `tests/corpus/run.py PROJECT...`: the tests of real projects, unmodified, on
  stock Guile (`GUILE`) and tera, after a change to modules, macros, GOOPS, the
  FFI or what a procedure accepts. Without names it takes all, Guix too
  (hours); `--not guix` is what CI runs.
- Before a push: the test files of every area the diff touches, and
  `tools/bootstrap.sh /tmp/boot` when the loader, the exporter or the
  cache changed. CI does it for every change.
- `tests/lab/run.py` (40 s) after a change to `tools/lab` or to `--image`.
- Run the whole suite locally (`tests/guile-suite/check.sh /tmp/gs`) only
  to regenerate `known-differences.txt`
  (`python3 tests/guile-suite/triage.py /tmp/gs/missing.txt`), or when a
  change reaches every file (reader, printer, error messages, compiler).
- Every test prints `time SECONDS NAME`, and a new test script does too:
  `. tests/times.sh`, then `lap NAME` after each test. The summary of a CI
  run lists the slowest; `tests/slowest.py RUN OLDER-RUN` compares two.

## CI jobs

Job `image` compiles the compiler and the library once; every other job starts
from its archive or its image. A new check goes into the job of its kind
(`programs`, `prove`, `work`, `libraries`, `corpus`, `fuzz`), with `TERA` or
`RVM` naming the binary. A new job is also added to `needs` of job `test`, the
check that main requires.

A pull request can merge without main's last changes, so two that passed
alone can break together. After a merge, follow CI's run on main. When it
fails and the cause is not fixed within the hour, revert the merge first
and fix it in a new pull request.

## Rules against bugs that only a combination shows

Most bugs that reached a release were two features together (a future and
GOOPS, `-L` and the cache), each tested alone.

- A new feature comes with a program in `tests/diff`: `tests/runs` then has it
  run in every context by itself. A new option, or a new way to start a
  program, is a new row in `tests/cli/run.py`.
- A bug in a combination is fixed in the path both features share, not with
  a test for that combination in one of them.
- A `differs` line of `tests/runs` and `differences.txt` of cli need a reason;
  for values, read what `--accept` adds, line by line. A crash is never listed: `tests/crash-lines` fails any test.
- A failed CI job is run again only after its cause is written in the pull
  request.

## Pitfalls

- After a change to `rvm/stencils/stencils.rs`:
  `cd rvm/stencils && cargo run --release` (rustup fetches the pinned
  nightly), rebuild, commit the new tables with it.
- The binary in `rvm/target` borrows Guile's library and compiles what is
  not in its cache: run the tests on `./lab build` instead.
