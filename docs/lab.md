# The lab

`./lab` is the tool for building, testing and debugging Teramim. It is
written for agents first: an answer is a few lines, and says which build it
is about. It runs anywhere Python and `gh` do. How to go from a failure to a
fix with it: [The lab, for agents](../site/lab-agents.md).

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

On Linux the lab gives a run in turns one processor: the next thread then
starts there two to three times sooner than on another one. By hand:
`taskset -c 0 tera ...`.

The commands below run every program with `seed=1 check`, unless `--at` says
otherwise.

## Commands for one program

PROGRAM is a file, or a file of Guile's test-suite (`r6rs-ports.test`).
`--in thread`, `future`, `par` or `async` runs it inside one
(`tests/contexts/in-context.scm`). `--build` takes any name of a build; a
build from before the schedule is refused. Each answer ends with the command
that gives it again.

**`./lab run PROGRAM`** does a run and says how it ended. `--show 530..534`
prints these events in full: procedure, place, variables. `--who '534:v[2]'`
says who wrote the third word of variable `v` of event 534, by running the
program again and watching that address (`v[1][0]` goes into structures; a
pair is `[0]` and `[1]`).

    $ ./lab run who.scm --who '534:v[2]'
      v[2] = 298 at event 534, written 27 times
              139  0 -> 4  fill, who.scm:2
              331  4 -> 202  _, who.scm:5
        ...

**`./lab diff PROGRAM`** compares two runs: two builds (`--build A --build B`)
or two schedules (`--at A --at B`; `jit=4000000000` is the interpreter). It
says whether they answer the same, which procedures have more events in one of
them, and the first state that differs. Events are exact where seconds are
not: twice as many are twice the work. Use it to see what a change did to a
program, or what a collection at one event did.

**`./lab hunt PROGRAM`** searches, for a minute (`--time`), for a schedule
under which the program fails. It tries one action at one event of each place
that the program passes, alone, in a future and in `par-map`. A run fails if
it crashes, does not end, or answers something else than without the action.
Then it says how rare that is, and the first wrong value:

    $ ./lab hunt r6rs-ports.test
    FAILS with gc at event 1,047,711, in plain
      where     get-line, rnrs/io/ports.scm:500
      found     run 247, 33 s; 1 of 298 runs fail: gc in plain
      first difference
        first 1447270  %rvm-port-fill! kernel.scm:2892 | port=port/15[21907 ...] | need=1
        then  1447293  %rvm-port-fill! kernel.scm:2892 | port=port/15[13703 ...] | need=0
      replay    ./lab run r6rs-ports.test --at 'seed=1 check 1047711=gc'   fails 5 of 5 times

(The bug of 1.1.0 where a port read from another one, put back.) The number
of an event belongs to one build and one program: after a change, hunt again.

What it cannot find: a race inside the Rust code, between two events
(`tests/tsan.sh`, `jitter=N`), and what needs two unlucky moments. A program
that asks a guardian, or leaves a port open, without a `(gc)` before it looks
shows the collector, and hunt says so: that is a fault of the program.

## Saved runs

**`./lab prove`** says when a change is done. It does the runs that
`tests/runs` lists with the working tree, and stops after a minute
(`--time`; `--all` does every one, some minutes on 4 cores). A line there is

    tests/diff/*.scm  in thread future par async  at check

programs, where they run, and a schedule. A program prints what its recording
says: `PROGRAM.expected`, or what stock Guile printed
(`tests/diff/recorded`, made by `./lab record PROGRAM`). A run that has no
schedule is done twice, compiled and from the code cache. A crash fails
always, a wrong answer unless a line `differs` gives the reason why that
program must answer otherwise there.

- **First comes what the change concerns:** programs that are new or changed,
  then those that enter a procedure of the library that changed. Every run
  in turns notes which procedures it enters. `prove` names a changed
  procedure that no program enters. A change in Rust, in the compiler or in
  a macro concerns every program.
- **A new program must fail without the change:** `prove` runs it with the
  commit where the branch left main (or `--against 1.1.3`), for as long
  again, and says so when it passes there too.
- **Time that is left** goes to hunts around the first of these programs.
- **A run in turns that passed is not done again** with the same build and
  the same program (`--again` does it). The others can fail the next time, so
  they are always done.

What fails is printed with the command that does it again. Once fixed, a
schedule that `hunt` found becomes a line of `tests/runs`; as an event has
another number after a change, a line names every Nth event or a seed.

CI does all of them, on three machines for x86-64 (`--part 1/3`), one ARM and
one Mac.

The commands read a trace that the VM writes (`RVM_TRACE`,
`rvm/src/interp/trace.rs`).

## Work and memory

**`./lab prove --work`** says what a change does to the 87 benchmark programs
(`bench/`): how many instructions each takes, and its memory at the peak.

    $ ./lab prove --work
    MOVED  what the benchmark programs take                    317 s
      instructions up in 3, down in 6 of 87 programs, mean -0.1%
        paraffins              339     371 million   +9.5%
        ...
        array1                 531     486 million   -8.5%
      memory       up in 2, down in 3 of 87 programs, mean -1.2%
        slatex                  26      30 MB       +14.2%
        ...
      from         269c4e9 = 71ca00618899
      to           . = f9b62ad57b82

It compares the working tree with the commit where the branch left main;
`--build` and `--against` take any two builds, and names of programs count
only these. Programs that moved by 1% or more are listed. It fails only when
a program answers something else.

- **These numbers repeat where seconds do not.** Equal builds differ by less
  than 0.3% in instructions and by 3 MB, on a busy machine too. That needs
  one thread (`RVM_WORKERS=0`), and a heap that grows by what is alive and
  not by the time a collection takes.
- **They are an alarm, not a verdict.** Instructions do not say how long
  they take: a program with 1% more of them has been 33% slower, and one with
  29% more 3% slower.
- Valgrind counts the instructions, so this needs Linux on x86-64, and
  `apt-get install valgrind time`.
- The programs do less than in the release benchmarks: `bench/sizes` has how
  much. A new benchmark program needs a line there.
- What was counted once for a build and a program is kept with the build.
  All programs take 2.5 minutes for a build on 4 cores of 2.1 GHz.

CI does it for every pull request (job `work`), against main, and comments
on those that move something.

`tests/lab/run.py` tests the lab.
