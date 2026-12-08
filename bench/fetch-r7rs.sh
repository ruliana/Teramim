#!/bin/sh
# Check out the pinned r7rs-benchmarks (set A) into bench/src.
set -e
here=$(cd "$(dirname "$0")" && pwd)
dest=${R7RS:-$here/src/r7rs-benchmarks}
rev=85f6acdc4cc4e2b857f307ba56bd0ba931dcccd1
if [ ! -d "$dest/.git" ]; then
  git clone -q https://github.com/ecraven/r7rs-benchmarks "$dest"
fi
git -C "$dest" checkout -q "$rev"
