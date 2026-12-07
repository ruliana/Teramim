#!/bin/sh
# Differential test: run each program on stock Guile and on rvm, compare
# stdout and exit status.  Usage: tests/run-diff.sh [files...]
cd "$(dirname "$0")/.." || exit 2
RVM=${RVM:-rvm/target/release/rvm}
[ $# -eq 0 ] && set -- tests/diff/*.scm
tmp=$(mktemp -d)
pass=0; fail=0
for f in "$@"; do
  # Compare against compiled Guile (-O2, as rvm runs it): the evaluator
  # and the compiler disagree in places (docs/guile-bugs.md).
  # (guild is in guile-3.0-dev; compile through guile itself.)
  guile --no-auto-compile -c "(use-modules (system base compile)) (compile-file \"$f\" #:output-file \"$tmp/prog.go\" #:optimization-level 2)" >/dev/null 2>&1
  guile --no-auto-compile -c "(load-compiled \"$tmp/prog.go\")" "$f" >"$tmp/expected" 2>/dev/null; e1=$?
  timeout 60 "$RVM" "$f" >"$tmp/actual" 2>"$tmp/err"; e2=$?
  if cmp -s "$tmp/expected" "$tmp/actual" && [ $e1 -eq $e2 ]; then
    pass=$((pass+1))
  else
    fail=$((fail+1))
    echo "FAIL $f (guile exit $e1, rvm exit $e2)"
    diff "$tmp/expected" "$tmp/actual" | head -10
    head -3 "$tmp/err"
  fi
done
rm -rf "$tmp"
echo "$pass passed, $fail failed"
[ $fail -eq 0 ]
