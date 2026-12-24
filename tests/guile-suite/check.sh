#!/bin/sh
# The test-suite ratchet: run Guile's test-suite on rvm and fail if a
# reference pass line that is not in known-differences.txt stops
# matching.  Usage: tests/guile-suite/check.sh [OUTDIR [NAME.test...]]
# With test files, only those run and are compared: the loop while
# working on a change (CLAUDE.md).  The whole suite is CI's job.
# Env as run.sh (JOBS, GT_TIMEOUT, RVM, GUILE_SRC, FAIL_FAST).
here=$(cd "$(dirname "$0")" && pwd)
out=${1:-$(mktemp -d /tmp/gsuite-XXXXXX)}
[ $# -gt 0 ] && shift
"$here/fetch.sh" || exit 2
# Fill the code cache with rvm's compiler once, before the parallel run.
"${RVM:-$here/../../rvm/target/release/tera}" "$here/../../tools/seed.scm" >/dev/null || exit 2
GT_TIMEOUT=${GT_TIMEOUT:-300} "$here/run.sh" "$out" rvm "$@"
if [ -e "$out/STOP" ]; then
  echo "stopped at the first regression (FAIL_FAST); files not listed here did not run"
  for name in $(cat "$out/STOP"); do cat "$out/$name.cmp"; done
  exit 1
fi
# macOS: also what only the platform answers differently (see the file).
darwin=; [ "$(uname)" = Darwin ] && darwin="--known $here/known-differences-darwin.txt"
# A crash in a child process or a thread fails too, whatever test it is in:
# known-differences.txt lists answers, not crashes.
if grep -aEf "$here/../crash-lines" "$out"/*.out "$out"/*.err; then
  echo "crashed (the lines above)"; crashed=1
fi
python3 "$here/gsuite.py" compare "$here/reference.txt" "$out" \
  --known "$here/known-differences.txt" $darwin --missing "$out/missing.txt" ${1:+--files "$@"} && [ -z "$crashed" ]
