#!/bin/sh
# Install the pinned stock Guile release under /usr/local (Teramim's
# reference implementation: the exporter's stage 0, the differential
# tests and the test-suite reference run on it). Distributions do not
# package this release yet, so it is built from source.
#   tools/install-guile.sh ROOT
# ROOT keeps the built tree (`make install DESTDIR=ROOT`): when it is
# already there (a CI cache), only the copy into /usr/local runs.
# Env: GUILE_JOBS (make -j, default: number of CPUs).
set -e
version=3.0.12
sum=3054cf7d383eb94c3e197e0cfb1389c3da07d2259a918a4166eb257badba5359
root=${1:?usage: tools/install-guile.sh ROOT}
sudo=; [ "$(id -u)" = 0 ] || sudo=sudo
if command -v apt-get >/dev/null; then
  ($sudo apt-get update -qq || true) >/dev/null
  $sudo apt-get install -y -qq libgmp-dev libunistring-dev libgc-dev libffi-dev pkg-config >/dev/null
fi
if [ ! -x "$root/usr/local/bin/guile" ]; then
  src=$(mktemp -d /tmp/guile-src-XXXXXX)
  ok=
  # ftp.gnu.org is sometimes unreachable from CI: try mirrors in turn.
  for base in https://ftp.gnu.org/gnu https://ftpmirror.gnu.org https://mirrors.kernel.org/gnu https://mirror.csclub.uwaterloo.ca/gnu; do
    if curl -sSL --retry 2 --connect-timeout 20 -o "$src/guile.tar.xz" "$base/guile/guile-$version.tar.xz" &&
       echo "$sum  $src/guile.tar.xz" | sha256sum -c - >/dev/null; then
      ok=1; break
    fi
  done
  [ -n "$ok" ] || { echo "install-guile.sh: could not download guile-$version.tar.xz" >&2; exit 1; }
  tar -C "$src" -xJf "$src/guile.tar.xz"
  cd "$src/guile-$version"
  ./configure --prefix=/usr/local --disable-static >/dev/null
  make -j"${GUILE_JOBS:-$(nproc)}" >/dev/null
  make install DESTDIR="$root" >/dev/null
  cd /
  rm -rf "$src"
fi
$sudo cp -a "$root/usr/local/." /usr/local/
if command -v ldconfig >/dev/null; then $sudo ldconfig; fi
guile --version | head -1
