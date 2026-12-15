#!/bin/bash
# Run one file of Guile's test-suite N times (default 2000), JOBS at a
# time, each with a 120 s limit; report runs that hung (timeout) or whose
# pass lines differ from the first run's.
# Usage: tests/stress/suite-repeat.sh [N] [NAME.test] (default threads.test)
cd "$(dirname "$0")/../.." || exit 2
n=${1:-2000}
t=${2:-threads.test}
out=${OUT:-/tmp/rvm-repeat-${t%.test}}
rm -rf "$out"; mkdir -p "$out"
tests/guile-suite/run.sh "$out/ref" rvm "$t" >/dev/null 2>&1
grep '^PASS' "$out/ref/$t.out" | sort >"$out/ref.pass"
seq "$n" | xargs -P "${JOBS:-8}" -I{} sh -c '
  GT_TIMEOUT=120 tests/guile-suite/run.sh '"$out"'/r{} rvm '"$t"' >/dev/null 2>&1
  st=$(cut -d" " -f2 '"$out"'/r{}/'"$t"'.status)
  if [ "$st" != 0 ] || ! grep "^PASS" '"$out"'/r{}/'"$t"'.out | sort | cmp -s - '"$out"'/ref.pass; then
    echo "run {}: status $st"
  else
    rm -rf '"$out"'/r{}
  fi' | tee "$out/bad.log"
bad=$(grep -c "^run" "$out/bad.log")
echo "$n runs of $t, $bad bad ($(wc -l <"$out/ref.pass") pass lines each)"
[ "$bad" -eq 0 ]
