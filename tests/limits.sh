#!/bin/sh
# Teramim where the system has no more of something: threads, memory,
# address space (Linux). Each program must go on, or get an error that
# it can catch.
# Usage: tests/limits.sh PREFIX     (PREFIX holds bin/tera; as root)
cd "$(dirname "$0")/.." || exit 2
tera=${1:?usage: tests/limits.sh PREFIX}/bin/tera
export LANG=C.UTF-8 LC_ALL=C.UTF-8
tmp=$(mktemp -d /tmp/tera-limits-XXXXXX)
chmod 755 "$tmp"
export RVM_CACHE=$tmp/cache
fail=0
. tests/times.sh
# (Compiling a program takes processes of its own.)
"$tera" tests/limits/threads.scm >/dev/null 2>&1
chmod -R a+rX "$tmp"
# check NAME PROGRAM COMMAND...: under COMMAND, PROGRAM prints its lines `;= TEXT'.
check() {
  name=$1 program=$2; shift 2
  "$@" timeout 120 "$tera" "tests/limits/$program" >"$tmp/out" 2>"$tmp/err"
  status=$?
  sed -n 's/^;= //p' "tests/limits/$program" >"$tmp/expected"
  lap "$name"
  if [ $status -eq 0 ] && cmp -s "$tmp/out" "$tmp/expected"; then echo "ok   $name"; return; fi
  echo "FAIL $name: status $status"; diff "$tmp/expected" "$tmp/out"; tail -5 "$tmp/err"
  fail=1
}
# A user of its own, so that its processes are all the limit counts.
nproc() { n=$1; shift; prlimit --nproc="$n" setpriv --reuid 54321 --clear-groups "$@"; }
# From the two threads every run needs up to all that this program starts.
# (`timeout' is a process too.)
for n in 4 5 6 7 8 9 10; do check "at most $n processes" threads.scm nproc $n; done
check "more threads than mappings" many-threads.scm env
check "memory, 4 GB of addresses" memory.scm prlimit --as=4000000000
check "memory, half a GB of addresses" memory.scm prlimit --as=500000000
check "memory, beside other threads" bystanders.scm prlimit --as=12000000000
check "memory after a stack overflow" stacks.scm env
"$tera" -c '(display "lost")' >/dev/full 2>"$tmp/err"; status=$?
lap "full disk at exit"
if [ $status -eq 1 ] && grep -q 'No space left' "$tmp/err"; then echo "ok   full disk at exit"
else echo "FAIL full disk at exit: status $status"; cat "$tmp/err"; fail=1; fi
# What a core dump takes: no range of 2 GB, though the heap reserves one.
"$tera" -c '(use-modules (ice-9 textual-ports)) (display (call-with-input-file "/proc/self/smaps" get-string-all))' >"$tmp/out"
lap "small core dumps"
if awk '/^Size:/ { kb = $2 } /^VmFlags:/ { n++; if (kb >= 2^21 && !/ dd/) big = 1 } END { exit big || !n }' "$tmp/out"; then echo "ok   small core dumps"
else echo "FAIL small core dumps"; grep "^[0-9a-f]*-\|^Size\|^VmFlags" "$tmp/out"; fail=1; fi
rm -rf "$tmp"
exit $fail
