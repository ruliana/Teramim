#!/bin/bash
# Run a parallel program under N scheduler seeds (default 200), JOBS at a
# time, with a fork promoted at every poll and a local collection at
# every poll (or every RVM_LOCAL_GC_STRESS polls); each run must print what
# a plain run prints.
#   tests/stress/par-seeds.sh tests/stress/abandoned-forks.scm [N]
cd "$(dirname "$0")/../.." || exit 2
RVM=${RVM:-rvm/target/release/tera}
prog=$1 n=${2:-200}
# A first run says that it installs its image: not in the output to compare.
"$RVM" -c 1 >/dev/null 2>&1
want=$("$RVM" "$prog" 2>&1) || { echo "plain run failed: $want"; exit 1; }
export RVM prog want RVM_HEARTBEAT_US=0 RVM_LOCAL_GC_STRESS=${RVM_LOCAL_GC_STRESS:-1}
seq "$n" | xargs -P "${JOBS:-4}" -I{} sh -c \
  'out=$(RVM_SCHED_SEED={} timeout 120 "$RVM" "$prog" 2>&1); s=$?; [ "$s" = 0 ] && [ "$out" = "$want" ] || echo "seed {}: exit $s: $out"' \
  >/tmp/par-seeds.log
bad=$(grep -c "^seed" /tmp/par-seeds.log)
head -40 /tmp/par-seeds.log
echo "$prog: $n seeds, $bad bad"
[ "$bad" -eq 0 ]
