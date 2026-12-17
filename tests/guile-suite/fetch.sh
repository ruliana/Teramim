#!/bin/sh
# Unpack the pinned Guile release source (only its test-suite is used).
set -e
here=$(cd "$(dirname "$0")" && pwd)
dest=${GUILE_SRC_PARENT:-$here/src}
if [ ! -d "$dest/guile-3.0.9/test-suite" ]; then
  mkdir -p "$dest"
  sum=1a2625ac72b2366e95792f3fe758fd2df775b4044a90a4a9787326e66c0d750d
  # ftp.gnu.org is sometimes unreachable from CI: try mirrors in turn.
  ok=
  for base in https://ftp.gnu.org/gnu https://ftpmirror.gnu.org https://mirrors.kernel.org/gnu https://mirror.csclub.uwaterloo.ca/gnu; do
    if curl -sSL --retry 2 --connect-timeout 20 -o "$dest/guile.tar.xz" "$base/guile/guile-3.0.9.tar.xz" &&
       echo "$sum  $dest/guile.tar.xz" | sha256sum -c - >/dev/null; then
      ok=1; break
    fi
  done
  [ -n "$ok" ] || { echo "fetch.sh: could not download guile-3.0.9.tar.xz" >&2; exit 1; }
  tar -C "$dest" -xJf "$dest/guile.tar.xz" guile-3.0.9/test-suite
  rm "$dest/guile.tar.xz"
fi
# Fixes of races in Guile's tests themselves (docs/guile-bugs.md), applied
# once: a patch that applies in reverse is in already.
for p in "$here"/patches/*.patch; do
  patch -s -f -R --dry-run -p1 -d "$dest/guile-3.0.9" <"$p" >/dev/null 2>&1 ||
    patch -s -p1 -d "$dest/guile-3.0.9" <"$p" || exit 1
done
