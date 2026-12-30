# Speed and memory

How a change for speed or memory is found, checked and decided, what it may
cost, and what was tried and dropped. The tools are those of the lab
([lab.md](lab.md)).

## The way

1. **Pick.** What is slower or larger than the last release comes first. The
   issue "Slower or larger than the last release" lists it, written anew every
   night. Leave out what a change in the first table below is known to cost.
   Then comes the top of `./lab gaps`.
2. **Explain.** `./lab blame` names the change that did it, `./lab cost` the
   place where the time or the memory goes.
3. **Bound.** The share of that place in a run is the most that can be won.
   Under 1%, stop, and write it into the table below. For a call of
   `./lab gaps` it is the distance to Guile, in programs that make such a call:
   if you can think of none, take the next line.
4. **Change it.**
5. **Count.** `./lab prove --work` says what else moved.
6. **Race.** `./lab race`: each program that moved, and those that the change
   is for. For a call, `./lab gaps NAME` before and after.
7. **Decide**, by the rule below. What is kept is a pull request with the
   numbers. What is dropped is a line in the table below, with its numbers,
   and its code goes.

A pull request that changes a benchmark program claims no gain on it.

## What a change may cost

- **1% more time only for 2% less memory, or more.**
- **1% more memory only for 1% less time, or more.**

Both are the mean over all programs: the line `all` of `./lab race --all`.
Two changes cannot undo each other in turns: what one of them may trade away,
the other may not trade back. What is kept although single programs lose by it
gets a line here, with these programs: the nightly race lists them until the
next release.

| Change | Time | Memory | |
|---|---|---|---|
| Holes of 16 bytes in the heap are used again (PR 122) | 3.4% more | 9.2% less | kept |
| The heap may grow to three times what is alive (PR 189) | 12 to 17% less | 5% more | kept |
| A generational collector (PR 123) | 2.7% more | 4.1% less | dropped |
| The heap does not grow by the clock any more, so equal runs need equal memory (PR 224) | the same; `mperm` 5 to 8% more, `records`, `read1` and `earley` 2 to 6% | 3% less; `web` 5 to 11% more, `slatex`, `fft`, `match`, `json`, `regex` and `tail` 3 to 11% | kept |

## Tried and dropped

Measured, and slower, larger or no different. Look here before you build, and
again when the reason in the last column is no longer true. Numbers are new /
old: 0.96x takes 4% less.

| Idea | Time | Memory | What was found |
|---|---|---|---|
| **Collector** | | | |
| Generations, with sticky mark bits and a write barrier (PR 123, 34 programs) | 1.00x; 1.03x with half the headroom | 1.04x; 0.96x | What survives a young collection and dies later stays until a full one. That gives back what the shorter collections save |
| No extra headroom after a long pause | 1.12x, `earley` 1.45x | 0.85x | |
| Headroom by the square root of what is alive (MemBalancer), at three constants, 13 programs | 1.33x, 1.13x, 1.05x | 0.83x, 1.00x, 1.36x | Small data is faster in a small heap, which fits the processor's cache. Programs that grow collect too often |
| The same for heaps with 1 to 10 MB alive | 0.96x | 1.06x | |
| Memory that Rust frees goes back to the system at once | up to 1.05x | 0.98x | |
| Compaction | | none less | Holes are filled before the heap grows |
| 4 MiB instead of 1 for the heap of a parallel task | 0.75x to 0.8x where a program allocates | 310 to 900 MB | |
| 8 MiB instead of 2 of headroom for each thread more (`bench/par/threads.scm`) | the same | 50 to 74 MB | |
| **Compiled code** | | | |
| LLVM instead of stencils, 17 programs | 0.93x | 50 MB more | It compiles 70 functions in 10 to 16 s, stencils in 14 ms |
| Arguments and results in registers | not built | | Calls take 4.4% of the time of typical programs, 19% at most |
| A call of a known function reads its code's address from the call, not from a table | the same | | |
| The check of a generic function goes before the loop | 0.3 ns less for a call | | It is one compare |
| Errors in a box, so that a primitive's result takes 16 bytes | the same, tried twice | | |
| Tier 2 inlines primitives with effects | the same | | What stays called in those programs is `apply`, and procedures with a loop |
| Code that keeps leaving what was put in line is compiled again after 32 times (`conform`) | 0.1% fewer instructions | | It left 512 times in place of 1,664. What the JIT puts in line matters more, and that is up to chance |
| **Compiler** | | | |
| Without the optimization passes | programs 1.16x, compiling 0.5x | | Each pass alone earns what it takes |
| A repeated call of a pure procedure is made once | 0.95x at best for `compiler`, the others the same | | Of 80,000 calls looked at, nearly every repeated one has an effect |
| Whole-program optimization of the binary | 0.98x | the same | Builds take four times as long |
