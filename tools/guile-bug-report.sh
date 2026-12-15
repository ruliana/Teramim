#!/bin/sh
# Print one entry of docs/guile-bugs.md as a report for bug-guile@gnu.org:
# subject, version, repro, result, expected.  What tera does about the bug
# (the "rvm:" item) is left out.  With no argument, list the confirmed
# entries.  Usage: tools/guile-bug-report.sh [G30]
cd "$(dirname "$0")/.." || exit 2
log=docs/guile-bugs.md
if [ $# -eq 0 ]; then
  grep '^## G[0-9]*\. .*(confirmed)$' $log | sed 's/^## //; s/ (confirmed)$//'
  exit 0
fi
awk -v id="$1" '
  /^## / { on = (index($0, "## " id ". ") == 1)
           if (on) { t = $0; sub(/^## G[0-9]*\. /, "", t); sub(/ \([a-z ]*\)$/, "", t); gsub(/`/, "", t)
                     print "Subject: " t "\n"; found = 1 }
           next }
  on && /^- \*\*rvm:\*\*/ { skip = 1; next }
  on && /^- \*\*/ { skip = 0 }
  on && !skip { line = $0; sub(/^- \*\*/, "", line); sub(/:\*\*/, ":", line); print line }
  END { if (!found) { print "no entry " id > "/dev/stderr"; exit 1 } }' $log
