#!/bin/sh
# Every module of Guile's library loads on tera and exports what it
# exports on Guile, except for left-out.txt and, on macOS, also
# left-out-darwin.txt.
# Usage: tests/exports/check.sh        compare (needs no Guile; RVM names
#                                      the binary)
#        RECORD=1 tests/exports/check.sh DIR   write reference.txt with
#                                      Guile, for the library in DIR
here=$(cd "$(dirname "$0")" && pwd)
export LANG=C.UTF-8 LC_ALL=C.UTF-8
RVM=${RVM:-$here/../../rvm/target/release/tera}
if [ -n "$RECORD" ]; then
  (cd "${1:?DIR}" && find . -name '*.scm' ! -path './scripts/*' | sed 's|^\./||; s|\.scm$||' | sort | sed 's|/| |g; s|.*|(&)|') |
    guile --no-auto-compile "$here/exports.scm" >"$here/reference.txt" 2>/dev/null
  exit
fi
out=$(mktemp)
grep -v '^(guile) ' "$here/reference.txt" | sed 's/^\(([^)]*)\).*/\1/' | "$RVM" "$here/exports.scm" >"$out" 2>"$out.err"
grep '^time ' "$out.err"
darwin=; [ "$(uname)" = Darwin ] && darwin=$here/left-out-darwin.txt
python3 "$here/compare.py" "$here/reference.txt" "$out" "$here/left-out.txt" ${darwin:+"$darwin"}
status=$?
rm -f "$out" "$out.err"
exit $status
