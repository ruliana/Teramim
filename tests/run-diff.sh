#!/bin/sh
# Differential test: run each program on stock Guile and on rvm, compare
# stdout and exit status.  Usage: tests/run-diff.sh [files...]
cd "$(dirname "$0")/.." || exit 2
RVM=${RVM:-rvm/target/release/rvm}
[ $# -eq 0 ] && set -- tests/diff/*.scm
tmp=$(mktemp -d)
# A fresh cache: each program runs twice, compiled (cold) and from the
# compiled-code cache (warm); both must match Guile.
export RVM_CACHE="$tmp/cache"
pass=0; fail=0
for f in "$@"; do
  # Compare against compiled Guile (-O2, as rvm runs it): the evaluator
  # and the compiler disagree in places (docs/guile-bugs.md).
  # (guild is in guile-3.0-dev; compile through guile itself.)
  if [ -f "$f.expected" ]; then
    # rvm-only behavior: the expected output is recorded.
    cp "$f.expected" "$tmp/expected"; e1=0
  else
    guile --no-auto-compile -c "(use-modules (system base compile)) (compile-file \"$f\" #:output-file \"$tmp/prog.go\" #:optimization-level 2)" >/dev/null 2>&1
    # Guile's futures can deadlock (docs/guile-bugs.md): limit and retry.
    for try in 1 2 3 4 5; do
      timeout 120 guile --no-auto-compile -c "(load-compiled \"$tmp/prog.go\")" "$f" >"$tmp/expected" 2>/dev/null; e1=$?
      [ $e1 -ne 124 ] && break
    done
  fi
  # Cold runs may export Guile's compiler (compile.scm): allow time.
  timeout 600 "$RVM" "$f" >"$tmp/actual" 2>"$tmp/err"; e2=$?
  timeout 60 "$RVM" "$f" >"$tmp/warm" 2>>"$tmp/err"; e3=$?
  if cmp -s "$tmp/expected" "$tmp/actual" && [ $e1 -eq $e2 ] \
     && cmp -s "$tmp/expected" "$tmp/warm" && [ $e1 -eq $e3 ]; then
    pass=$((pass+1))
  else
    fail=$((fail+1))
    echo "FAIL $f (guile exit $e1, rvm exit $e2, warm $e3)"
    diff "$tmp/expected" "$tmp/actual" | head -10
    diff "$tmp/expected" "$tmp/warm" | head -10
    head -3 "$tmp/err"
  fi
done
rm -rf "$tmp"
echo "$pass passed, $fail failed"
[ $fail -eq 0 ]
