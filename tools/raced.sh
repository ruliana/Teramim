#!/bin/sh
# One issue says what is slower or larger than the last release, and on which
# processor. Each run writes it anew, and closes it when nothing is left.
#   tools/raced.sh RACE...    (nightly.yml; GH_REPO, and RUN, its address)
# A RACE has the name of the processor, then what `./lab race` prints.
set -e
title="Slower or larger than the last release"
for race; do
  if grep -q '^RACE' "$race"; then
    lost=$(grep -E '^  .* (slower|by size|more)( |$)' "$race") || continue
    found=$(sed -n 2,3p "$race"; echo "$lost"; grep -E '^  (from|to) ' "$race")
  else
    found=$(sed -n 2p "$race" | grep . || echo "The race did not end.")
  fi
  printf '**%s**\n```\n%s\n```\n\n' "$(sed 1q "$race")" "$found"
done >body.md
open=$(gh issue list --state open --search "in:title \"$title\"" --json number --jq '.[0].number // empty')
if [ -s body.md ]; then
  echo "$RUN" >>body.md
  if [ -n "$open" ]; then gh issue edit "$open" --body-file body.md; else gh issue create --title "$title" --body-file body.md; fi
elif [ -n "$open" ]; then
  gh issue close "$open" --comment "Nothing is now: $RUN"
fi
