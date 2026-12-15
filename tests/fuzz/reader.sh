#!/bin/sh
# Fuzz the reader against stock Guile (docs/final-push.md, M12 step 4):
# the same almost-valid texts go through `read' on both; data, errors
# and positions must be the same.  Needs guile.
# Usage: tests/fuzz/reader.sh [SECONDS [SEED]]   (default 60 s; TERA
# names the binary)
cd "$(dirname "$0")/../.." || exit 2
TERA=${TERA:-$PWD/rvm/target/release/tera}
secs=${1:-60}
seed=${2:-$(date +%s)}
export LANG=C.UTF-8 LC_ALL=C.UTF-8
work=$(mktemp -d /tmp/tera-fuzz-reader-XXXXXX)
end=$(( $(date +%s) + secs ))
n=0; fail=0
echo "reader fuzz: seed $seed, $secs s"
while [ "$(date +%s)" -lt "$end" ]; do
  n=$((n + 1)); s=$((seed + n))
  python3 tests/fuzz/reader-gen.py 2000 "$s" >"$work/in"
  guile --no-auto-compile tests/fuzz/reader.scm "$work/in" >"$work/guile.out" 2>"$work/guile.err"; g=$?
  timeout 600 "$TERA" tests/fuzz/reader.scm "$work/in" >"$work/tera.out" 2>"$work/tera.err"; t=$?
  # Lines where Guile's own answer is a bug of Guile (reader-guile-bugs.txt:
  # patterns over Guile's output) are compared no further.
  grep -a -n -f tests/fuzz/reader-guile-bugs.txt "$work/guile.out" | cut -d: -f1 | sed 's/$/d/' >"$work/skip.sed"
  sed -i -f "$work/skip.sed" "$work/guile.out"; sed -i -f "$work/skip.sed" "$work/tera.out"
  if [ $g -ne $t ] || ! cmp -s "$work/guile.out" "$work/tera.out"; then
    fail=$((fail + 1))
    echo "FAIL seed $s: guile exit $g, tera exit $t"
    diff -a "$work/guile.out" "$work/tera.out" | head -6
    tail -2 "$work/tera.err"
    mkdir -p "$work/failures" && cp "$work/in" "$work/failures/in-$s"
  fi
done
echo "reader fuzz: $n rounds of 2000 texts, $fail failures"
if [ $fail -eq 0 ]; then rm -rf "$work"; else echo "kept: $work/failures"; exit 1; fi
