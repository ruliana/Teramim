#!/bin/sh
# Code-cache tests (M7): a changed macro recompiles the files expanded
# against it; the cache stays under RVM_CACHE_LIMIT; `rvm --cache`.
# Usage: tests/cache.sh   (uses RVM_CACHE if set, else a fresh one)
cd "$(dirname "$0")/.." || exit 2
RVM=${RVM:-$PWD/rvm/target/release/tera}
export RVM_CACHE=${RVM_CACHE:-$(mktemp -d /tmp/rvm-cache-test-XXXXXX)}
d=$(mktemp -d /tmp/rvm-cache-src-XXXXXX)
fail=0
. tests/times.sh
check() { lap "$1"; if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "FAIL $1: expected $3, got $2"; fail=1; fi; }
mkdir -p "$d/lib"
cat >"$d/lib/m.scm" <<'X'
(define-module (lib m) #:export (twice))
(define-syntax twice (syntax-rules () ((_ x) (* 2 x))))
X
cat >"$d/prog.scm" <<X
(add-to-load-path "$d")
(use-modules (lib m))
(display (twice 21))
(newline)
X
check "first run" "$("$RVM" "$d/prog.scm")" 42
check "cached run" "$("$RVM" "$d/prog.scm")" 42
# (Of the same size.)
sleep 1
sed -i 's/(\* 2 x)/(* 3 x)/' "$d/lib/m.scm"
check "macro edited: user recompiled" "$("$RVM" "$d/prog.scm")" 63
sed -i 's/(\* 3 x)/(* 2 x)/' "$d/lib/m.scm"
check "macro restored" "$("$RVM" "$d/prog.scm")" 42
# A file written again with the same content (a checkout, a copy) is the
# same file: its entry stays, and so do those of the files that use it.
entries() { ls -i "$RVM_CACHE" | grep ' \(m\|prog\)\.scm-' | sort; }
before=$(entries)
check "entries to compare" "$(echo "$before" | wc -l)" 4
touch "$d/lib/m.scm" "$d/prog.scm"
check "timestamps changed" "$("$RVM" "$d/prog.scm")" 42
check "timestamps changed: nothing recompiled" "$(entries)" "$before"
# Another load path that finds the same files takes their entries; one that
# finds another file for an import with macros does not.
mkdir -p "$d/empty" "$d/other/lib"
cat >"$d/lib/u.scm" <<X
(define-module (lib u) #:use-module (lib m) #:export (six))
(define (six) (twice 3))
X
sed 's/(\* 2 x)/(* 5 x)/' "$d/lib/m.scm" >"$d/other/lib/m.scm"
echo '(use-modules (lib u)) (display (six))' >"$d/six.scm"
six() { "$RVM" "$@" -s "$d/six.scm"; }
users() { ls -i "$RVM_CACHE" | grep ' \(m\|u\|six\)\.scm-.*\.cps' | sort; }
check "a load path" "$(six -L "$d")" 6
before=$(users)
check "the same files on another path" "$(six -L "$d/empty" -L "$d")" 6
check "the same files on another path: nothing compiled" "$(users)" "$before"
check "another file for an import" "$(six -L "$d/other" -L "$d")" 15
check "the first path again" "$(six -L "$d")" 6
cp "$d/other/lib/m.scm" "$d/empty/m.scm"
check "a file that no import finds" "$(six -L "$d/empty" -L "$d")" 6
mkdir "$d/empty/lib" && mv "$d/empty/m.scm" "$d/empty/lib"
check "the file is found now" "$(six -L "$d/empty" -L "$d")" 15
# Size limit: with a 1 MB limit the next write trims everything but
# rvm's compiler (never evicted), so the program's own entries go.
before=$(du -sk "$RVM_CACHE" | cut -f1)
echo '(display "x")' >"$d/other.scm"
RVM_CACHE_LIMIT=1 "$RVM" "$d/other.scm" >/dev/null
after=$(du -sk "$RVM_CACHE" | cut -f1)
left=$(ls "$RVM_CACHE" | grep -c '^\(m\|prog\)\.scm-')
[ "$after" -lt "$before" ] && [ "$left" -eq 0 ] && echo "ok   limit enforced (${before} KB -> ${after} KB, compiler kept)" || { echo "FAIL limit: ${after} KB, $left program entries left"; fail=1; }
"$RVM" --cache show | grep -q "^compiler: cached" && echo "ok   compiler kept" || { echo "FAIL compiler evicted"; fail=1; }
"$RVM" --cache show | grep -q "^size:" && echo "ok   --cache show" || { echo "FAIL --cache show"; fail=1; }
"$RVM" --cache clear >/dev/null
n=$(ls "$RVM_CACHE" | wc -l)
check "--cache clear" "$n" 0
rm -rf "$d"
exit $fail
