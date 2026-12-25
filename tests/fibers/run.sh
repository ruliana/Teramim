#!/bin/sh
# The Fibers library's own test-suite, run against the (fibers) bundled
# in runtime/lib.  The tests are LGPL-3+ like the library but are not
# shipped: they are fetched at the commit the bundled copy comes from
# (runtime/lib/fibers/README).  Usage: tests/fibers/run.sh [TEST...]
# (names without .scm; default: all).  FIBERS_REPEAT=N runs each N times.
# The *.patch files here fix races in the tests themselves; they are
# applied when the tests are fetched.
cd "$(dirname "$0")/../.." || exit 2
RVM=${RVM:-$PWD/rvm/target/release/tera}
COMMIT=f08253bafc3026408185227f3d2e753a9493484e
src=${FIBERS_SRC:-/tmp/fibers-$COMMIT-patched}
if [ ! -d "$src/tests" ]; then
  rm -rf "$src.tmp" && mkdir -p "$src.tmp" &&
  git -C "$src.tmp" init -q &&
  git -C "$src.tmp" fetch -q --depth 1 https://github.com/wingo/fibers.git $COMMIT &&
  git -C "$src.tmp" checkout -q FETCH_HEAD &&
  git -C "$src.tmp" apply "$PWD"/tests/fibers/*.patch &&
  mv "$src.tmp" "$src" || exit 2
fi
[ $# -eq 0 ] && set -- $(cd "$src/tests" && ls *.scm | sed 's/\.scm$//')
export LANG=C.UTF-8 LC_ALL=C.UTF-8
out=${FIBERS_OUT:-/tmp/fibers-tests}; mkdir -p "$out"
. tests/times.sh
pass=0; fail=0; skip=0
for t in "$@"; do
  i=0
  while [ $i -lt "${FIBERS_REPEAT:-1}" ]; do
    i=$((i+1))
    timeout 600 "$RVM" "$src/tests/$t.scm" >"$out/$t.out" 2>&1; rc=$?
    lap "fibers $t"
    case $rc in
      0) pass=$((pass+1)) ;;
      77) skip=$((skip+1)); break ;;
      *) fail=$((fail+1)); echo "FAIL $t (exit $rc, run $i)"; tail -20 "$out/$t.out"; break ;;
    esac
  done
done
echo "$pass passed, $fail failed, $skip skipped"
[ $fail -eq 0 ]
