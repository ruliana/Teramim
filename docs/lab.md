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
| `1.1.3`, `release` | a release, the last one |
| `pr/212` | the head of a pull request |
| `bcc584c`, `HEAD~2` | a commit |
| `/opt/tera` | the tree that is installed there |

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

- the Rust part by cargo, with the compiler that `rust-toolchain.toml`
  names, which is CI's too: two builds differ in their sources and in
  nothing else;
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
| `luck=N` | compiled code lies elsewhere, and the first collection comes a little sooner or later; each N in its own way |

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
  than 0.3% in instructions and by 4 MB, on a busy machine too. That needs
  one thread (`RVM_WORKERS=0`), and a heap that grows by what is alive and
  not by the time a collection takes.
- **They are an alarm, not a verdict.** Instructions do not say how long
  they take: a program with 1% more of them has been 33% slower, and one with
  29% more 3% slower. A race decides.
- **A change that does no work in a program can move it by 1.5%** (`conform`,
  `peval`). The JIT compiles a procedure like `for-each` at a certain call,
  and puts in line what it calls right then. A few calls more or less before
  the program, and that is another procedure.
- Valgrind counts the instructions, so this needs Linux on x86-64, and
  `apt-get install valgrind`.
- The programs do less than in the release benchmarks: `bench/sizes` has how
  much. A new benchmark program needs a line there.
- What was counted once for a build and a program is kept with the build.
  All programs take 2.5 minutes for a build on 4 cores of 2.1 GHz.

CI does it for every pull request (job `work`), against main, and comments
on those that move something.

## Races

**`./lab race`** says whether a build is faster than another one, or whether
that is noise, and the same for the memory at the peak.

    $ ./lab race --against 1.1.5 lattice array1 takl paraffins
    RACE  3 faster, 1 by size                                     64 s
                           time                             at size 1, 4, 16      memory
      lattice              0.88  0.86 to 0.91 faster           0.98  0.94  0.75     0.62  0.62 to 0.62 less
      array1               0.86  0.84 to 0.88 faster           0.84  0.87  0.89     0.85  0.85 to 0.89 less
      takl                 0.88  0.87 to 0.90 faster           0.83  0.89  0.94     0.90  0.89 to 0.90 less
      paraffins            1.01  0.99 to 1.02 by size          0.91  0.98  1.15     1.00  0.99 to 1.00 same
      all                  0.91  0.90 to 0.92 faster           0.89  0.92  0.92     0.83  0.83 to 0.84 less
      (against itself)     1.00  1.00 to 1.01 same             1.01  1.01  1.00     1.00  1.00 to 1.00 same

The working tree takes 0.88 of the time of 1.1.5 on `lattice`, and 0.62 of the
memory; the true number is between 0.86 and 0.91. All lines together are right
with 95%.

- Without names it races the programs that `./lab prove --work` says have
  moved; `--all` races every one. It takes about 15 seconds for each program
  on 4 cores.
- **Both run at the same moment on the same core.** The system lets them take
  turns every few milliseconds, so what else the machine does happens to both.
  Equal builds come out within 1% of equal on a shared cloud machine where
  the seconds of equal runs differ by 10 to 50%. (On two cores at the same
  moment they differed by 12%: each core has its own neighbours.)
- **One run is one sample.** A change can be faster at one size and slower at
  another, or only because its compiled code landed in a good place. So a
  sample is a run at each of three sizes (`bench/sizes`), and every sample has
  other luck: `luck=N` moves the compiled code and the first collection.
- **Nothing but the build differs.** Each of these has made a build slower
  than its own copy, by 2 to 4% of a short program: a longer path to its
  directory, files that Linux had read in other pieces (up to 2.5 MB of
  memory too), and running less often than the other one. So both lie in the
  store, have their files read anew before the race, and run equally often.
  What is left is less than 0.3 ms and 1 MB, and counts as no difference.
- **`not known yet`** means that the samples do not say. More of them do
  (`--samples 80`; four times as many halve the interval). `same` means less
  than 2% apart for sure, `by size` faster at one size and slower at another.
- `(against itself)` is each of the two builds against itself. If that is not
  equal, the first word is `UNFAIR`, and the race says nothing.
- Each answer is checked: a build that answers something else is `WRONG`, and
  one that fails says how.
- It measures processor time on one thread. A change to threads needs
  `bench/par/run.sh`.
- The processor matters. A change of the layout of compiled code has made a
  program 33% slower on Intel and 9% faster on AMD.
- **Every night** main races against the last release, all programs, on one
  machine of each kind that GitHub gives (`nightly.yml`, job `race`). Its
  summary has the pages. What is slower or larger is in the issue "Slower or
  larger than the last release", which each run writes anew.

## Which change did it

**`./lab blame NUMBER PROGRAM`** names the commits that moved a number of a
program. NUMBER is `time`, `memory`, `instructions` or `answer`: how the
program ends and what it prints. So it also names the change behind a bug.

    $ ./lab blame time array1 --from 1.1.5
    MOVED  time of array1, from 1.1.5 to .                         137 s
      0.87  0.85 to 0.90 faster
      1e9a120 The heap may grow to three times what is alive, up to 128 MiB more (#189)
          0.96  0.93 to 0.98 faster
      5743f59 lab: exact work and memory of every pull request, and a heap that does not look at the clock (#224)
          0.93  0.91 to 0.95 faster
      the rest     0.98, in steps too small to tell
      measured     11 of 56 builds

    $ ./lab blame answer tests/diff/loop-case.scm --from 1.1.5
    MOVED  answer of tests/diff/loop-case.scm, from 1.1.5 to .     2 s
      before  CRASHES  panicked at src/jit/loops/mod.rs:731:39: index out of bounds: the len is 8 but the index is 4294967295
      after   ENDS with status 0, line 1 is ((positive 12) (bytes 345678) (invalid #\x))
      c27beee Fix what the suites of Nyacc, Goblins and Hoot found (#178)
      ...
      measured     8 of 56 builds

`--from` is the last release unless told otherwise, `--to` the working tree.
PROGRAM is a file, or for the first three numbers also the name of a benchmark
program. (`./lab race` and `./lab prove --work` take a file as well.)

- **It lists every change, not only the first.** Between two builds that
  differ it measures the one in the middle, then goes on in each half whose
  ends still differ. Of 56 builds it needs about 8 for one change.
- It does not look between two builds that are equal. A change that a later one
  took back stays unseen: move `--to` in front of the later one.
- Time and memory come from races against the first build (12 samples;
  `--samples`), so a move that is only luck is not blamed on a commit. The
  memory of `gcbench` looked as if 16 pull requests had moved it, when each
  build was measured once.
- A program that does not answer the same each time counts as one that varies.
  That finds the change after which it no longer does. For a failure that comes and goes,
  find a schedule with `./lab hunt` first and pass it: `--at SCHEDULE`. (Builds
  before 1.1.7 know no schedules.)
- CI keeps the builds of main for 30 days, for Linux and macOS. Commits without one
  are passed over; if the change is among them, all of them are listed.

## What a run costs

**`./lab cost PROGRAM`** says on one page where the time and the memory of a
program go: a benchmark program or a file.

    $ ./lab cost earley
    COST  earley: 1.698 s of processor time, 356 MB at the peak   8 s
      TIME                1.698 s
        collector       38%  0.646 s  6 collections, the longest 0.357 s
        runtime         32%  0.547 s
        compiled code   28%  0.474 s
        loading          1%  0.022 s  main after 4 ms, runtime after 8 ms, Guile's boot after 24 ms, program ready after 24 ms
        JIT              0%  0.006 s  24 functions
        with 92,813 page faults
      BY LINE         own  tera's                                        calls into tera
         30%         4%     26%   deriv-trees earley.scm:541           7,018,458 append (H_PRIM), 820,194 Cons (H_SLOW)
          5%         3%      1%   deriv-trees earley.scm:537           613,392 Cons (H_SLOW)
        ...
      BY FUNCTION OF TERA
         38%  heap::tree::Marker::drain                  collector
         11%  runtime::lists::register::f                95% for append  deriv-trees earley.scm:541
        ...
      MEMORY at the peak   356 MB: heap 339, runtime (Rust) 7.7, tera itself 6.0, files 3.5, compiled code 0.5, stacks 0.1
        alive    186  made    471   in all (alive at the last collection up to the peak, made in the whole run)
        alive    119  made    273   deriv-trees earley.scm:541
        ...
      HOTTEST LOOP  26% of the time, in heap::tree::Marker::drain: 286 instructions. (A slow one shows on the next.)
          0.0%         ... 5 instructions
         11.8% 6360fc  mov eax,r15d
        ...
      9 runs, each with other luck; 14,442 samples of . = 2c75ef1744c1

- **BY LINE** is what the compiled code of a line takes itself, and what tera
  does for it. The calls are counted, every one.
- **MEMORY** is the process by what it is for, then the heap by the line that
  made it. The lines that make much cause collections, and what is alive makes
  each of them long. How much of `tera itself` and of `files` is in memory is up
  to Linux too, so there a change is told from 4 MB on. (On GitHub's machines a
  service, `provjobd`, reads the code of each new program out of its memory, and
  then all of it is there.)
- **NOT INLINED, NOT COMPILED** is what the JIT left out and why, in the
  procedures with 1% of the time or more. (Nothing here, so it is not told.)
- **HOTTEST LOOP** is machine code, of the program or of tera, with the share
  of the time that each instruction takes.

With two builds the page starts with what moved from the first to the second:
each number that differs by 1% of the whole, and by more than luck does. (A line
has the number that it has in the second build.)

    $ ./lab cost takl --build HEAD --build .
    MOVED  takl: 0.490 s -> 0.392 s, 14.8 -> 14.8 MB   7 s
        time            0.456 s ->      0.358 s     compiled code
        lines           0.095 s ->      0.057 s     mas takl.scm:46
        ...

Then comes the page of the second one, and at its end the hottest loop of both.

- It takes 5 to 15 seconds: at least 8 runs of each build, each with other
  luck, and 10,000 samples.
- **It is not a race.** A run that is looked at takes up to 12% longer. Whether a
  build is faster says `./lab race`; this page says why.
- The time is sampled, about 1,000 times in a second. An instruction that makes
  the processor wait shows on the one after it. What a thread did after its last
  sample is in the time of the run, without a place.
- The program itself writes all this down (`RVM_COST=FILE`,
  `rvm/src/runtime/cost.rs`), so a build from before 1.1.8 cannot.
- It needs `nm`, `objdump` and `cc` (`apt-get install binutils gcc`). On a Mac
  the memory of the process is one number, not split by what it is for.

## What to improve next

**`./lab gaps`** lists the calls that take at least twice as long as on stock
Guile, for every procedure that Guile exports.

```
$ ./lab gaps
GAPS  345 of 1445 calls take at least twice as long as on Guile 3.0.12   20 s
                                                      with 10 things                 with 1,000 things
  files  call                                            Guile     tera             Guile     tera
     34  (string-join lstr sa)                          697 ns   766 ns   1.1x   245.9 us   1.9 ms   7.7x
     40  (member v lstr)  (srfi srfi-1)                 646 ns  1221 ns   1.9x    40.3 us 121.3 us   3.0x
      3  (search-path lstr s)                          4765 ns  6515 ns   1.4x   628.4 us   1.4 ms   2.3x
      1  (list->integer ls)  (srfi srfi-60)              33 ns    44 ns   1.3x    6062 ns 404.4 us  66.7x
     36  (count plus ls)  (srfi srfi-1)                 130 ns   281 ns   2.1x    11.4 us  29.6 us   2.6x
      8  (with-exception-handler (lambda (e) 1) (lamb   240 ns   860 ns   3.6x     240 ns   880 ns   3.6x
     80  (equal? v s)                                    35 ns   102 ns   2.8x      46 ns   100 ns   2.1x
     39  (/ one i)                                       26 ns   161 ns   5.7x     123 ns   165 ns   1.3x
     ...
```

Each call is timed with 10 and with 1,000 things in its arguments. (`lstr` is a
list of strings and `sa` a string that is not ASCII: `argument` in
`tools/lab/gaps.scm` has all kinds.) The first line is the call by which
programs lose most: the time lost, by the number of files of the library and of
the benchmark programs that call the procedure.

- `./lab gaps string-join map` has every call of these, slower or not. That
  also says what a change to a procedure did. It takes 3 seconds, all calls 20,
  and 45 the first time with a build, which compiles them.
- **Nobody writes these calls down.** Guile tries its own procedures with
  arguments of 35 kinds and keeps up to four calls of each that take
  different times (once for each version of Guile, 10 seconds more). A new
  procedure of Guile is timed by itself. Only calls that need a state, a port or
  a closure are in a list, at the end of that file.
- Guile and tera take turns on one core, call by call: a moment in which the
  machine is slow is slow for both. In a second run, half of the numbers in the
  column `x` move by 10% or more, one in ten by 40%.
- **It is where to look, not what a program would win.** That is the share of
  the call in the program, which `./lab cost` has.
- `FAIL, but not on Guile` is a difference from Guile: a bug, or a line of
  `tests/values/differences.txt`.
- It needs `guile` on the `PATH`, best the version that Teramim follows
  (`tools/install-guile.sh`): an older one is slower or faster in places. Both
  run on one thread.

`tests/lab/run.py` tests the lab.
