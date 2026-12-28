# Milestone 1: results

Status: done. Measured 2026-12-06 on a 4-core Xeon VM (2.1 GHz), Guile 3.0.9.

## What runs

`rvm FILE.scm` runs stock Guile as the front end (`export/export.scm`), then
loads the lowered CPS into the Rust VM (`rvm/`), compiles it to register
bytecode, and runs it.

Supported: fixnums, flonums (including Guile's unboxed f64/s64/u64 ops),
booleans, chars, strings, symbols, pairs, vectors, closures, known and
unknown calls, guaranteed tail calls (including through `apply`), multiple
values, rest and optional arguments, `case-lambda`, top-level defines and
`set!`, macros (expanded by Guile), and about 130 primitive procedures.
`map` and `for-each` are written in Scheme (`runtime/prelude.scm`).

Not yet: GC (objects are never freed), bignums, exact rationals, prompts,
call/cc, dynamic-wind, exceptions you can catch, ports, hash tables, structs,
modules, keyword arguments, `eval`. Each one fails loudly, not silently.

## How Guile's layout-specific CPS is handled

Guile's tree-il to CPS conversion bakes in Guile's heap layout. Two fixes:

1. `export.scm` removes Guile's primcall converters for pairs, vectors,
   boxes, strings, structs and chars. Those become plain primcalls
   (`car`, `vector-ref`, ...) that the VM implements with its own layout.
2. Closure conversion still emits raw memory ops, but each one carries a
   kind annotation such as `(closure . 2)`. The compiler maps those to
   closure, environment, and variable operations and ignores header-word
   writes. No Guile tag bits survive into the VM.

## Differential tests

`tests/run-diff.sh` (now `./lab prove`) ran every `tests/diff/*.scm` on stock Guile and on rvm and
compared stdout and exit status. Result: 29 of 29 match, including three
error cases (wrong-type `car`, unbound variable, `error`). Float printing
matches Guile's notation rules, which were checked against Guile.

## Speed (wall clock, seconds, `bench/run.sh`)

| bench   | Guile JIT | Guile, no JIT | rvm  |
|---------|-----------|---------------|------|
| fib 35  | 0.23      | 0.82          | 0.53 |
| tak     | 0.47      | 1.59          | 1.20 |
| nqueens | 0.36      | 0.91          | 0.88 |
| fpsum   | 0.42      | 1.49          | 1.85 |
| sieve   | 1.62      | 3.23          | 1.70 |

Runs vary by about 10%. rvm times exclude Guile's compile step.

Reading: rvm beats Guile's bytecode interpreter on call-heavy code (fib, tak)
and the sieve, roughly ties on nqueens, and loses on the float loop. Guile's JIT is
2 to 4 times faster than rvm everywhere. Without a GC, allocation-heavy
benchmarks also skip the cost of collection, which flatters rvm.

Known costs: 40-byte instructions, a plain `match` dispatch loop, double
dispatch for less common ops, and one slot per CPS variable with no reuse.

## Next

- Milestone 2: prompts, call/cc, dynamic-wind, catchable exceptions, and
  MMTk with precise stack maps.
- Interpreter tuning, as a separate measured step: 16-byte instructions,
  slot reuse, superinstructions for the hot loop shapes.
