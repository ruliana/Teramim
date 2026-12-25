#!/bin/sh
# Differential test: run each program on stock Guile and on rvm, compare
# stdout and exit status.  Usage: tests/run-diff.sh [files...]
# RECORD=1: only record Guile's output and exit status in
# tests/diff/recorded (for machines without Guile).  DIFF_RECORDED=1:
# compare against those recordings instead of running Guile.
# Prints the time of each program, cold and warm runs together, and of Guile's.
cd "$(dirname "$0")/.." || exit 2
RVM=${RVM:-rvm/target/release/tera}
# One locale on every machine: it decides the encoding of the output.
export LANG=C.UTF-8 LC_ALL=C.UTF-8
[ $# -eq 0 ] && set -- tests/diff/*.scm
tmp=$(mktemp -d)
# JOBS (default: the processors) runs share the files, each with a cache
# of its own.
JOBS=${JOBS:-$(getconf _NPROCESSORS_ONLN)}
[ "$JOBS" -le $# ] || JOBS=$#
if [ "$JOBS" -gt 1 ]; then
  for i in $(seq "$JOBS"); do
    JOBS=1 "$0" $(printf '%s\n' "$@" | awk -v n="$JOBS" -v i="$i" 'NR % n == i % n') >"$tmp/$i" 2>&1 &
  done
  wait
  cat "$tmp"/* | grep '^time ' | sort -k2 -rn
  cat "$tmp"/* | grep -v -e '^time ' -e '^[0-9]* passed, [0-9]* failed$'
  # A run that ended early has no total: that is a failure too.
  cat "$tmp"/* | awk -v n="$JOBS" '/^[0-9]+ passed, [0-9]+ failed$/ { runs++; pass += $1; fail += $3 }
    END { print pass+0 " passed, " fail+0 " failed"; if (runs != n) print n - runs " runs ended early"; exit runs != n || fail > 0 }'
  status=$?
  rm -rf "$tmp"
  exit $status
fi
# A fresh cache: each program runs twice, compiled (cold) and from the
# compiled-code cache (warm); both must match Guile.
export RVM_CACHE="$tmp/cache"
. tests/times.sh
pass=0; fail=0
for f in "$@"; do
  # Compare against compiled Guile (-O2, as rvm runs it): the evaluator
  # and the compiler disagree in places (docs/guile-bugs.md).
  # (guild is in guile-3.0-dev; compile through guile itself.)
  rec="tests/diff/recorded/$(basename "$f").out"
  # The C library's own data differs on macOS (Apple's locales, libm's last
  # digits): what a program prints there is recorded in recorded-darwin.
  darwin=
  if [ "$(uname)" = Darwin ] && [ -f "tests/diff/recorded-darwin/$(basename "$f").out" ]; then
    darwin=1; rec="tests/diff/recorded-darwin/$(basename "$f").out"
  fi
  if [ -z "$darwin" ] && [ -f "$f.expected" ]; then
    # rvm-only behavior: the expected output is recorded.
    cp "$f.expected" "$tmp/expected"; e1=0
  elif [ -n "$DIFF_RECORDED" ] || [ -n "$darwin" ]; then
    # No Guile on this machine: Guile's output recorded by --record.
    [ -f "$rec" ] || { echo "no recorded output for $f"; fail=$((fail+1)); continue; }
    tail -n +2 "$rec" >"$tmp/expected"; e1=$(head -1 "$rec")
  else
    guile --no-auto-compile -c "(use-modules (system base compile)) (compile-file \"$f\" #:output-file \"$tmp/prog.go\" #:optimization-level 2)" >/dev/null 2>&1
    # Guile's futures can deadlock (docs/guile-bugs.md) or, rarely, crash:
    # limit and retry (124 is the limit, more is a signal).  The longest
    # program takes about 5 s: the limit grows for a slow machine.
    for try in 1 2 3 4 5; do
      timeout $((20 * try)) guile --no-auto-compile -c "(load-compiled \"$tmp/prog.go\")" "$f" >"$tmp/expected" 2>/dev/null; e1=$?
      [ $e1 -lt 124 ] && break
    done
    lap "$f (Guile)"
  fi
  if [ -n "$RECORD" ]; then
    [ -f "$f.expected" ] || { mkdir -p tests/diff/recorded; { echo $e1; cat "$tmp/expected"; } >"$rec"; }
    continue
  fi
  # Every program needs a recording, or the machines without Guile fail.
  # (Not compared here: Guile's output for locale and encoding programs
  # differs between machines.)
  if [ ! -f "$f.expected" ] && [ ! -f "$rec" ]; then
    fail=$((fail+1)); echo "FAIL $f: no recording (RECORD=1 $0 $f)"; continue
  fi
  # Cold runs may export Guile's compiler (compile.scm): allow time.
  timeout 600 "$RVM" "$f" >"$tmp/actual" 2>"$tmp/err"; e2=$?
  # WARM=N: that many warm runs, up to the first bad one, for programs
  # whose failures depend on timing.
  for run in $(seq "${WARM:-1}"); do
    timeout 60 "$RVM" "$f" >"$tmp/warm" 2>>"$tmp/err"; e3=$?
    [ $e3 -eq $e1 ] && cmp -s "$tmp/expected" "$tmp/warm" || break
  done
  lap "$f"
  if cmp -s "$tmp/expected" "$tmp/actual" && [ $e1 -eq $e2 ] \
     && cmp -s "$tmp/expected" "$tmp/warm" && [ $e1 -eq $e3 ] \
     && ! grep -aEf tests/crash-lines "$tmp/err" "$tmp/actual" "$tmp/warm"; then
    pass=$((pass+1))
  else
    fail=$((fail+1))
    echo "FAIL $f (guile exit $e1, rvm exit $e2, warm $e3 in run $run)"
    diff "$tmp/expected" "$tmp/actual" | head -10
    diff "$tmp/expected" "$tmp/warm" | head -10
    tail -20 "$tmp/err"
  fi
done
rm -rf "$tmp"
echo "$pass passed, $fail failed"
[ $fail -eq 0 ]
