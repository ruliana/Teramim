#!/bin/sh
# Build the bootstrap images (docs/final-push.md, M7 step 5).
#   stage 0: the compiler's files exported by stock Guile (needs Guile),
#            and the library's modules exported by that compiler.
#   stage 1: stage 0 re-exported by rvm running the stage-0 compiler.
#   stage 2: stage 1 re-exported by rvm running the stage-1 compiler.
#   stage 3: stage 2 re-exported by rvm running the stage-2 compiler.
# Stage 2 and stage 3 must be byte-identical; stage 2 is the image to
# ship. Stage 1 still differs from stage 2: macros in it were expanded
# by modules Guile compiled, so their psyntax labels carry Guile's
# session id; from stage 2 on every label carries rvm's deterministic id.
# Usage:
#   tools/bootstrap.sh OUTDIR          all three stages, from Guile
#   STAGE0=FILE tools/bootstrap.sh OUTDIR   later stages from an image
set -e
cd "$(dirname "$0")/.."
RVM=${RVM:-$PWD/rvm/target/release/tera}
out=${1:?usage: tools/bootstrap.sh OUTDIR}
mkdir -p "$out"
out=$(cd "$out" && pwd)
if [ -n "$STAGE0" ]; then
  cp "$STAGE0" "$out/stage0.rvi"
else
  c0=$(mktemp -d /tmp/rvm-stage0-XXXXXX)
  # Boot and run the exporter once with Guile as the exporter: the
  # cache then holds every file of the compiler, exported by Guile.
  RVM_CACHE=$c0 RVM_EXPORTER=guile "$RVM" export/export.scm --env guile-user tools/seed.scm >/dev/null
  # And the library's modules, by the compiler that is there now.
  RVM_CACHE=$c0 "$RVM" tools/libraries.scm >/dev/null
  RVM_CACHE=$c0 "$RVM" --image build "$out/stage0.rvi"
  rm -rf "$c0"
fi
"$RVM" --image restage "$out/stage0.rvi" "$out/stage1.rvi"
"$RVM" --image restage "$out/stage1.rvi" "$out/stage2.rvi"
"$RVM" --image restage "$out/stage2.rvi" "$out/stage3.rvi"
ls -l "$out"
if cmp "$out/stage2.rvi" "$out/stage3.rvi"; then
  echo "stage 2 and stage 3 are identical"
else
  echo "stage 2 and stage 3 differ"; exit 1
fi
