#!/bin/bash
# Run tests/stress/join-tick.scm N times (default 2000), JOBS at a time,
# each with a 30 s limit, under RVM_LOCAL_GC_STRESS when set. Prints the
# number of runs that hung or failed.
cd "$(dirname "$0")/../.." || exit 2
RVM=${RVM:-rvm/target/release/rvm}
n=${1:-2000}
"$RVM" tests/stress/join-tick.scm >/dev/null   # warm the cache
seq "$n" | xargs -P "${JOBS:-8}" -I{} sh -c \
  'out=$(timeout 30 '"$RVM"' tests/stress/join-tick.scm 2>&1); s=$?; [ "$s" = 0 ] && [ "$out" = ok ] || echo "run {}: exit $s: $out"' \
  | tee /tmp/threads-hang.log
bad=$(grep -c "^run" /tmp/threads-hang.log)
echo "$n runs, $bad bad"
[ "$bad" -eq 0 ]
