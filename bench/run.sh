#!/bin/sh
# Wall-clock time: stock Guile (JIT on), Guile bytecode interpreter only
# (JIT off), and rvm. Both run warmed caches (Guile's .go files, rvm's
# exported CPS), so Guile's compile time is excluded. Both include their
# boot time; rvm-boot is rvm's time for an empty program.
cd "$(dirname "$0")" || exit 2
RVM=../rvm/target/release/tera
t() { s=$(date +%s.%N); "$@" >/dev/null 2>&1; e=$(date +%s.%N); echo "$e - $s" | bc; }
echo '#t' > /tmp/rvm-empty.scm; $RVM /tmp/rvm-empty.scm
echo "rvm-boot $(t $RVM /tmp/rvm-empty.scm)"
printf "%-10s %10s %12s %10s\n" bench guile-jit guile-nojit rvm
for f in ${@:-fib tak nqueens fpsum sieve}; do
  guile $f.scm >/dev/null 2>&1   # warm the .go cache
  $RVM $f.scm >/dev/null 2>&1          # warm the export cache
  a=$(t guile $f.scm)
  b=$(GUILE_JIT_THRESHOLD=-1 t guile $f.scm)
  c=$(t $RVM $f.scm)
  printf "%-10s %10.2f %12.2f %10.2f\n" $f $a $b $c
done
