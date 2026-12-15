#!/bin/bash
# Run Guile's whole threads.test N times (default 2000), JOBS at a time,
# each with a 120 s limit; report runs that hung (timeout) or whose
# pass lines differ from the first run's.
cd "$(dirname "$0")/../.." || exit 2
n=${1:-2000}
out=${OUT:-/tmp/rvm-threads-test}
rm -rf "$out"; mkdir -p "$out"
tests/guile-suite/run.sh "$out/ref" rvm threads.test >/dev/null 2>&1
grep '^PASS' "$out/ref/threads.test.out" | sort >"$out/ref.pass"
seq "$n" | xargs -P "${JOBS:-8}" -I{} sh -c '
  GT_TIMEOUT=120 tests/guile-suite/run.sh '"$out"'/r{} rvm threads.test >/dev/null 2>&1
  st=$(cut -d" " -f2 '"$out"'/r{}/threads.test.status)
  if [ "$st" != 0 ] || ! grep "^PASS" '"$out"'/r{}/threads.test.out | sort | cmp -s - '"$out"'/ref.pass; then
    echo "run {}: status $st"
  else
    rm -rf '"$out"'/r{}
  fi' | tee "$out/bad.log"
bad=$(grep -c "^run" "$out/bad.log")
echo "$n runs of threads.test, $bad bad ($(wc -l <"$out/ref.pass") pass lines each)"
[ "$bad" -eq 0 ]
