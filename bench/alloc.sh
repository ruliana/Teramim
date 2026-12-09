#!/bin/sh
# Count run-time allocations by object type for the bench programs.
# Builds rvm with the alloc-stats feature into a separate target dir.
cd "$(dirname "$0")" || exit 2
(cd ../rvm && cargo build --release --features alloc-stats --target-dir target/alloc-stats 2>/dev/null) || exit 2
RVM=../rvm/target/alloc-stats/release/tera
[ $# -eq 0 ] && set -- fib.scm tak.scm nqueens.scm fpsum.scm sieve.scm alloc/*.scm
for f in "$@"; do
  echo "== $f"
  "$RVM" "$f" 2>&1 >/dev/null | grep "^alloc-stats run" | grep -v " variable "
done
