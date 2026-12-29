#!/bin/sh
# An installed Teramim on a machine with no Guile and no Rust
# (docs/final-push.md, M12): run a script, the REPL, a moved tree.
# Usage: tests/install-check.sh PREFIX     (PREFIX holds bin/tera)
cd "$(dirname "$0")/.." || exit 2
# Physical paths: tera reports where its executable really is (macOS's /tmp is a link).
prefix=$(cd "${1:?usage: tests/install-check.sh PREFIX}" && pwd -P)
export LANG=C.UTF-8 LC_ALL=C.UTF-8
export RVM_CACHE=$(mktemp -d /tmp/tera-install-XXXXXX)
fail=0
. tests/times.sh
check() { lap "$1"; if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "FAIL $1: expected $3, got $2"; fail=1; fi; }
tera=$prefix/bin/tera
check "no guile, guild in the prefix" "$(ls "$prefix/bin" | grep -c -x -e guile -e guild)" 0
if [ "$(uname)" = Darwin ]; then
  # Self-contained, and under the hardened runtime with the JIT's entitlement.
  otool -L "$tera" | tail -n +2 | grep -v -e '^[[:space:]]*/usr/lib/' -e '^[[:space:]]*/System/' || true
  check "no library outside the system" "$(otool -L "$tera" | tail -n +2 | grep -c -v -e '^[[:space:]]*/usr/lib/' -e '^[[:space:]]*/System/')" 0
  check "hardened runtime" "$(codesign -dv "$tera" 2>&1 | grep -c 'flags=.*runtime')" 1
  # Library validation would refuse a library that is not Apple's or ours.
  lib=$(mktemp -d /tmp/tera-lib-XXXXXX)
  echo 'int tera_answer(void) { return 42; }' >"$lib/a.c"
  cc -dynamiclib -o "$lib/libanswer.dylib" "$lib/a.c" && codesign -s - "$lib/libanswer.dylib" 2>/dev/null
  check "a foreign library of the user's" "$("$tera" -c "(use-modules (system foreign) (system foreign-library)) (display ((foreign-library-function \"$lib/libanswer.dylib\" \"tera_answer\" #:return-type int)))" 2>/dev/null)" 42
  rm -rf "$lib"
  check "JIT entitlement" "$(codesign -d --entitlements - "$tera" 2>&1 | grep -c 'allow-unsigned-executable-memory')" 1
else
  # Libraries that every system with glibc has, and no symbol of a glibc
  # after 2.35, a weak one neither (ld.so of an older one complains).
  check "no library but glibc's and libgcc" "$(ldd "$tera" | grep -v -e linux-vdso -e ld-linux -e 'libgcc_s\.so\.1' -e 'libm\.so\.6' -e 'libc\.so\.6')" ""
  check "glibc 2.35 is enough" "$(grep -aoE 'GLIBC_2\.[0-9]+' "$tera" | sort -u -t. -k2 -n | tail -1)" GLIBC_2.35
fi
# The first run takes the compiler and the library from the image in the
# prefix: it compiles nothing itself.
fresh=$RVM_CACHE/fresh
RVM_CACHE=$fresh "$tera" --image install "$prefix/share/tera/tera.rvi" 2>/dev/null
image=$(ls "$fresh" | grep -c 'cps$'); rm -rf "$fresh"
for use in "" "(web server)" "(web client)" "(teramim tls)" "(fibers) (fibers channels)" "(srfi srfi-1) (srfi srfi-64) (ice-9 match) (sxml simple) (texinfo)"; do
  RVM_CACHE=$fresh "$tera" -c "(use-modules $use)" 2>/dev/null
  check "first use of ${use:-tera} compiles nothing" "$(ls "$fresh" | grep -c 'cps$')" "$image"
  rm -rf "$fresh"
done
# Nor when a program needs a pass of the compiler that `-c' does
# not: only the program itself is compiled (a `case' on many symbols).
echo '(define (f x) (case x ((a) 1) ((b) 2) ((c) 3) ((d) 4) ((e) 5) ((f) 6) (else 0)))
(for-each (lambda (s) (display (f (string->symbol s)))) (cdr (command-line)))' >"$RVM_CACHE/case.scm"
check "a case on symbols" "$(RVM_CACHE=$fresh "$tera" "$RVM_CACHE/case.scm" a e z 2>/dev/null)" 150
check "a case on symbols compiles one file" "$(ls "$fresh" | grep -c 'cps$')" "$((image + 1))"
rm -rf "$fresh"
check "script" "$("$tera" tests/diff/fib.scm 2>/dev/null)" "$(tail -n +2 tests/diff/recorded/fib.scm.out)"
check "repl" "$(echo '(display (+ 40 2))' | "$tera" 2>/dev/null | grep -c 42)" 1
check "-c with a Guile module" "$("$tera" -c '(use-modules (srfi srfi-1)) (display (fold + 0 (iota 10)))')" 45
check "repl command" "$(TERA=$tera "$prefix/bin/tera-repl" help | head -1)" "usage: tera-repl COMMAND [OPTION...]"
check "the guides that --help names" "$(cd "$prefix/share/doc/tera" && ls | tr '\n' ' ')" "agents.md manual.md "
# A public server, checked against the authorities the system trusts.
check "https" "$("$tera" -c '(use-modules (web client) (web response)) (display (response? (http-head "https://github.com/")))' 2>&1)" "#t"
check "guild" "$(TERA=$tera "$prefix/bin/tera-guild" help >/dev/null 2>&1; echo $?)" 0
check "build info names the prefix" "$("$tera" -c '(display (assq-ref %guile-build-info (quote prefix)))')" "$prefix"
check "site directory" "$("$tera" -c '(display (%site-dir))')" "$prefix/share/guile/site/3.0"
mkdir -p "$prefix/share/guile/site/3.0/sitelib"
echo '(define-module (sitelib hello) #:export (hello)) (define (hello) "from site")' >"$prefix/share/guile/site/3.0/sitelib/hello.scm"
check "module from the site directory" "$("$tera" -c '(use-modules (sitelib hello)) (display (hello))' 2>/dev/null)" "from site"
# The library compiled, where its build files install that.
TERA=$tera "$prefix/bin/tera-guild" compile -o "$prefix/lib/guile/3.0/site-ccache/sitelib/hello.go" "$prefix/share/guile/site/3.0/sitelib/hello.scm" >/dev/null 2>&1
shipped=$RVM_CACHE/shipped
check "compiled module from the site directory" "$(RVM_CACHE=$shipped "$tera" -c '(use-modules (sitelib hello)) (display (hello))' 2>/dev/null) $(cat "$shipped"/hello.scm-*.cps | grep -a -c '^; rvm-shipped')" "from site 1"
rm -rf "$prefix/share/guile/site/3.0/sitelib" "$prefix/lib/guile/3.0/site-ccache/sitelib"
# The compiler in the image serves a program with directories of its own.
mkdir "$RVM_CACHE/dir"
echo '(define-module (hello) #:export (hello)) (define (hello) "from -L")' >"$RVM_CACHE/dir/hello.scm"
echo '(use-modules (hello)) (display (hello))' >"$RVM_CACHE/main.scm"
check "a script with -L" "$("$tera" -L "$RVM_CACHE/dir" "$RVM_CACHE/main.scm" 2>/dev/null)" "from -L"
check "a script with GUILE_LOAD_PATH" "$(GUILE_LOAD_PATH=$RVM_CACHE/dir "$tera" "$RVM_CACHE/main.scm" 2>/dev/null)" "from -L"
# On a first run the kernel comes from the image, which was built
# elsewhere: a warning about a call of a kernel procedure must not need
# the kernel's source file.
echo '(define (unused) (exact-integer-sqrt 1 2)) (display "ran")' >"$RVM_CACHE/arity.scm"
check "a wrong argument count is only a warning" "$(RVM_CACHE=$RVM_CACHE/arity "$tera" "$RVM_CACHE/arity.scm" 2>/dev/null)" ran
# A cache directory that cannot be made: a private one under TMPDIR
# serves, and the next run finds it filled. Without that one, an error.
mkdir "$RVM_CACHE/tmp"
unwritable() { RVM_CACHE=/dev/null/cache TMPDIR=$1 "$tera" -L "$RVM_CACHE/dir" "$RVM_CACHE/main.scm" 2>&1; echo "status $?"; }
check "no cache directory" "$(unwritable "$RVM_CACHE/tmp" | tail -n 1)" "from -Lstatus 0"
check "no cache directory, second run" "$(unwritable "$RVM_CACHE/tmp")" "from -Lstatus 0"
check "no place for a cache" "$(unwritable /dev/null | grep -c -e 'no place for the code cache' -e 'status 2')" 2
check "SIGPIPE stays ignored" "$(trap '' PIPE; "$tera" -c '(display (= SIG_IGN (car (sigaction SIGPIPE))))')" "#t"
# The tree can be moved: a copy elsewhere runs with a cache of its own.
moved=$(cd "$(mktemp -d /tmp/tera-moved-XXXXXX)" && pwd -P)
cp -R "$prefix/." "$moved/"
check "moved tree" "$(RVM_CACHE=$moved/cache "$moved/bin/tera" -c '(display (%library-dir))' 2>/dev/null)" "$moved/share/tera/guile/3.0"
# That tree changes, and this one takes its cache over: the list of what a
# start reads names a file that has to be compiled and is not this tree's.
echo ';' >>"$moved/share/tera/runtime/cvars.scm"
check "list of what a start reads" "$(grep -ac "$moved/share/tera/runtime/cvars.scm" "$moved/cache/boot-manifest")" 1
rm -f "$moved"/cache/*.cps "$moved"/cache/*.rvc
check "cache of another tree" "$(RVM_CACHE=$moved/cache "$tera" -c '(display "starts")' 2>/dev/null)" starts
rm -rf "$moved"
[ $fail -eq 0 ]
