#!/bin/sh
# The test-suite ratchet: run Guile's test-suite on rvm and fail if a
# reference pass line that is not in known-differences.txt stops
# matching.  Usage: tests/guile-suite/check.sh [OUTDIR]
# Env as run.sh (JOBS, GT_TIMEOUT, RVM, GUILE_SRC).
here=$(cd "$(dirname "$0")" && pwd)
out=${1:-$(mktemp -d /tmp/gsuite-XXXXXX)}
"$here/fetch.sh" || exit 2
# Fill the code cache with rvm's compiler once, before the parallel run.
"${RVM:-$here/../../rvm/target/release/rvm}" "$here/../../tools/seed.scm" >/dev/null || exit 2
GT_TIMEOUT=${GT_TIMEOUT:-300} "$here/run.sh" "$out" rvm
python3 "$here/gsuite.py" compare "$here/reference.txt" "$out" \
  --known "$here/known-differences.txt" --missing "$out/missing.txt"
