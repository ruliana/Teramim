# Teramim

## Rust VM for Guile CPS

An alternate Guile backend: stock Guile compiles Scheme to CPS, and a Rust VM
runs it. See [docs/architecture.md](docs/architecture.md) and
[docs/milestone-1.md](docs/milestone-1.md).

    cd rvm && cargo build --release
    rvm/target/release/rvm tests/diff/fib.scm
    tests/run-diff.sh      # differential tests against stock Guile
    RVM_OPT_LEVEL=2 tests/run-diff.sh   # same, at Guile -O2 (default is -O3)
    bench/run.sh           # speed vs Guile

Needs Guile 3.0.x on PATH (tested with 3.0.9).
