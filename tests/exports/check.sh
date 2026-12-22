#!/bin/sh
# Every module of Guile's library loads on tera and exports what it
# exports on Guile, except for left-out.txt.
# Usage: tests/exports/check.sh        compare (needs no Guile)
#        tests/exports/check.sh DIR    the same, on the library in DIR
#        RECORD=1 tests/exports/check.sh DIR   write reference.txt with Guile
here=$(cd "$(dirname "$0")" && pwd)
export LANG=C.UTF-8 LC_ALL=C.UTF-8
TERA=${TERA:-$here/../../rvm/target/release/tera}
lib=${1:-$("$TERA" -c '(display (dirname (dirname (search-path %load-path "ice-9/match.scm"))))')}
if [ -n "$RECORD" ]; then
  exec guile --no-auto-compile "$here/exports.scm" "$lib" >"$here/reference.txt" 2>/dev/null
fi
out=$(mktemp)
"$TERA" "$here/exports.scm" "$lib" >"$out" 2>/dev/null
python3 "$here/compare.py" "$here/reference.txt" "$out" "$here/left-out.txt"
status=$?
rm -f "$out"
exit $status
