#!/bin/sh
# Unpack the pinned Guile release source (only its test-suite is used).
set -e
here=$(cd "$(dirname "$0")" && pwd)
dest=${GUILE_SRC_PARENT:-$here/src}
[ -d "$dest/guile-3.0.9/test-suite" ] && exit 0
mkdir -p "$dest"
url=https://ftp.gnu.org/gnu/guile/guile-3.0.9.tar.xz
sum=1a2625ac72b2366e95792f3fe758fd2df775b4044a90a4a9787326e66c0d750d
curl -sSL --retry 4 -o "$dest/guile.tar.xz" "$url"
echo "$sum  $dest/guile.tar.xz" | sha256sum -c -
tar -C "$dest" -xJf "$dest/guile.tar.xz" guile-3.0.9/test-suite
rm "$dest/guile.tar.xz"
