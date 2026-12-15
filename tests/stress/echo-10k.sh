#!/bin/sh
# A fibers echo server holding N connections at once (default 10,000):
# the client opens them all, then sends M lines on each and checks the
# echoes.  Both sides are tera.  Usage: tests/stress/echo-10k.sh [N] [M]
cd "$(dirname "$0")/../.." || exit 2
RVM=${RVM:-rvm/target/release/tera}
n=${1:-10000}; m=${2:-10}; port=${ECHO_PORT:-17311}
ulimit -n $((n + 1000)) 2>/dev/null || { echo "need $((n + 1000)) file descriptors"; exit 2; }
log=$(mktemp)
"$RVM" tests/stress/echo-server.scm $port >"$log" 2>&1 &
server=$!
i=0
until grep -q listening "$log"; do
  i=$((i+1)); [ $i -gt 600 ] && { echo "server did not start"; cat "$log"; kill $server; exit 1; }
  sleep 0.5
done
timeout 600 "$RVM" tests/stress/echo-client.scm $port $n $m &
client=$!
# Killed from outside: take both programs along.
trap 'kill $client $server 2>/dev/null; exit 143' INT TERM
wait $client; rc=$?
kill $server 2>/dev/null; wait $server 2>/dev/null
[ $rc -eq 0 ] || { echo "client failed (exit $rc); server log:"; tail -20 "$log"; }
rm -f "$log"
exit $rc
