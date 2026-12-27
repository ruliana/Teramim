#!/bin/bash
# The deterministic scheduler (`seed=N`, rvm/src/interp/schedule.rs):
# each seed must print the same thing on every run, and the seeds must
# not all print the same thing (the schedule really changes).
#   tests/stress/det-replay.sh [PROGRAM] [SEEDS] [RUNS]
cd "$(dirname "$0")/../.." || exit 2
RVM=${RVM:-rvm/target/release/tera}
prog=${1:-tests/stress/det-order.scm} seeds=${2:-8} runs=${3:-4}
"$RVM" "$prog" >/dev/null || exit 2
bad=0; all=""
for s in $(seq "$seeds"); do
  sums=$(for r in $(seq "$runs"); do RVM_SCHEDULE=seed=$s timeout 120 "$RVM" "$prog" 2>&1 | md5sum | cut -c1-12; done | sort -u)
  n=$(echo "$sums" | wc -l)
  [ "$n" -eq 1 ] || { echo "seed $s: $n different outputs in $runs runs"; bad=$((bad+1)); }
  all="$all $sums"
done
distinct=$(echo $all | tr ' ' '\n' | sort -u | wc -l)
echo "$prog: $seeds seeds x $runs runs, $bad not replayed, $distinct distinct schedules"
[ "$bad" -eq 0 ] && [ "$distinct" -gt 1 ]
