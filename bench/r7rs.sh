#!/bin/bash
# bench/r7rs.sh BENCH: one r7rs-benchmarks program under stock Guile
# (compile-file -O3, as the suite's own `bench' script) and rvm (level 3,
# warm code cache). Prints wall seconds and whether each printed its
# result line. R7RS=checkout of ecraven/r7rs-benchmarks, OUT=scratch dir.
# Run all: echo $NAMES | tr ' ' '\n' | xargs -P 2 -I{} bench/r7rs.sh {}
B=$1; R=${R7RS:-/tmp/src/r7rs-benchmarks}; D=${OUT:-/tmp/r7}; mkdir -p $D
RVM=${RVM:-$(cd "$(dirname "$0")/.." && pwd)/rvm/target/release/tera}
cat $R/src/Guile3-prelude.scm $R/src/$B.scm $R/src/common.scm $R/src/common-postlude.scm > $D/$B.scm
export LANG=C.UTF-8
cd $R && mkdir -p outputs
[ -f $D/$B.go ] || guile -c "(compile-file \"$D/$B.scm\" #:output-file \"$D/$B.go\" #:optimization-level 3)" >/dev/null 2>&1
now() { date +%s.%N; }
if [ -z "$NOGUILE" ]; then
s=$(now); timeout 300 guile -c "(load-compiled \"$D/$B.go\")" < inputs/$B.input > $D/$B.guile.out 2>&1; e=$(now)
g=$(echo "$e - $s" | bc); gok=$(grep -c CSVLINE $D/$B.guile.out)
else g=0; gok=-; fi
RVM_OPT_LEVEL=${LEVEL:-3} timeout 300 $RVM $D/$B.scm < inputs/$B.input >/dev/null 2>&1
s=$(now); RVM_OPT_LEVEL=${LEVEL:-3} timeout 300 $RVM $D/$B.scm < inputs/$B.input > $D/$B.rvm.out 2>&1; rc=$?; e=$(now)
r=$(echo "$e - $s" | bc); rok=$(grep -c CSVLINE $D/$B.rvm.out)
printf "%-11s guile %7.2f ok=%s  rvm %7.2f ok=%s rc=%s\n" $B $g $gok $r $rok $rc
