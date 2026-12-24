#!/bin/sh
# The runs that tested a commit of main: prints `ci=RUN' and `nightly=RUN',
# the last completed run of each workflow on it, and fails unless both
# passed. Usage: tools/tested.sh [COMMIT]   (default HEAD; needs gh)
repo=${GITHUB_REPOSITORY:-ruliana/teramim}
sha=$(git rev-parse "${1:-HEAD}") || exit 2
bad=0
passed() {  # passed NAME WORKFLOW EVENTS
  run=$(gh api "repos/$repo/actions/workflows/$2/runs?branch=main&head_sha=$sha&status=completed&per_page=50" \
    --jq "[.workflow_runs[] | select(.event | test(\"$3\"))][0] // empty | \"\(.id) \(.conclusion) \(.html_url)\"") || exit 2
  case $run in
    *" success "*) echo "$1=${run%% *}" ;;
    "") echo "$2 has no finished run on main for $sha" >&2; bad=1 ;;
    *) echo "$2 did not pass on $sha: ${run#* }" >&2; bad=1 ;;
  esac
}
passed ci ci.yml '^push$'
passed nightly nightly.yml '^(schedule|workflow_dispatch)$'
exit $bad
