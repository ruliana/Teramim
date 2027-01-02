# What was measured for 1.1.9

**The claim, written down before any code:** every test file of the
unmodified projects that passes on stock Guile 3.0.12 passes on Teramim with the same
counts. One file that does not makes it false.

**It is false.** Four of Guix's files give other counts, so 1.1.9 is a release
of fixes.

| Test files | pass on Guile 3.0.12 | of these on 1.1.8 | on 1.1.9 |
|---|---|---|---|
| 34 projects, three runs each | 251 | 191 | 251 |
| Guix 1.5.0, one run each | 64 | 13 | 60 |

"Passes" means: status 0, and the same counts in every run. Most of Guix's tests
that talk to its daemon fail here on every implementation, because no daemon
runs; such a file passes when the same number of tests fails as on Guile.

The four files of Guix (more in `tests/corpus/projects.txt`):

- `gremlin.scm`: one test wants the running program to be linked with libguile.
- `syscalls.scm`: one test expects an error that comes from a thread Guile starts.
- `records.scm`, `transformations.scm`: Guile fails the same tests when it
  compiles the files itself.

Left out by rules set before anything ran: projects with a C extension for
libguile (Lokke, guile-gnutls; Goblins needs the latter), and what does not work
on Guile 3.0.12 either (Hoot 0.10.0, irregex, pfds, guile-zstd).

## Speed and memory against 1.1.8

87 programs, 20 samples of each, both builds taking turns on one core: 72 the
same, 1 faster, 11 not decided, 3 slower. Peak memory is the same. All numbers:
`race.txt`.

## What got worse

- `destruc` takes 5% more time (3 to 7%). The cause is a fix of the collector
  (#245): a store into an object that several tasks share has more to do.
- `closures` and `wc` take 1% more.
- The code cache may grow to 4 GB, was 512 MB. Guix's packages need 1.1 GB.
- Known and not new: compiling Guix's packages takes 18 to 28 minutes on four
  cores and up to 3.8 GB in one process, and loading `(gnu packages base)` takes
  539 MB, 221 on Guile.

## Repeat it

    TERA=OLD/bin/tera:NEW/bin/tera tests/corpus/run.py --not guix --reps 3 --out corpus.jsonl
    TERA=NEW/bin/tera LIMIT=3000 tests/corpus/run.py guix --out guix.jsonl   # hours, 16 GB
    ./lab race --all --against 1.1.8

`corpus.jsonl` and `guix.jsonl` have a line for each run: the file, on what,
status, counts, seconds, megabytes. The machine was a shared cloud machine with
four cores and ran several files at a time, so the seconds there compare
nothing. Guix ran on the code of 1.1.9. The other projects and the race ran on
pull request 254 before #253 was merged into it; one more run of the projects
on the code of 1.1.9 gave 251 of 251 too. On Guile, `containers.scm` of Guix
hangs here and was stopped by hand.
