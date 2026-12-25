#!/bin/bash
# Guile's own `check-guile`, as its script runs it (check-guile.in), on
# tera: guile-test is the driver, in one process, with the evaluator
# (--no-auto-compile).  No harness of ours in between; its lines come as
# they are written (line-buffer.scm), and tell the time of each file.
# Usage: tests/guile-suite/check-guile.sh [NAME.test...]   (log: ./check-guile.log)
here=$(cd "$(dirname "$0")" && pwd)
TEST_SUITE_DIR=${GUILE_SRC:-$here/src/guile-3.0.12}/test-suite
export TEST_SUITE_DIR
GUILE_LOAD_PATH=$TEST_SUITE_DIR
# %guile-build-info names the source tree (ftw.test walks it).
RVM_GUILE_SRCDIR=$(dirname "$TEST_SUITE_DIR")
export RVM_GUILE_SRCDIR
export GUILE_LOAD_PATH
tera=${TERA:-$here/../../rvm/target/release/tera}
# With no names: every file but those in check-guile-skip.txt, whose top
# level cannot run here and would end the one process.
if [ $# -eq 0 ]; then
  set -- $(cd "$TEST_SUITE_DIR/tests" && ls *.test | grep -v -x -F -f "$here/check-guile-skip.txt")
fi
. "$here/../times.sh"
set -o pipefail
"$tera" \
    --debug -l "$here/line-buffer.scm" \
    -L "$TEST_SUITE_DIR" \
    --no-auto-compile -e main -s "$TEST_SUITE_DIR/guile-test" \
    --test-suite "$TEST_SUITE_DIR/tests" \
    --log-file check-guile.log "$@" |
  while IFS= read -r line; do
    case $line in
      "Running "*.test | "Totals for this test run:")
        [ -z "$file" ] || lap "$file (check-guile)"
        file=${line#Running } ;;
    esac
    printf '%s\n' "$line"
  done
