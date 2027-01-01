#!/bin/sh
# Goblins (distributed objects over Fibers) runs its own tests on tera.
# tests/corpus leaves it out, as it needs guile-gnutls, a C extension: the
# (gnutls) here is Teramim's own from before it had TLS built in.  Left out:
# test-websocket.scm (2 of 3 time out on Guile too), and the transports that
# need further packages (guile-noise, guile-bstructs).
# Needs libgcrypt and libgnutls (the shared libraries, not the headers).
# Usage: tests/goblins.sh   (RVM names the binary)
cd "$(dirname "$0")/.." || exit 2
RVM=${RVM:-$PWD/rvm/target/release/tera}
src=${GOBLINS:-/tmp/tera-goblins}
export LANG=C.UTF-8 LC_ALL=C.UTF-8 GUILE_AUTO_COMPILE=0
. tests/times.sh
if [ ! -d "$src" ]; then
  curl -sSL --retry 3 --max-time 300 -o "$src.tar.gz" \
    https://files.spritely.institute/releases/guile-goblins/guile-goblins-0.19.0.tar.gz &&
    echo "b78867fb549824d0d696791e09a06bb2345cfc511e949cf035ae05f697b0b72f  $src.tar.gz" | sha256sum -c --quiet - &&
    mkdir "$src.tmp" && tar -xzf "$src.tar.gz" -C "$src.tmp" --strip-components=1 && mv "$src.tmp" "$src" || exit 1
  lap fetch
fi
gnutls=9a4c9ec95d706b6b1d08f1af5d2c45629faa28b2
git cat-file -e "$gnutls" 2>/dev/null || git fetch -q --depth 1 origin "$gnutls" || exit 1
git show "$gnutls:runtime/lib/gnutls.scm" >"$src/gnutls.scm" || exit 1
cd "$src" || exit 1
export abs_top_srcdir="$src" GUILE_LOAD_PATH="$src"
pass=0; fail=0
for t in $(find tests -name 'test-*.scm' ! -name test-websocket.scm ! -name test-noise.scm \
             ! -name 'test-relay*.scm' ! -name test-unix-domain-socket.scm | sort); do
  timeout 600 "$RVM" -s "$t" >"$src/log" 2>&1; rc=$?
  lap "$t"
  if [ $rc -eq 0 ] && ! grep -a -q -E '^(\*+ )?(# of unexpected failures|(FAIL|ERROR): )' "$src/log"; then
    pass=$((pass + 1))
  else
    fail=$((fail + 1)); echo "FAIL $t (exit $rc)"; tail -5 "$src/log"
  fi
done
echo "$pass test files passed, $fail failed"
[ $fail -eq 0 ] && [ $pass -gt 0 ]
