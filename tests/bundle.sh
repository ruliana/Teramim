#!/bin/sh
# `tera bundle` (docs/manual.md, Bundles): the file runs a program with
# nothing of Teramim but what is in it.
# Usage: tests/bundle.sh      (TERA names the tera to test; KEEP=DIR keeps
# the bundles there, for tests/bundle.sh --run DIR on another machine)
cd "$(dirname "$0")/.." || exit 2
TERA=${TERA:-$PWD/rvm/target/release/tera}
fail=0
. tests/times.sh
check() { lap "$1"; if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "FAIL $1: expected: $3"; echo "     got: $2"; fail=1; fi; }
d=$(cd "$(mktemp -d /tmp/tera-bundle-XXXXXX)" && pwd -P)
trap 'rm -rf "$d"' EXIT
export LANG=C.UTF-8 LC_ALL=C.UTF-8 XDG_CACHE_HOME=$d/cache
export RVM_CACHE="${RVM_CACHE:-$HOME/.cache/rvm}"

# The bundles in $1, run on this machine.
runs() {
  b=$1
  check "the first run" "$("$b/shop" a -h --batch 2>&1)" "shop (a -h --batch) 27 1"
  check "the second run" "$("$b/shop" 2>&1)" "shop () 27 1"
  check "found on PATH" "$(cd / && PATH=$b:$PATH shop 2>&1)" "shop () 27 1"
  check "what other programs are told does not count" "$(GUILE_LOAD_PATH=/nowhere GUILE_AUTO_COMPILE=0 RVM_CACHE=/dev/null/x RVM_OPT_LEVEL=2 "$b/shop" 2>&1)" "shop () 27 1"
  check "no home directory: under TMPDIR" "$(mkdir "$d/tmp"; env -u XDG_CACHE_HOME HOME=/dev/null TMPDIR="$d/tmp" "$b/shop" 2>&1; ls "$d/tmp")" "shop () 27 1
tera-bundles-$(id -u)"
  check "no place to unpack" "$(env -u XDG_CACHE_HOME HOME=/dev/null TMPDIR=/dev/null "$b/shop" 2>/dev/null; echo $?)" 71
  check "twelve first runs at once" "$(for i in 1 2 3 4 5 6 7 8 9 10 11 12; do XDG_CACHE_HOME=$d/race "$b/shop" 2>&1 & done | sort | uniq -c | tr -s ' '; wait)" " 12 shop () 27 1"
  check "and one tree is left" "$(ls -A "$d/race/tera-bundles" | wc -l | tr -d ' ')" 1
  check "a cut file" "$(head -c 3000000 "$b/shop" >"$d/cut"; chmod +x "$d/cut"; XDG_CACHE_HOME=$d/cut-cache "$d/cut" >/dev/null 2>&1; echo $?)" 71
  check "-e, data, load, eval, a module named late" "$("$b/all" x 2>&1)" "args (x)
data hello
module share/guile/site/3.0/lib/m.scm
loaded 3
late (late)"
  check "an error shows the source; status 1" "$("$b/all" fail 2>&1 | grep -e 'm.scm:3' -e '(car x)' | wc -l | tr -d ' ') $("$b/all" fail >/dev/null 2>&1; echo $?)" "2 1"
  check "exit status" "$("$b/all" quit; echo $?)" 7
  check "fibers and a web server" "$("$b/net" 2>/dev/null)" "42 200 hi"
  check "the compiler" "$("$b/comp" 2>&1)" "3"
}
if [ "$1" = --run ]; then runs "$2"; [ $fail -eq 0 ]; exit; fi

mkdir -p "$d/src/lib" "$d/src/data/sub" "$d/more" "$d/out"
cat >"$d/src/shop.scm" <<'X'
(use-modules (lib price) (srfi srfi-1) (ice-9 format))
(format #t "~a ~a ~a ~a\n" (basename (car (command-line))) (cdr (command-line))
        (total '((tea 2 7/2) (pot 1 20))) (fold + 0 '(1)))
X
cat >"$d/src/lib/price.scm" <<'X'
(define-module (lib price)
  #:use-module (ice-9 match)
  #:use-module (srfi srfi-9)
  #:export (total))
(define-record-type <line> (make-line qty price) line? (qty line-qty) (price line-price))
(define (total items)
  (apply + (map (lambda (l) (* (line-qty l) (line-price l)))
                (map (match-lambda ((n q p) (make-line q p))) items))))
X
cat >"$d/src/all.scm" <<'X'
#!/usr/bin/env -S tera -e main -s
!#
(use-modules (lib m) (ice-9 rdelim) (ice-9 match))
(define here (dirname (current-filename)))
(define (main args)
  (match (cdr args)
    (("fail") (first-of 5))
    (("quit") (exit 7))
    (args
     (format #t "args ~a\n" args)
     (format #t "data ~a\n" (call-with-input-file (string-append here "/data/sub/t.txt") read-line))
     (format #t "module ~a\n" (string-drop (where) (string-contains (where) "share/")))
     (load (string-append here "/data/conf.scm"))
     (format #t "loaded ~a\n" from-conf)
     (format #t "late ~a\n" ((module-ref (resolve-interface (list 'lib (string->symbol "late"))) 'late))))))
X
cat >"$d/src/lib/m.scm" <<'X'
(define-module (lib m) #:export (where first-of))
(define (where) (current-filename))
(define (first-of x) (list (car x)))
X
echo '(define-module (lib late) #:export (late)) (define (late) (quote (late)))' >"$d/more/late.scm"
mkdir "$d/more/lib" && mv "$d/more/late.scm" "$d/more/lib"
echo hello >"$d/src/data/sub/t.txt"
echo '(define from-conf (eval (quote (let ((x 1)) (+ x 2))) (current-module)))' >"$d/src/data/conf.scm"
cat >"$d/src/net.scm" <<'X'
(use-modules (fibers) (fibers channels) (web server) (web client) (web response) (ice-9 threads))
(define answer
  (run-fibers (lambda ()
                (let ((c (make-channel)))
                  (spawn-fiber (lambda () (put-message c 42)))
                  (get-message c)))))
(define socket (socket PF_INET SOCK_STREAM 0))
(bind socket AF_INET INADDR_LOOPBACK 0)
(listen socket 5)
(call-with-new-thread
 (lambda ()
   (run-server (lambda (request body) (values '((content-type . (text/plain))) "hi"))
               'http (list #:socket socket))))
(call-with-values
    (lambda () (http-get (format #f "http://127.0.0.1:~a/" (sockaddr:port (getsockname socket)))))
  (lambda (response body)
    (format #t "~a ~a ~a\n" answer (response-code response) body)
    (primitive-exit 0)))
X
sed -i.bak 's/(define socket (socket /(define socket ((@ (guile) socket) /' "$d/src/net.scm"
echo '(use-modules (system base compile)) (display (compile (quote (+ 1 2)))) (newline)' >"$d/src/comp.scm"

bundle() { "$TERA" bundle "$@" 2>&1; }
"$TERA" -c '#t' 2>/dev/null
check "tera bundle" "$(cd "$d/src" && bundle -L . shop.scm | sed 's/[0-9]* modules, .*/.../'; [ -x "$d/src/shop" ] && echo runs)" "shop: ...
runs"
mv "$d/src/shop" "$d/out/shop"
bundle -L "$d/src" -o "$d/shop" "$d/src/shop.scm" >/dev/null
check "equal programs unpack to one directory" "$(grep -a -c "$(grep -a -m 1 '^name=' "$d/shop")" "$d/out/shop")" 1
check "from another directory" "$(cd / && bundle -L "$d/src" -L "$d/more" -a "$d/src/data" -m '(lib late)' -o "$d/out/all" "$d/src/all.scm" | grep -v modules)" ""
check "the rest" "$(bundle -o "$d/out/net" "$d/src/net.scm" | grep -v modules; bundle -o "$d/out/comp" "$d/src/comp.scm" | grep -v modules)" ""
check "no compiler where none is asked for" "$(tail -n +"$(sed -n 's/.*tail -n +\([0-9]*\).*/\1/p' "$d/out/net" | head -1)" "$d/out/net" | gzip -dc | tar -tf - | grep -c -e language/cps -e rvm/lower)" 0
check "a module that is not there" "$(bundle -o "$d/out/no" "$d/src/shop.scm" | head -1; ls "$d/out" | grep -c no)" "error: there is no module (lib price)
0"
echo '(define-syntax dir (lambda (x) (dirname (assq-ref (syntax-source x) (quote filename))))) (display (dir))' >"$d/src/dir.scm"
check "a name of this machine in the code" "$(bundle -o "$d/no" "$d/src/dir.scm" | grep -c "warning: .*$d/src")" 1
check "options" "$(bundle; echo $?; bundle -x 2>/dev/null; bundle -m '(no such)' "$d/src/shop.scm" | head -1; bundle -a /etc/passwd "$d/src/shop.scm" | grep -c 'not below')" "tera bundle: no program
$(bundle --help)

2
tera bundle: unknown option, or one without its value: -x
$(bundle --help)

tera bundle: no such module: (no such)
1"
[ -z "$KEEP" ] || { mkdir -p "$KEEP" && cp "$d/out/"* "$KEEP/"; }
# The program is gone from where it was, and so is every other tera.
mv "$d/src" "$d/gone"; mv "$d/more" "$d/gone2"
runs "$d/out"
check "nothing says where it was made" "$(grep -rl -e "$d/src" -e "$d/more" "$d/cache" | wc -l | tr -d ' ')" 0

[ $fail -eq 0 ]
