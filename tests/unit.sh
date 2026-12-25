#!/bin/sh
# The unit and property tests, each with its time.
# Usage: tests/unit.sh [ARGUMENT of cargo test...]
cd "$(dirname "$0")/.." || exit 2
# --report-time is unstable: the variable allows it, and only for the test
# programs (cargo would compile everything again if it saw it).
exec cargo test --release --manifest-path rvm/Cargo.toml \
  --config "target.'cfg(all())'.runner = ['env', 'RUSTC_BOOTSTRAP=1']" "$@" -- -Zunstable-options --report-time
