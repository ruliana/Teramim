#!/bin/bash
# bench/par/run.sh: speedup curves of par-map and futures, rvm vs stock
# Guile (compile-file -O3). Cores restricted with taskset; both runtimes
# size their worker pools from the affinity mask. Median of 3, seconds.
cd "$(dirname "$0")"; RVM=${RVM:-../../rvm/target/release/tera}; D=${OUT:-/tmp/par}; mkdir -p $D
export LANG=C.UTF-8
med() { sort -n | sed -n 2p; }
t() { local s=$(date +%s.%N); "$@" >/dev/null 2>&1; echo "$(date +%s.%N) - $s" | bc; }
for B in ${@:-parmap futures alloc vmap finefib}; do
  [ -f $D/$B.go ] || guile -c "(compile-file \"$PWD/$B.scm\" #:output-file \"$D/$B.go\" #:optimization-level 3)" >/dev/null 2>&1
  $RVM $B.scm >/dev/null 2>&1
  for C in 1 2 4; do
    m=$(seq 0 $((C-1)) | paste -sd,)
    g=$(for i in 1 2 3; do t timeout 120 taskset -c $m guile -c "(load-compiled \"$D/$B.go\")"; done | med)
    r=$(for i in 1 2 3; do t taskset -c $m $RVM $B.scm; done | med)
    printf "%-8s cores=%d guile %6.2f rvm %6.2f\n" $B $C $g $r
  done
done
