#!/bin/sh
# Wall-clock time: stock Guile (JIT on), Guile bytecode interpreter only
# (JIT off), and rvm. rvm runs pre-exported CPS so Guile's compile time
# is excluded. Guile runs auto-compiled .go files (warmed first).
cd "$(dirname "$0")" || exit 2
RVM=../rvm/target/release/rvm
t() { s=$(date +%s.%N); "$@" >/dev/null 2>&1; e=$(date +%s.%N); echo "$e - $s" | bc; }
printf "%-10s %10s %12s %10s\n" bench guile-jit guile-nojit rvm
for f in ${@:-fib tak nqueens fpsum sieve}; do
  guile $f.scm >/dev/null 2>&1   # warm the .go cache
  GUILE_AUTO_COMPILE=0 guile ../export/export.scm ../runtime/prelude.scm $f.scm > /tmp/$f.cps 2>/dev/null
  a=$(t guile $f.scm)
  b=$(GUILE_JIT_THRESHOLD=-1 t guile $f.scm)
  c=$(t $RVM --cps /tmp/$f.cps)
  printf "%-10s %10.2f %12.2f %10.2f\n" $f $a $b $c
done
