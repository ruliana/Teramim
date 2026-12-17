#!/bin/sh
# The JIT's IR size ratchet (docs/memory-plan.md, J1): Cranelift needs
# 650 to 930 bytes per IR instruction while it compiles, so IR size is
# the JIT's compile memory. Compiles every function the programs below
# run (threshold 1, on the calling thread: the same functions every
# run) and checks the IR instructions per bytecode instruction against
# tests/jit-ir.limit. Lower the limit when a change shrinks the IR.
cd "$(dirname "$0")/.." || exit 2
RVM=${RVM:-rvm/target/release/tera}
export LANG=C.UTF-8 RVM_JIT_THRESHOLD=1 RVM_JIT_SYNC=1 RVM_JIT_TIMES=1
out=$(mktemp)
for f in tests/diff/closures.scm tests/diff/inline-ops.scm tests/diff/control.scm tests/diff/assoc.scm; do
  "$RVM" "$f" 2>>"$out" >/dev/null || { echo "jit-ir: $f failed"; exit 1; }
done
# "[jit-ir] NAME N instrs S slots: I insts C cold B blocks"
awk -v limit="$(cat tests/jit-ir.limit)" '
  /^\[jit-ir\]/ { for (i = 1; i <= NF; i++) { if ($i == "instrs") n += $(i-1); if ($i == "insts") ir += $(i-1); if ($i == "cold") c += $(i-1) } f++ }
  END {
    r = ir / n
    printf "jit-ir: %d functions, %d bytecode instructions, %d IR instructions (%.2f per instruction, %.0f%% cold); limit %.2f\n", f, n, ir, r, 100 * c / ir, limit
    if (r > limit) { print "jit-ir: IR per instruction grew past the limit"; exit 1 }
  }' "$out"
