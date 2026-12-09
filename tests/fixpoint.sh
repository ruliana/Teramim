#!/bin/bash
# Self-hosting fixpoint: export every file rvm's compiler is made of
# (the boot files and the modules export/export.scm loads) with stock
# Guile and with rvm, and compare the CPS byte for byte, modulo the
# names psyntax and gensym make up per session.
# Usage: tests/fixpoint.sh [CACHE]   (CACHE: an rvm code cache that has
# run export.scm once; made fresh when absent)
cd "$(dirname "$0")/.." || exit 2
RVM=${RVM:-rvm/target/release/tera}
cache=${1:-$(mktemp -d /tmp/fixpoint-XXXXXX)}
out=$(mktemp -d /tmp/fixpoint-out-XXXXXX)
echo '#t' >"$out/empty.scm"
if ! ls "$cache"/prog-* >/dev/null 2>&1; then
  RVM_CACHE=$cache RVM_EXPORTER=guile "$RVM" export/export.scm --env guile-user "$out/empty.scm" >/dev/null
fi
norm() { python3 tests/fixpoint-norm.py; }
same=0; diff=0
while IFS=$'\t' read -r env file; do
  [ -n "$file" ] || continue
  b=$(basename "$file")
  guile --no-auto-compile export/export.scm --env "$env" "$file" 2>/dev/null | norm >"$out/$b.guile"
  RVM_CACHE=$cache "$RVM" export/export.scm --env "$env" "$file" 2>/dev/null | norm >"$out/$b.rvm"
  if [ -s "$out/$b.guile" ] && cmp -s "$out/$b.guile" "$out/$b.rvm"; then
    same=$((same+1))
  else
    diff=$((diff+1)); echo "DIFFERS $file"
  fi
done < <(cat "$cache/boot-manifest" "$cache"/prog-*)
echo "$same identical, $diff differ (outputs in $out)"
[ $diff -eq 0 ]
