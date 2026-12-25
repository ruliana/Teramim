#!/bin/sh
# Libraries of the Guile ecosystem run their own test-suites on tera
# (docs/final-push.md, M12 step 3).  Each library is fetched at a pinned
# release (checksum checked), the files its configure script would
# generate are written with sed, and every test file runs as the
# library's Makefile runs it.  Nothing of the libraries is shipped.
# Needs libgcrypt, libsqlite3 and libgnutls (the shared libraries, not the headers).
# Fibers has its own script: tests/fibers/run.sh.
# Usage: tests/ecosystem/run.sh [LIBRARY...]   (default: all; RVM names
# the binary, ECO_SRC the download directory)
cd "$(dirname "$0")/../.." || exit 2
RVM=${RVM:-$PWD/rvm/target/release/tera}
src=${ECO_SRC:-/tmp/tera-ecosystem}
out=${ECO_OUT:-/tmp/tera-ecosystem-out}
mkdir -p "$src" "$out"
export LANG=C.UTF-8 LC_ALL=C.UTF-8 GUILE_AUTO_COMPILE=0
. tests/times.sh
pass=0; fail=0

# fetch NAME URL SHA256: unpack the tarball into $src/NAME once.
fetch() {
  [ -d "$src/$1" ] && return 0
  curl -sSL --retry 3 --max-time 300 -o "$src/$1.tar.gz" "$2" || return 1
  echo "$3  $src/$1.tar.gz" | sha256sum -c --quiet - || return 1
  mkdir "$src/$1.tmp" && tar -xzf "$src/$1.tar.gz" -C "$src/$1.tmp" --strip-components=1 &&
    mv "$src/$1.tmp" "$src/$1" && lap "$1: fetch"
}

# check NAME DIR LOAD-PATH FILE...: run each test file from DIR; a test
# passes when tera exits 0 and its output reports no failure.
check() {
  name=$1; dir=$2; path=$3; shift 3
  for t in "$@"; do
    log="$out/$name-$(basename "$t").log"
    (cd "$dir" && GUILE_LOAD_PATH="$path" timeout 600 "$RVM" -s "$t" >"$log" 2>&1); rc=$?
    lap "$name $t"
    if [ $rc -eq 0 ] && ! grep -a -q -E '^# of unexpected failures|[1-9][0-9]* failed|Failed: [1-9]|fail = [1-9]' "$log"; then
      pass=$((pass + 1))
    else
      fail=$((fail + 1)); echo "FAIL $name $t (exit $rc)"; tail -5 "$log"
    fi
  done
}

json() {
  fetch json https://download.savannah.gnu.org/releases/guile-json/guile-json-4.7.3.tar.gz \
    38ba048ed29d12f05b32c5b2fb7a51795c448b41e403a2b1b72ff0035817f388 || return 1
  check json "$src/json/tests" "$src/json" test-builder.scm test-parser.scm test-record.scm
}

lib() {
  fetch lib https://download.savannah.gnu.org/releases/guile-lib/guile-lib-0.2.8.1.tar.gz \
    1374c2d839e6a33d190cd1dabd9c7f87753f8384f55b866f3e142155c22b49b1 || return 1
  export API_FILE="$src/lib/unit-tests/guile-library.api" DOC_GUILE_LIBRARY_SCM="$src/lib/doc/guile-library.scm"
  check lib "$src/lib/unit-tests" "$src/lib/src:$src/lib/src/compat/guile-2" \
    api.scm container.async-queue.scm graph.topological-sort.scm htmlprag.scm logging.logger.scm \
    match-bind.scm math.minima.scm math.primes.scm md5.scm os.process.scm search.basic.scm \
    scheme.kwargs.scm string.completion.scm string.transform.scm string.wrap.scm term.ansi-color.scm
}

gcrypt() {
  fetch gcrypt https://codeberg.org/guile-gcrypt/guile-gcrypt/archive/v0.4.0.tar.gz \
    35f0681e01defab0aaa2a83227c0be836b0a1303dd1f7279497a76dd1255b17e || return 1
  sed -e 's|@LIBGCRYPT@|libgcrypt.so.20|; s|@PACKAGE_NAME@|guile-gcrypt|; s|@PACKAGE_VERSION@|0.4.0|' \
    "$src/gcrypt/gcrypt/package-config.scm.in" >"$src/gcrypt/gcrypt/package-config.scm"
  check gcrypt "$src/gcrypt" "$src/gcrypt" tests/base16.scm tests/base64.scm tests/hash.scm \
    tests/hmac.scm tests/mac.scm tests/pk-crypto.scm
}

sqlite3() {
  fetch sqlite3 https://codeberg.org/guile-sqlite3/guile-sqlite3/archive/v0.1.3.tar.gz \
    158cb82958c6329319f911412999ea125980f327f54185bf0dad271d6f8f45c2 || return 1
  sed -e 's|@SQLITE_LIBDIR@/libsqlite3|libsqlite3.so.0|' "$src/sqlite3/sqlite3.scm.in" >"$src/sqlite3/sqlite3.scm"
  check sqlite3 "$src/sqlite3" "$src/sqlite3" tests/basic.scm
}

haunt() {
  fetch haunt https://files.dthompson.us/releases/haunt/haunt-0.3.0.tar.gz \
    98babed06be54a066c3ebc94410a91eb7cc48367e94d528131d3ba271499992b || return 1
  sed -e 's|@PACKAGE_VERSION@|0.3.0|; s|@RSYNC@|rsync|; s|@HUT@|hut|; s|@TAR@|tar|' \
    "$src/haunt/haunt/config.scm.in" >"$src/haunt/haunt/config.scm"
  check haunt "$src/haunt" "$src/haunt" tests/post.scm tests/utils.scm
}

# Guile-GnuTLS's tests, on our own (gnutls) (runtime/lib/gnutls.scm). Its
# Makefile leaves srp-base64.scm out too, unless configured for SRP.
gnutls() {
  fetch gnutls https://ftp.gnu.org/gnu/gnutls/guile-gnutls-5.0.3.tar.gz \
    230ae4f89dffac6d57fff618410611820e1550907aeef6065b121fe6410a7b6b || return 1
  dir=$src/gnutls/guile
  check gnutls "$dir/tests" "$dir/modules:$dir/tests:$dir/examples" \
    $(cd "$dir/tests" && ls *.scm | grep -v '^srp-base64.scm$')
}

[ $# -eq 0 ] && set -- json lib gcrypt sqlite3 haunt gnutls
for l in "$@"; do
  case $l in
    json|lib|gcrypt|sqlite3|haunt|gnutls) $l || { fail=$((fail + 1)); echo "FAIL $l: could not fetch"; } ;;
    *) echo "unknown library $l"; exit 2 ;;
  esac
done
echo "$pass test files passed, $fail failed"
[ $fail -eq 0 ]
