#!/bin/sh
# Code that a library ships (`tera-guild compile -o`; docs/manual.md,
# Compiled files): it is used wherever the library is, nothing else is
# used in its place, and what an earlier release compiled still runs.
# Usage: tests/shipped.sh   (RVM names the tera to test)
cd "$(dirname "$0")/.." || exit 2
RVM=${RVM:-$PWD/rvm/target/release/tera}
# (By its real name: /tmp is a link on macOS, and current-filename follows it.)
d=$(cd "$(mktemp -d /tmp/tera-shipped-XXXXXX)" && pwd -P)
fail=0
. tests/times.sh
check() { lap "$1"; if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "FAIL $1: expected: $3"; echo "     got: $2"; fail=1; fi; }
guild() { TERA=$RVM tools/tera-guild "$@"; }
export RVM_CACHE=$d/cache
unset GUILE_LOAD_PATH GUILE_LOAD_COMPILED_PATH
# A cache with nothing but Teramim's own files, for each part.
echo '#t' >"$d/empty.scm"
RVM_CACHE=$d/compiler "$RVM" "$d/empty.scm" 2>/dev/null
fresh() { rm -rf "$d/cache"; cp -Rp "$d/compiler" "$d/cache"; }
# The files of the library that came compiled, and those compiled here.
taken() { (cd "$d/cache" && grep -la '^; rvm-shipped' *.cps | sed 's/-[0-9a-f]*\.cps$//' | sort | tr '\n' ' '); }
compiled() { (cd "$d/cache" && ls -- *.cps | sed 's/-[0-9a-f]*\.cps$//' | grep -x -e 'macro\.scm' -e 'user\.scm' -e 'plain\.scm' -e 'top\.scm' | sort | tr '\n' ' '); }
here() { for f in $(compiled); do case " $(taken)" in *" $f "*) ;; *) printf '%s ' "$f" ;; esac; done; }

# A library of four modules; user.scm needs a macro of macro.scm.
mkdir -p "$d/src/lib/deep" "$d/out"
cat >"$d/src/lib/macro.scm" <<'X'
(define-module (lib macro) #:export (twice))
(define-syntax-rule (twice x) (* 2 x))
X
cat >"$d/src/lib/deep/user.scm" <<'X'
(define-module (lib deep user) #:use-module (lib macro) #:export (six fail where))
(define (six) (twice 3))
(define (fail x) (list 1 (vector-ref x 0)))
(define (where) (current-filename))
X
cat >"$d/src/lib/plain.scm" <<'X'
(define-module (lib plain) #:export (plain))
(define (plain) 'plain)
X
cat >"$d/src/lib/top.scm" <<'X'
(define-module (lib top) #:use-module (lib deep user) #:use-module (lib plain) #:export (top))
(define (top) (list (six) (plain)))
X
echo '(use-modules (lib top)) (write (top)) (newline)' >"$d/prog.scm"
all="macro.scm plain.scm top.scm user.scm "

fresh
check "compile -o, a directory" "$(cd "$d/src" && TERA=$RVM "$OLDPWD/tools/tera-guild" compile -L . -o ../out $(find lib -name '*.scm') | wc -l | tr -d ' ')" 4
check "the files are where Guile's would be" "$(cd "$d/out" && find . -type f | LC_ALL=C sort | tr '\n' ' ')" "./lib/deep/user.go ./lib/macro.go ./lib/plain.go ./lib/top.go "
# As the build files of libraries call it.
check "compile -o, a file" "$(guild compile --target=x86_64-linux-gnu -Wunbound-variable -W format -L "$d/src" -o "$d/one/more/top.go" "$d/src/lib/top.scm")" "compiled $d/src/lib/top.scm"
check "equal sources, equal bytes" "$(cmp "$d/one/more/top.go" "$d/out/lib/top.go" && echo same)" same
check "load-compiled takes it" "$("$RVM" -L "$d/src" -c "(load-compiled \"$d/out/lib/plain.go\") (display ((@ (lib plain) plain)))" 2>&1)" plain
check "no names of this machine in it" "$("$RVM" -c "(use-modules (ice-9 popen) (ice-9 textual-ports)) (display (string-contains (get-string-all (open-input-pipe \"tail -n +2 $d/out/lib/top.go | gzip -dc\")) \"$d\"))")" "#f"
guild compile -L "$d/src" -o "$d/x" "$d/src/lib/top.scm" "$d/src/lib/plain.scm" >/dev/null 2>&1
check "several files need a directory" "$?" 1
echo '(define (f) (if))' >"$d/src/lib/bad.scm"
guild compile -L "$d/src" -o "$d/bad.go" "$d/src/lib/bad.scm" >"$d/bad.txt" 2>&1
check "a syntax error: status" "$?" 1
check "a syntax error: reported, nothing written" "$(grep -c 'bad.scm:1' "$d/bad.txt") $(ls "$d" | grep -c '^bad.go')" "1 0"
rm "$d/src/lib/bad.scm"

# The library installed elsewhere, on a machine that never compiled it.
mkdir "$d/moved"
cp -R "$d/src" "$d/moved/site"; cp -R "$d/out" "$d/moved/ccache"; find "$d/moved" -exec touch -t 200001010000 {} +
run() { "$RVM" -L "$d/moved/site" -C "$d/moved/ccache" "$@" 2>&1; }
fresh
check "shipped code runs" "$(run "$d/prog.scm")" "(6 plain)"
check "shipped code: nothing compiled here" "$(taken)/ $(here)" "$all/ "
check "shipped code, second run" "$(run "$d/prog.scm")" "(6 plain)"
check "an error names the source here" "$(run -c '((@ (lib deep user) fail) 5)' | grep -c "lib/deep/user.scm:3")" 1
check "current-filename is the place here" "$(cd / && run -c '(display ((@ (lib deep user) where)))')" "$d/moved/site/lib/deep/user.scm"
fresh
check "GUILE_LOAD_COMPILED_PATH" "$(GUILE_LOAD_PATH=$d/moved/site GUILE_LOAD_COMPILED_PATH=$d/none:$d/moved/ccache "$RVM" "$d/prog.scm" 2>&1) $(taken)/ $(here)" "(6 plain) $all/ "
fresh
check "at a REPL" "$(echo '(use-modules (lib top)) (top)' | run -q | grep -c '(6 plain)') $(taken)/ $(here)" "1 $all/ "
fresh
check "in a thread" "$(run -c "(use-modules (ice-9 threads)) (display (join-thread (call-with-new-thread (lambda () ((@ (lib top) top))))))") $(taken)" "(6 plain) $all"
# A directory of links (Guix, stow): the name on the load path counts.
mkdir -p "$d/links/lib/deep"
for f in macro plain top deep/user; do ln -s "$d/moved/site/lib/$f.scm" "$d/links/lib/$f.scm"; done
fresh
check "links" "$("$RVM" -L "$d/links" -C "$d/moved/ccache" "$d/prog.scm" 2>&1) $(taken)" "(6 plain) $all"

# What does not fit is compiled here, and only that.
use() { fresh; run "$d/prog.scm" | tail -n 1; echo "$(taken)/ $(here)"; }
again() { rm -rf "$d/moved/site" "$d/moved/ccache"; cp -R "$d/src" "$d/moved/site"; cp -R "$d/out" "$d/moved/ccache"; }
sed -i.bak 's/(\* 2 x)/(* 3 x)/' "$d/moved/site/lib/macro.scm"
check "a macro edited" "$(use)" "(9 plain)
plain.scm / macro.scm top.scm user.scm "
again
printf 'x' | dd of="$d/moved/ccache/lib/plain.go" bs=1 seek=150 conv=notrunc 2>/dev/null
check "a damaged file" "$(use)" "(6 plain)
macro.scm top.scm user.scm / plain.scm "
again
printf '\177ELF of Guile\n' >"$d/moved/ccache/lib/plain.go"
check "a file of Guile's" "$(use)" "(6 plain)
macro.scm top.scm user.scm / plain.scm "
: >"$d/moved/ccache/lib/plain.go"
check "an empty file" "$(use)" "(6 plain)
macro.scm top.scm user.scm / plain.scm "
# The header, changed: another release, another format.
header() { { head -n 1 "$d/out/lib/plain.go" | sed "$1"; tail -n +2 "$d/out/lib/plain.go"; } >"$d/moved/ccache/lib/plain.go"; }
header 's/ [0-9.]*$/ 0.1.0/'
check "by an earlier release" "$(use)" "(6 plain)
$all/ "
header 's/ [0-9.]*$/ 999.0.0/'
check "by a later release" "$(use)" "(6 plain)
macro.scm top.scm user.scm / plain.scm "
header 's/tera-code [0-9]*/tera-code 0/'
check "in another format" "$(use)" "(6 plain)
macro.scm top.scm user.scm / plain.scm "
again
# A package built from a tree whose older build is installed is compiled,
# not copied from there.
use >/dev/null
guild compile -L "$d/moved/site" -C "$d/moved/ccache" -o "$d/new.go" "$d/moved/site/lib/plain.scm" >/dev/null
check "building does not copy an installed build" "$(taken)/ $(here)" "macro.scm top.scm user.scm / plain.scm "

# A file that does not compile runs, but is nothing to ship.
cat >"$d/uncompiled.scm" <<'X'
(define (double x) (list '* 2 x))
(define-macro (m x) (double x))
(display (m 21))
X
check "a file that does not compile runs" "$("$RVM" "$d/uncompiled.scm" 2>/dev/null)" 42
check "a file that does not compile is not shipped" "$(guild compile -o "$d/uncompiled.go" "$d/uncompiled.scm" >/dev/null 2>&1; echo $?) $(ls "$d" | grep -c uncompiled.go)" "1 0"

# Code compiled by the first release that had this format.  When it does
# not run any more, the format's number changes (docs/releasing.md).
old=tests/shipped/format-1
fresh
"$RVM" -L "$old/src" -C "$old/compiled" -c '(use-modules (old all)) (set-port-encoding! (current-output-port) "UTF-8") (for-each (lambda (r) (write r) (newline)) (results))' >"$d/old.txt" 2>&1
check "code of an earlier release" "$(diff "$old/results.txt" "$d/old.txt" && taken)" "all.scm shapes.scm "
check "what shipped code may name is there" "$("$RVM" tests/shipped/names.scm check tests/shipped/names.txt 2>&1)" ""
names=$(cat "$d/cache"/*.cps | LC_ALL=C grep -a -o -E '\(continue [0-9]+ \((primcall|prim) [^ )]+|\(branch [0-9]+ [0-9]+ [^ ]+' | sed 's/.* //' | sort -u | "$RVM" tests/shipped/names.scm used tests/shipped/names.txt 2>&1)
check "names.txt has all that the compiler writes (add these lines)" "$names" ""

rm -rf "$d"
exit $fail
