#!/bin/bash
# Run Guile's test-suite on rvm (or on Guile, for the reference).
# Usage: tests/guile-suite/run.sh OUTDIR [guile|rvm] [NAME.test...]
# Env: GUILE_SRC (Guile 3.0.12 source tree; fetch.sh unpacks one),
#      JOBS (parallel files, default nproc), GT_TIMEOUT (seconds per file,
#      default 300), RVM (binary), FAIL_FAST (1: compare each file as
#      it ends and start no more files after the first regression; the
#      comparisons are in OUTDIR/NAME.cmp, OUTDIR/STOP marks the stop),
#      GT_COMPILED (1: compile the test files; default: evaluate them).
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
out=${1:?usage: run.sh OUTDIR [guile|rvm] [NAME.test...]}
impl=${2:-rvm}
shift; [ $# -gt 0 ] && shift
src=${GUILE_SRC:-$root/tests/guile-suite/src/guile-3.0.12}
tests=$src/test-suite/tests
[ -d "$tests" ] || { echo "no Guile source at $src (run fetch.sh)" >&2; exit 2; }
mkdir -p "$out"
out=$(cd "$out" && pwd)
if [ $# -eq 0 ]; then
  set -- $(cd "$tests" && ls *.test)
fi
export GUILE_LOAD_PATH="$here/lib:$src/test-suite"
export LANG=C.UTF-8 LC_ALL=C.UTF-8
RVM=${RVM:-$root/rvm/target/release/tera}
# Each file runs with HOME set to its own temporary directory: resolve
# rvm's code cache here, from the caller's environment, or every file
# would recompile rvm's compiler into an empty cache.
export RVM_CACHE=${RVM_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/rvm}
timeout_s=${GT_TIMEOUT:-300}
rm -f "$out/STOP"
one() {
  name=$1
  [ -e "$out/STOP" ] && return
  tmp=$(mktemp -d /tmp/gt-XXXXXX)
  start=$(date +%s.%N)
  # The test file runs in the evaluator, as `check-guile' runs it, or
  # compiled (GT_COMPILED=1): Guile's compiler and its evaluator
  # disagree on some lines, so each way has its own reference.
  if [ -z "${GT_COMPILED:-}" ]; then
    export GUILE_AUTO_COMPILE=0
  fi
  if [ "$impl" = guile ]; then
    cmd=(guile "$here/driver.scm" "$tests" "$name")
  else
    cmd=("$RVM" "$here/driver.scm" "$tests" "$name")
  fi
  # Each file runs in its own temporary directory, as data-file-name
  # expects, with stdin closed.
  ( cd "$tmp" && GT_TMP="$tmp" GT_SUITE="$tests" TEST_SUITE_DIR="$src/test-suite" GT_SRCDIR="$src" HOME="$tmp" \
      timeout -k 10 "$timeout_s" "${cmd[@]}" </dev/null >"$out/$name.out" 2>"$out/$name.err" )
  status=$?
  end=$(date +%s.%N)
  printf '%s %s %.1f\n' "$name" "$status" "$(echo "$end - $start" | bc)" >"$out/$name.status"
  rm -rf "$tmp"
  if [ -n "${FAIL_FAST:-}" ]; then
    python3 "$here/gsuite.py" compare "$here/reference.txt" "$out" \
      --known "$here/known-differences.txt" --files "$name" >"$out/$name.cmp" 2>&1 || echo "$name" >>"$out/STOP"
  fi
}
export -f one
export here src tests out impl RVM timeout_s GT_COMPILED
printf '%s\n' "$@" | xargs -P "${JOBS:-$(nproc)}" -I{} bash -c 'one "$@"' _ {}
cat "$out"/*.status 2>/dev/null | sort >"$out/status.txt"
sort -k3 -rn "$out/status.txt" | awk '{ print "time " $3 " " $1 }'
awk '$2 == 124 || $2 == 137 { print "TIMEOUT " $1 }' "$out/status.txt"
