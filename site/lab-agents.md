# The lab, for agents

`./lab` builds any version of Teramim, repeats a run exactly, finds the moment at which a program fails, and says when a change is done. Read this page before you debug or change Teramim itself. For your own Scheme program use the [debugger](https://ruliana.github.io/Teramim/debugger-agents.html) instead: the lab comes with the repository, not with a release.

Run it from the root of a checkout of [ruliana/teramim](https://github.com/ruliana/teramim). It needs Python 3, `gh` with access to the repository, and cargo when Rust code changed. The reference is [docs/lab.md](https://github.com/ruliana/teramim/blob/main/docs/lab.md); each command has `--help`.

## Which command

| You have | Do |
|---|---|
| a failure that comes and goes, a crash, a hang | `./lab hunt PROGRAM` |
| a program that fails every time | `./lab run PROGRAM --show N..M`, then `--who` |
| a wrong value at a known event | `./lab run PROGRAM --who 'EVENT:v[2]'` |
| "it worked in version X", "it was faster in version X" | `./lab blame answer PROGRAM --from X`, `./lab blame time PROGRAM --from X`; then `./lab diff PROGRAM --build X --build .` |
| "it got slower" | the same: it counts the work of each procedure |
| a change that you think is done | `./lab prove` |
| a change that could cost time or memory | `./lab prove --work`, then `./lab race` |
| "is this really faster, or is it noise?" | `./lab race PROGRAM... --against BUILD` |
| "why is it slow, why does it need so much memory?" | `./lab cost PROGRAM` |
| "what should be faster next?" | `./lab gaps` |
| a script in `tests/` that wants a binary | `export TERA=$(./lab build)/bin/tera RVM=$TERA` |

Do not run a failing program in a loop until it fails again. In a program with a real bug, 2,000 ordinary runs all passed, and hunt had the crash in 1 second.

## Rules

1. **Copy the last line.** Each answer of `run`, `diff` and `hunt` ends with the exact command that repeats it (`again`, `replay`, `first` and `then`). Paste that into the pull request.
2. **Quote schedules.** `--at 'seed=1 check'` is one argument.
3. **An event number belongs to one build and one program.** After any change to either, also in the program's path, hunt again.
4. **A build is an argument.** Do not check out another commit to try it: `--build 1.1.6`, `--build pr/212`, `--build bcc584c`, `--build HEAD~2`. `.` is the working tree with what is not committed. Any number of builds and runs can go at the same time.
5. **"NO FAILURE" is not a proof.** It says which runs were tried. Look at `tried` and give it more time, another seed or another context.
6. **Do not add prints to the VM to find a value.** `--show` and `--who` have them all, in a build that you did not change.

`run` calls a run good when the program ends with status 0. A file of the test-suite does so also when a test in it fails: read its output, or use `hunt` and `diff`, which compare the output.

Exit status: 0 is good; 1 is a failure, or runs that differ; or the command could not run, and then the error output has a line that starts with `lab:`.

## From a flaky failure to a fix

Step 1. Hunt, for a minute.

```console
$ ./lab hunt r6rs-ports.test
FAILS with gc at event 1,047,711, in plain
  what      ENDS with status 0
            output line 123
              first   PASS: r6rs-ports.test: 8.2.13 Input/output ports: ...
              then    ERROR: r6rs-ports.test: 8.2.13 Input/output ports: ...
  where     get-line, rnrs/io/ports.scm:500
  found     run 247, 25 s; 1 of 320 runs fail: gc in plain
  first difference
    first 1447270  %rvm-port-fill! kernel.scm:2892 | port=port/15[21907 ...] | need=1
    then  1447293  %rvm-port-fill! kernel.scm:2892 | port=port/15[13703 ...] | need=0
  tried     plain (2,454,056 events, 1,275 places)
  replay    ./lab run r6rs-ports.test --at 'seed=1 check 1047711=gc'   fails 5 of 5 times
```

How to read it:

- `where` is the code that ran when the collection was forced. The bug is seldom there.
- `first difference` is the first state that a good run does not have. Start reading here. `first` is the good run, `then` the bad one. In this example the port to fill is another port, 400,000 events after the collection.
- `found` says how rare it is: here 1 run of 320.
- `replay` with `fails 5 of 5 times` is a failure you can work with.

Step 2. Look at the events around the difference, then ask who wrote the bad value.

```console
$ ./lab run r6rs-ports.test --at 'seed=1 check 1047711=gc' --show 1447285..1447293
$ ./lab run r6rs-ports.test --at 'seed=1 check 1047711=gc' --who '1447293:port[0]'
```

Each event is `NUMBER PROCEDURE PLACE | VARIABLE=VALUE ...`. `--who 'EVENT:v[1][0]'` goes into structures by position; a pair is `[0]` and `[1]`. The answer lists the writes to that word of memory, with the line of code that made each one. Another object may have been at the same address before, so read the list from its end:

```console
$ ./lab run who.scm --who '534:v[2]'
  v[2] = 298 at event 534, written 27 times
           14  <0> -> 0  _, who.scm:13
          139  0 -> 4  fill, who.scm:2
          331  4 -> 202  _, who.scm:5
    ...
```

Step 3. Fix it, then hunt again. The old replay command proves nothing on the new build, because its event is another moment now.

Step 4. Save it. Add a small program to `tests/diff`, record its answer, and add its schedule as a line of `tests/runs`. The line names a seed or every Nth event, never one event number:

```sh
./lab record tests/diff/my-bug.scm      # needs stock Guile; or write my-bug.scm.expected by hand
./lab prove tests/diff/my-bug.scm       # every saved run of this program
```

Step 5. `./lab prove`. It also runs a new program with the commit where the branch left main, and says so when it passes there too. Then the program does not show the bug.

## When hunt finds nothing

Change one thing at a time, cheapest first:

```sh
./lab hunt p.scm --time 300                  # more moments
./lab hunt p.scm --at 'seed=7 check'         # another order of the threads
./lab hunt p.scm --in future                 # all the time in one context: thread, future, par, async
./lab run  p.scm --at 'jitter=3 check'       # threads really together, for races between them
./lab run  p.scm --at 'seed=1 /50=own-gc check'   # a collection at every 50th event
```

- The seed matters. One program with a real bug failed at 12 of its 1,401 events with seed 7, and at none with seeds 1 to 6. For a program with threads, hunt with several seeds.
- Make the program small. hunt does as many runs as fit in the time, and a run of 0.02 seconds gets thousands of tries.
- Keep `check`. Without it a stale pointer often goes unnoticed and the answer is right.
- hunt cannot see a race inside the Rust code, between two events (`tests/tsan.sh`), nor a bug that needs two forced moments.
- If it says that the program shows the collector, the program is at fault: it asks a guardian or leaves a port open without a `(gc)` first.

## Schedules

A schedule is a list of terms with spaces between them. Without `--at`, every command uses `seed=1 check`.

| Term | Meaning |
|---|---|
| `seed=N` | one thread at a time; seed N decides when the turn changes and who is next |
| `turns` | one thread at a time, without chance |
| `1111=ACTION` | ACTION at event 1111 |
| `/50=ACTION` | ACTION at every 50th event |
| `check` | fill freed memory, stop at the first use of it |
| `beat=N` | offer a fork to other threads every N events |
| `jit=N`, `hot=N` | calls before a function is compiled, and before the second tier |
| `jitter=N` | threads together, with random pauses; this one does not repeat exactly |
| `luck=N` | compiled code lies elsewhere and the first collection comes sooner or later, for speed and memory |

ACTION is `gc` (every heap), `own-gc` (the running task's heap), `switch` (the turn ends), `interrupt` or `tier` (compile the running function).

- To show a stale reference: `--at 'seed=1 check 1111=own-gc 1111=gc'`.
- To rule out the JIT: compare with `--at 'seed=1 check jit=4000000000'`, which only interprets.
- A schedule works outside the lab too: `RVM_SCHEDULE="seed=7 check" tera p.scm`.

## diff: two versions, or two schedules

```sh
./lab diff p.scm --build HEAD~1 --build .
./lab diff p.scm --at 'seed=1' --at 'seed=1 jit=4000000000'
```

```console
SAME RESULT  222 events, then 224
  %rvm-run-asyncs, kernel.scm                                        0 -> 1
  b, ice-9/boot-9.scm                                                2 -> 3
```

- `SAME, event by event` means that the change did not touch what this program does.
- The table counts events of each procedure. Events are exact, seconds are not: use them to compare work on a busy machine.
- It exits with 1 only when the answers differ. More work with the same answer is 0.
- Builds from before the schedule (1.1.6 and older) are refused by `run`, `diff` and `hunt`. `./lab build 1.1.6` works.

## prove: is it done?

```sh
./lab prove                     # a minute: what the change concerns comes first
./lab prove --all               # all of them, about 20 minutes on 4 cores
./lab prove tests/diff/x.scm    # every run of one program
./lab prove --in future         # one context
```

```console
FAILS  2 of 466 runs                                          74 s
  runs      466 done now, 0 known to pass, 1615 left
  change    concerns 2081 runs: 0 new or changed programs, 219 that enter changed procedures
  next      ./lab prove --all
```

- `PROVEN for what it covers` means that every saved run passed. `NO FAILURE so far` means that time was up.
- `no run enters NAME, which changed` means that nothing tests your change. Write a program that does.
- A new store does not know yet which program enters what, so there every program counts as concerned. The runs at `seed=1 check` teach it: `./lab prove --at 'seed=1 check'`.
- A change in `rvm/`, in `export/` or in a macro concerns every program.
- What passed with the same build and program is not done again. `--again` does it.
- `tests/diff/i18n-locales.scm` fails on a machine without a French locale. That is not your change.
- A failure prints its `replay` command. Go back to step 2 above.

## prove --work: what does it cost?

```sh
./lab prove --work                    # 87 benchmark programs, the working tree against main
./lab prove --work takl web           # only these two
./lab prove --work --against 1.1.8    # any other build
```

```console
MOVED  what the benchmark programs take                    317 s
  instructions up in 3, down in 6 of 87 programs, mean -0.1%
    paraffins              339     371 million   +9.5%
    array1                 531     486 million   -8.5%
  memory       up in 2, down in 3 of 87 programs, mean -1.2%
    slatex                  26      30 MB       +14.2%
```

- Both numbers repeat, on a busy machine too, so do not run it twice to be sure.
- It counts on Linux on x86-64, with valgrind: `apt-get install valgrind`. On another machine read the comment that CI leaves on the pull request when something moved by 1% or more.
- It is an alarm, not a verdict. A program with 1% more instructions has been 33% slower, and one with 29% more 3% slower. Race what went up, and explain it or remove it.
- `NOT KNOWN` means that the older build cannot be counted (1.1.7 and older).

## race: is it really faster?

```sh
./lab race                              # the programs that `prove --work` says have moved
./lab race takl web --against 1.1.8     # these, against a release
./lab race paraffins --samples 80       # when the answer was "not known yet"
```

```console
RACE  3 faster, 1 by size                                     64 s
                       time                             at size 1, 4, 16      memory
  lattice              0.88  0.86 to 0.91 faster           0.98  0.94  0.75     0.62  0.62 to 0.62 less
  paraffins            1.01  0.99 to 1.02 by size          0.91  0.98  1.15     1.00  0.99 to 1.00 same
  all                  0.91  0.90 to 0.92 faster           0.89  0.92  0.92     0.83  0.83 to 0.84 less
  (against itself)     1.00  1.00 to 1.01 same             1.01  1.01  1.00     1.00  1.00 to 1.00 same
```

- Numbers are new / old: 0.88 takes 12% less time. The second and third number are where the true one is; all lines together are right with 95%.
- Do not write a timing script of your own. Here the seconds of equal runs differ by 10 to 50%, and a loop over build A and then build B measures the neighbours of the machine. The race lets both take turns on one core, checks every answer, and gives each sample other luck.
- `by size` means faster at one size and slower at another. Say so in the pull request, with the three numbers.
- `UNFAIR` means that a build was not as fast as itself. The machine is too busy: do it again.
- Less than 0.3 ms or 1 MB counts as no difference. For less than that, count: `./lab prove --work hello`.
- 15 seconds for each program on 4 cores. More than 6 programs do not fit in a shell limit of two minutes: run it in the background.
- Say which processor it was. Intel and AMD have given opposite answers.
- Faster but larger, or smaller but slower? [docs/speed-and-memory.md](https://github.com/ruliana/teramim/blob/main/docs/speed-and-memory.md) has the rule, the whole way from a slow program to a pull request, and what was tried and dropped. What you drop goes into that list, with its numbers.

## blame: which change did it?

```sh
./lab blame time takl --from 1.1.5          # or memory, or instructions; also of a file
./lab blame answer p.scm --from 1.1.6       # which commit broke it, or repaired it
./lab blame answer p.scm --from 1.1.7 --in future --at 'seed=1 check 1111=gc'   # a schedule that hunt found
```

```console
MOVED  answer of tests/diff/async-in-guards.scm, from 1.1.5 to .  62 s
  before  ENDS with status 0, line 1 is (with-mutex 215 211), not the same each time
  after   ENDS with status 0, line 1 is (with-mutex 0 0)
  c68d167 Cancelling a thread never leaves a mutex locked (#183)
      before  ENDS with status 0, line 1 is (with-mutex 222 220), not the same each time
      after   ENDS with status 0, line 1 is (with-mutex 0 0)
  measured     8 of 56 builds
```

- Do not run `git bisect` and do not check out old commits. CI keeps a build of nearly every commit of main for 30 days, and `blame` needs about 8 of 56.
- It lists every change. `the rest` is what no single commit explains.
- `SAME` means that the first and the last build are equal. A change that was taken back in between does not show.
- A minute for `time` and `memory` of a short program, seconds for an answer.

## cost: where do the time and the memory go?

```sh
./lab cost web                              # a benchmark program, the working tree
./lab cost p.scm --build 1.1.8              # a file, another build
./lab cost takl --build HEAD --build .      # what moved, then the page of the second
```

Look here before you change anything for speed or memory. It is one page: the time by cause, by line and by function of tera, the memory by the line that made it, what the JIT left out, and the machine code of the hottest loop.

| The page says | Look at |
|---|---|
| `collector` has much of the time | MEMORY: the line that keeps much makes each collection long, the one that makes much and keeps nothing makes them many |
| a line whose time is `tera's` | `calls into tera`: how often it called what. Can compiled code do it by itself, or call less? |
| a line whose time is its `own` | the HOTTEST LOOP, and NOT INLINED |
| `loading` or `JIT` in a short program | files and functions, not lines |

- The time is sampled and the calls are counted. So `1,559,042 %print-simple` is exact, and `14%` is good to about 1%.
- An instruction that waits for memory shows on the next one.
- It is no race: a run that is looked at takes up to 12% longer.
- It needs `nm`, `objdump` and `cc` (`apt-get install binutils gcc`). Builds from before 1.1.8 cannot say what they cost.

## gaps: what should be faster next?

```sh
./lab gaps                    # the calls that take twice as long as on stock Guile, or more
./lab gaps string-join map    # every call of these procedures
```

```console
GAPS  345 of 1445 calls take at least twice as long as on Guile 3.0.12   20 s
                                                      with 10 things                 with 1,000 things
  files  call                                            Guile     tera             Guile     tera
     34  (string-join lstr sa)                          697 ns   766 ns   1.1x   245.9 us   1.9 ms   7.7x
     40  (member v lstr)  (srfi srfi-1)                 646 ns  1221 ns   1.9x    40.3 us 121.3 us   3.0x
      1  (list->integer ls)  (srfi srfi-60)              33 ns    44 ns   1.3x    6062 ns 404.4 us  66.7x
     39  (/ one i)                                       26 ns   161 ns   5.7x     123 ns   165 ns   1.3x
     ...
```

- Guile, tera, and how many times as long, with 10 and with 1,000 things in the arguments. The first line is where programs lose most: the time lost, times the number of files that call the procedure.
- What got slower or larger since the last release comes before any gap: the issue "Slower or larger than the last release" of the repository, which a race of all programs writes every night.
- A gap is a place to look. What a program wins is at most the share that `./lab cost` gives that call. Under 1% leave it.
- Run it for a procedure before and after you change it.
- It needs `guile` on the `PATH`. 20 seconds for all calls, 45 the first time with a build, 3 for a procedure.

## What the lab itself takes

Measured on 4 vCPUs. Builds are stored in `~/.cache/tera-lab` by a hash of their sources, so a second request answers at once.

| `./lab build` of | Time |
|---|---|
| anything that was built before | 0.1 s |
| a release | 2 s |
| a commit of main that CI built in the last 30 days | 5 s |
| a change in `runtime/kernel.scm` | 40 to 50 s |
| a change in Rust | 60 s |
| a change in the compiler (`export/`, the compiler passes) | 130 to 165 s |

Give `hunt` and `prove` a time limit of two minutes in your shell. Both stop by themselves after about one, and then finish the runs they have started. `prove --work` takes two to three minutes for each build that it has not counted yet, and seconds for one that it has.
