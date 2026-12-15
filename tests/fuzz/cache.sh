#!/bin/sh
# Fuzz the code cache (docs/final-push.md, M12 step 4).
#
# Part 1, damage: break one cache file (bit flips, truncation, zeroed
# blocks, ...), then run a program. Every cache file ends with a
# checksum, so the run must print what it always prints and exit 0: the
# damaged entry is rebuilt.
#
# Part 2, decoders: damage the content of an entry and give it a correct
# checksum, then `tera --cache verify`: the compiled-code decoder and
# the CPS reader and parser must accept or refuse it, never crash.
#
# Usage: tests/fuzz/cache.sh [SECONDS [SEED]]   (default 60 s; TERA names
# the binary: an installed one rebuilds without Guile, from its image)
cd "$(dirname "$0")/../.." || exit 2
TERA=${TERA:-$PWD/rvm/target/release/tera}
secs=${1:-60}
seed=${2:-$(date +%s)}
export LANG=C.UTF-8 LC_ALL=C.UTF-8
work=$(mktemp -d /tmp/tera-fuzz-cache-XXXXXX)
export RVM_CACHE=$work/cache
cat >"$work/prog.scm" <<'X'
(use-modules (srfi srfi-1) (ice-9 match))
(define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
(define-syntax-rule (twice x) (* 2 x))
(match (list (fib 20) (fold + 0 (iota 100)) (twice 21))
  ((a b c) (format #t "~a ~a ~a ~s\n" a b c (eval '(let loop ((i 0)) (if (< i 10) (loop (+ i 1)) i)) (current-module)))))
X
want="6765 4950 42 10"
run() { timeout 900 "$TERA" "$work/prog.scm" 2>"$work/err"; }
got=$(run) || { echo "the program fails before any damage"; cat "$work/err"; exit 2; }
[ "$got" = "$want" ] || { echo "the program prints '$got' before any damage"; exit 2; }
cp -R "$RVM_CACHE" "$work/pristine"
end=$(( $(date +%s) + secs ))
n=0; fail=0
echo "cache fuzz: seed $seed, $secs s"
while [ "$(date +%s)" -lt "$end" ]; do
  n=$((n + 1)); s=$((seed + n))
  # Part 1: one to three damaged files, then a run.
  files=$(ls "$RVM_CACHE" | python3 -c "import random,sys; r=random.Random($s); l=sys.stdin.read().split(); print(' '.join(r.sample(l, min(len(l), r.choice([1,1,1,2,3])))))")
  kinds=
  for f in $files; do kinds="$kinds $f:$(python3 tests/fuzz/mutate.py "$RVM_CACHE/$f" "$s")"; done
  got=$(run); st=$?
  if [ $st -ne 0 ] || [ "$got" != "$want" ]; then
    fail=$((fail + 1))
    echo "FAIL damage (seed $s:$kinds): exit $st, printed '$got'"; head -5 "$work/err"
    mkdir -p "$work/failures" && cp -R "$RVM_CACHE" "$work/failures/damage-$s"
    rm -rf "$RVM_CACHE"; cp -R "$work/pristine" "$RVM_CACHE"
  fi
  # Part 2: twenty sealed mutants of small entries per round, one verify.
  rm -rf "$work/v"; mkdir "$work/v"
  for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
    f=$(ls -S "$work/pristine" | grep -e '\.rvc$' -e '\.cps$' | python3 -c "import random,sys; r=random.Random($s*100+$i); l=sys.stdin.read().split(); print(r.choice(l[len(l)//3:]))")
    cp "$work/pristine/$f" "$work/v/$i-$f"
    python3 tests/fuzz/mutate.py --sealed "$work/v/$i-$f" "$((s * 100 + i))" >/dev/null
  done
  cp -R "$work/v" "$work/v-in"
  RVM_CACHE=$work/v timeout 300 "$TERA" --cache verify >"$work/verify.out" 2>"$work/verify.err"; st=$?
  if [ $st -ne 0 ]; then
    fail=$((fail + 1))
    echo "FAIL decoders (seed $s): --cache verify exit $st"; tail -5 "$work/verify.err"
    mkdir -p "$work/failures" && cp -R "$work/v-in" "$work/failures/decode-$s"
  fi
  rm -rf "$work/v-in"
done
echo "cache fuzz: $n rounds, $fail failures"
if [ $fail -eq 0 ]; then rm -rf "$work"; else echo "kept: $work/failures"; exit 1; fi
