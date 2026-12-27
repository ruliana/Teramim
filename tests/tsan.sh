#!/bin/bash
# ThreadSanitizer run of the Rust runtime (M11): a TSan build of tera
# (nightly, std rebuilt instrumented, the system allocator instead of
# mimalloc, which TSan cannot see into) runs the threaded programs, also
# under collection stress and the seeded scheduler. Any report fails.
# JIT code is not instrumented; the interpreter, collector, scheduler,
# locks and fibers are.
#   tests/tsan.sh            (needs: rustup toolchain nightly + rust-src)
cd "$(dirname "$0")/.." || exit 2
T=${TSAN_TARGET:-/tmp/tsan}
RUSTFLAGS="-Zsanitizer=thread" CARGO_TARGET_DIR=$T cargo +nightly build -Zbuild-std \
  --target x86_64-unknown-linux-gnu --release --features tsan --manifest-path rvm/Cargo.toml || exit 2
B=$T/x86_64-unknown-linux-gnu/release/tera
export TSAN_OPTIONS="report_thread_leaks=0" RVM_CACHE=${RVM_CACHE:-$T/cache} LANG=C.UTF-8 LC_ALL=C.UTF-8
log=$(mktemp -d)
bad=0
. tests/times.sh
run() {  # run NAME [VAR=VALUE...] FILE
  local name=$1 file=${@: -1}; shift
  env "${@:1:$#-1}" timeout 1200 "$B" "$file" >"$log/$name.out" 2>"$log/$name.err"
  local s=$? n
  lap "tsan $name"
  n=$(grep -c "WARNING: ThreadSanitizer" "$log/$name.err")
  echo "$name: exit $s, $n reports"
  if [ "$s" -ne 0 ] || [ "$n" -ne 0 ]; then
    bad=$((bad+1))
    sed -n '/WARNING: ThreadSanitizer/,/^SUMMARY/p' "$log/$name.err" | head -60
  fi
}
# IMAGE: a bootstrap image of this tree; without one, tera compiles its
# compiler and each library itself, minutes under ThreadSanitizer.
[ -z "$IMAGE" ] || "$B" --image install "$IMAGE" || exit 2
env RVM_CACHE="$RVM_CACHE" "$B" tools/seed.scm >/dev/null 2>"$log/seed.err" || { cat "$log/seed.err"; exit 2; }
lap "tsan: the compiler and the library"
for f in futures futures-dynamic-state threads mutex-contention asyncs-order \
         fibers gc-parallel-mark auto-parallel auto-parallel-more \
         auto-parallel-lists auto-parallel-alarm auto-parallel-endless auto-parallel-fold par-cancel \
         par-cancel-catch purity-control; do
  run "$f" X=1 "tests/diff/$f.scm"
done
# TSan runs a signal handler only when the thread next enters libc or
# synchronizes; a JIT-compiled loop that makes no calls never does, so
# the handler that should leave it never runs. Interpreted, it does.
run asyncs-signals RVM_JIT=0 tests/diff/asyncs-signals.scm
# Compiled code finds what another thread compiled through an acquire that
# TSan does not see; it reports the reads of the code there (1 run in 10).
run teramim-parallel RVM_JIT=0 tests/diff/teramim-parallel.scm
run abandoned-forks X=1 tests/stress/abandoned-forks.scm
run futures-local-stress RVM_SCHEDULE=/50=own-gc tests/diff/futures.scm
run futures-gc-stress RVM_SCHEDULE=/200=gc tests/diff/futures.scm
# TSAN_SEEDS: the scheduler seeds to try (nightly.yml tries many).
for seed in ${TSAN_SEEDS:-7}; do
  run "abandoned-seed-$seed" "RVM_SCHEDULE=jitter=$seed beat=1" tests/stress/abandoned-forks.scm
  run "mark-seed-$seed" RVM_SCHEDULE=jitter=$seed tests/diff/gc-parallel-mark.scm
done
echo "tsan: $bad failing runs"
[ "$bad" -eq 0 ]
