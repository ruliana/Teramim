#!/bin/sh
# Geiser, the Emacs mode for Scheme, unmodified, with tera as its Guile:
# drives a REPL and a source buffer in a batch Emacs (geiser.el).  Geiser
# and geiser-guile are fetched at a pinned commit; nothing is shipped.
# Usage: tests/geiser/run.sh        needs emacs and git
#   RVM names the binary (RVM=guile checks the test itself on
#   Guile: only callers and callees fail), GEISER_SRC the download directory.
set -e
here=$(cd "$(dirname "$0")" && pwd)
RVM=${RVM:-$here/../../rvm/target/release/tera}
src=${GEISER_SRC:-/tmp/tera-geiser}
fetch() { # NAME COMMIT
  [ "$(git -C "$src/$1" rev-parse -q --verify HEAD 2>/dev/null)" = "$2" ] && return 0
  rm -rf "$src/$1"
  git init -q "$src/$1"
  git -C "$src/$1" fetch -q --depth 1 "https://gitlab.com/emacs-geiser/$1.git" "$2"
  git -C "$src/$1" -c advice.detachedHead=false checkout -q FETCH_HEAD
}
. "$here/../times.sh"
mkdir -p "$src"
fetch geiser 185191df527b51ce521084f8c32030e87dabb5e9
fetch guile a0f111f8dedd31c593c4ed12c0b99745f3c1340f
work=$(mktemp -d /tmp/tera-geiser-XXXXXX)
trap 'rm -rf "$work"' EXIT
cp "$here/shapes.scm" "$here/broken.scm" "$work"
cd "$work"
# The first run fills the code cache; what it prints is not Geiser's.
"$RVM" -c '1' >/dev/null
lap "geiser: fetch, first run"
RVM="$RVM" GEISER_SRC="$src" timeout 600 emacs -Q --batch -l "$here/geiser.el"
