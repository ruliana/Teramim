# The lab

`./lab` is the tool for building, testing and debugging Teramim. It is
written for agents first: an answer is a few lines, and says which build it
is about. It runs anywhere Python and `gh` do.

## Builds

A build is an argument, not a step. Its name is one of

| Name | Build |
| --- | --- |
| `.` | the working tree, with what is not committed |
| `1.1.3` | a release |
| `pr/212` | the head of a pull request |
| `bcc584c`, `HEAD~2` | a commit |

`./lab build NAME` prints the directory of a build: an installed tree
(`bin/tera`, `share/tera`), complete with its library, compiled. Nothing in
it needs Guile. The scripts in `tests/` run on it with

    export TERA=$(./lab build)/bin/tera RVM=$TERA

A build is kept under a hash of its sources, in `~/.cache/tera-lab`
(`LAB_HOME`). So what was built once, by any thread and under any name, is
there at once, a build never changes under a test that uses it, and any
number of them can be made and used at a time. The 40 used last are kept.

What is missing is downloaded, if it is a release or a commit of main that
CI still keeps an archive of (30 days), or else compiled:

- the Rust part by cargo;
- the library with `tera --image update`, from the build in the store whose
  library is most like it. It compiles the files that changed, then those
  that import one whose code changed, and every file when the compiler
  itself changed (`export/export.scm` and the passes, `PASSES` in
  `rvm/src/interp/load.rs`).

| What changed | Files compiled | On 4 busy cores |
| --- | --- | --- |
| `runtime/kernel.scm` | it, twice | 38 s |
| a macro of `(oop goops)` | it and what imports it | 70 s |
| the compiler | all 357, and again what changed | 165 s |

The result is byte for byte the image that a complete bootstrap gives, but
for the directory in the names of four source files. CI still bootstraps
from Guile for every change, three stages (`tools/bootstrap.sh`): that the
compiler reproduces itself is checked there.

## Schedules

Most bugs of a VM with threads and a collector need two things at the same
moment. A schedule says what happens at which moment, so that the same
schedule gives the same run:

    RVM_SCHEDULE="seed=7 1111=own-gc check" tera program.scm

A moment is an event: the program enters a function or a turn of a loop.
Events are counted from the start of the program. A schedule is a list of
terms, separated by spaces:

| Term | Meaning |
| --- | --- |
| `turns` | one thread runs at a time, until it waits or for 8,192 events |
| `seed=N` | the same, and chance (of seed N) decides when a turn ends, about once in 128 events, and who is next |
| `1111=ACTION` | in turns, ACTION at event 1111 |
| `/50=ACTION` | ACTION at every 50th event; if not in turns, of each thread |
| `check` | each collection fills what it frees with 0xDE and stops the process at a reference to it |
| `beat=N` | a thread offers a fork to others every N events |
| `jit=N`, `hot=N` | calls before a function is compiled, and before the second tier |
| `jitter=N` | not in turns: threads run together, and yield and sleep at random |

An ACTION is `gc` (every heap), `own-gc` (the heap of the running task),
`switch` (the turn ends), `interrupt` (an async: the thunk given to
`%at-scheduled-interrupt!`, or none) or `tier` (the running function is
compiled). Those of one event happen in the order written. A stale reference
in the stack shows best with `1111=own-gc 1111=gc check`.

In turns, time is counted in events too: a sleep takes no time when nothing
else runs, and the clock starts at the same moment in every run. The random
numbers of the system come from the seed. What stays different from run to
run is what the world does: other processes, the network, files.

`tests/lab/run.py` tests the lab.
