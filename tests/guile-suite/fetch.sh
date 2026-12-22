#!/bin/sh
# Unpack the pinned Guile release source (its test-suite, and the files
# of the top directory that ftw.test looks for).
set -e
here=$(cd "$(dirname "$0")" && pwd)
dest=${GUILE_SRC_PARENT:-$here/src}
[ -f "$dest/guile-3.0.12/libguile/Makefile.am" ] && exit 0
mkdir -p "$dest"
sum=3054cf7d383eb94c3e197e0cfb1389c3da07d2259a918a4166eb257badba5359
# ftp.gnu.org is sometimes unreachable from CI: try mirrors in turn.
ok=
for base in https://ftp.gnu.org/gnu https://ftpmirror.gnu.org https://mirrors.kernel.org/gnu https://mirror.csclub.uwaterloo.ca/gnu; do
  if curl -sSL --retry 2 --connect-timeout 20 -o "$dest/guile.tar.xz" "$base/guile/guile-3.0.12.tar.xz" &&
     echo "$sum  $dest/guile.tar.xz" | sha256sum -c - >/dev/null; then
    ok=1; break
  fi
done
[ -n "$ok" ] || { echo "fetch.sh: could not download guile-3.0.12.tar.xz" >&2; exit 1; }
# ftw.test lists the top directory: a few of its files come along
# (libguile with no C files, which c-api.test would scan).
tar -C "$dest" -xJf "$dest/guile.tar.xz" guile-3.0.12/test-suite guile-3.0.12/README \
  guile-3.0.12/COPYING guile-3.0.12/Makefile.am guile-3.0.12/libguile/Makefile.am
rm "$dest/guile.tar.xz"
# Fixes to the tests themselves, not to what they check.
patch -s -p1 -d "$dest/guile-3.0.12" < "$here/web-server.patch"
