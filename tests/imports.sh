#!/bin/sh
# The exporter compiles a file's missing imports ahead, in forks of itself
# (export.scm, `export-imports!').  That must show in nothing but the time:
# what each file compiles to, errors, import cycles, interrupts.
# Usage: tests/imports.sh   (RVM names the tera to test)
cd "$(dirname "$0")/.." || exit 2
RVM=${RVM:-$PWD/rvm/target/release/tera}
d=$(mktemp -d /tmp/tera-imports-XXXXXX)
fail=0
check() { if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "FAIL $1: expected: $3"; echo "     got: $2"; fail=1; fi; }
# A cache with nothing but the compiler, for each part.
echo '#t' >"$d/empty.scm"
RVM_CACHE=$d/compiler "$RVM" "$d/empty.scm"
fresh() { rm -rf "$d/cache"; cp -Rp "$d/compiler" "$d/cache"; }
export RVM_CACHE=$d/cache GUILE_LOAD_PATH=$d
run() { "$RVM" "$@" 2>&1; }
# Whether module NAME compiles to the same again, now that all it imports
# is in the cache.
again() {
  mv "$RVM_CACHE/$1.scm"-*.cps "$d/ahead" && rm "$RVM_CACHE/$1.scm"-*.rvc || return
  run -c "(use-modules (t $1))" >/dev/null
  cmp "$d/ahead" "$RVM_CACHE/$1.scm"-*.cps
}

# A module for each shape of import; top.scm reaches them all.
mkdir "$d/t"
module() { # NAME CLAUSES BODY
  printf '(define-module (t %s)%s)\n%s\n' "$1" "$2" "$3" >"$d/t/$1.scm"
}
module macro ' #:export (twice)' '(define-syntax-rule (twice x) (* 2 x))
(eval-when (expand) (display "printed while it is expanded\n"))'
module number ' #:use-module (t macro) #:export (six)' '(define (six) (twice 3))'
module left ' #:use-module ((t number) #:prefix b:) #:use-module (t macro) #:export (left)' '(define (left) (twice (b:six)))'
module right ' #:use-module (t number) #:export (right)' '(define (right) (+ 1 (six)))'
module called ' #:export (called)' "(define called 'by-a-call)"
module broken '' '(define (broken) (if))'
cat >"$d/t/r6.scm" <<'E'
(library (t r6) (export r6) (import (rnrs base) (only (t number) six) (srfi :1))
  (define (r6) (fold + 0 (list (six) 1))))
E
module top ' #:use-module (t left) #:use-module (t right) #:use-module (t r6) #:export (top)' "
(define (top) (list (left) (right) (r6)
                    (module-ref (resolve-interface '(t called)) 'called)))
(define never-loaded '((t broken) (t none) (t)))"
echo '(use-modules (t top)) (write (top)) (newline)' >"$d/prog.scm"
want='(12 7 7 by-a-call)'
fresh
check "imports of every shape" "$(run "$d/prog.scm" | tail -1)" "$want"
modules="macro number left right called r6 top"
check "compiled again: from the cache" "$(run "$d/prog.scm")" "$want"
same=
for m in $modules; do again $m && same="$same$m "; done
check "same code as when compiled last" "$same" "$modules "

# One processor.
if command -v taskset >/dev/null; then
  fresh
  check "one processor" "$(taskset -c 0 "$RVM" "$d/prog.scm" 2>/dev/null | tail -1)" "$want"
fi

# With the REPL's kind of code.
fresh
check "at a REPL" "$(echo '(use-modules (t top)) (top)' | "$RVM" -q 2>/dev/null | grep -c 'by-a-call')" 1

# Modules that import each other.
module ping ' #:use-module (t pong) #:export (ping)' '(define (ping n) (if (zero? n) (quote ping) (pong (- n 1))))'
module pong ' #:use-module (t ping) #:export (pong)' '(define (pong n) (if (zero? n) (quote pong) (ping (- n 1))))'
echo '(use-modules (t ping)) (write (ping 7)) (newline)' >"$d/cycle.scm"
fresh
check "import cycle" "$(run "$d/cycle.scm" | tail -1)" pong
check "import cycle, cached" "$(run "$d/cycle.scm" | tail -1)" pong

# Modules that an autoload brings while a file is compiled, each the next:
# found by no reading, and the compiler that needs them evaluates them,
# without another compiler for each (Guix: 200 processes, and no end).
# Every expansion notes its process.
i=0
while [ $i -lt 12 ]; do
  next=$(((i + 1) % 12))
  module "auto$i" " #:autoload (t auto$next) (value$next) #:export (value$i)" "
(define (value$i n) (if (zero? n) $i (value$next (- n 1))))
(define-syntax here (lambda (s) (datum->syntax s (if (getenv \"PIDS\") (let ((p (open-file (getenv \"PIDS\") \"a\"))) (write (getpid) p) (newline p) (close-port p) (value$i 11)) 0))))
(define v (here))"
  i=$next
  [ $i -eq 0 ] && break
done
echo '(use-modules (t auto0)) (write (value0 14)) (newline)' >"$d/autoloads.scm"
fresh
: >"$d/pids"
check "autoloads in a circle" "$(PIDS=$d/pids run "$d/autoloads.scm" | tail -1)" 2
check "autoloads in a circle: compilers" "$([ "$(sort -u "$d/pids" | wc -l)" -le 30 ] && echo few || sort -u "$d/pids" | wc -l)" few

# An import that does not compile: the error is the program's, once, and
# the same with the good imports cached and not.
module user ' #:use-module (t number) #:use-module (t broken) #:export (x)' '(define x 1)'
echo '(use-modules (t left) (t user)) (display x)' >"$d/bad.scm"
fresh
first=$(run "$d/bad.scm"); status=$?
check "broken import: status" "$status" 1
check "broken import: reported once" "$(echo "$first" | grep -c 'bad .if. form\|bad `if`\|source expression failed\|broken.scm:2')" 1
check "broken import: same report again" "$(run "$d/bad.scm")" "$(echo "$first" | grep -v 'printed while')"
module broken '' '(define broken 1)'
check "broken import: repaired" "$(run "$d/bad.scm" | tail -1)" 1

# Stopped in the middle: nothing keeps running, and nothing is broken.
i=0
while [ $i -lt 12 ]; do
  i=$((i + 1))
  module "long$i" ' #:use-module (ice-9 match)' "$(j=0; while [ $j -lt 60 ]; do j=$((j + 1)); echo "(define (f$j x) (match x ((a b . c) (list a b (f$j c))) (#(a b) (vector b a)) (_ x)))"; done)"
  echo "(use-modules (t long$i))"
done >"$d/long.scm"
fresh
# (-ww: macOS cuts the lines to 79 columns otherwise.)
processes() { ps -A -ww -o stat= -o args= | grep "$d/[l]ong.scm" | grep -v '^Z'; }
cat >"$d/interrupt.scm" <<E
(let ((pid (primitive-fork)))
  (when (zero? pid)
    (setpgid 0 0)
    (execl "$RVM" "tera" "$d/long.scm"))
  (read-char)
  (kill (- pid) SIGINT)
  (waitpid pid))
E
# Interrupted once the program, its exporter and a fork of that are there.
{
  i=0
  while [ "$(processes | wc -l)" -lt 3 ] && [ $i -lt 300 ]; do i=$((i + 1)); sleep 0.1; done
  processes | wc -l | tr -d ' ' >"$d/running"
  echo
} | RVM_CACHE=$d/cache "$RVM" "$d/interrupt.scm" 2>/dev/null
check "interrupted: was compiling" "$([ "$(cat "$d/running")" -ge 3 ] && echo yes)" yes
sleep 1
check "interrupted: nothing left" "$(processes)" ""
check "interrupted: not finished" "$([ "$(ls "$d/cache" | grep -c '^long[0-9]*\.scm.*cps$')" -lt 12 ] && echo yes)" yes
check "interrupted: next run" "$(run "$d/long.scm")" ""

# A program that forks while its files are still being read ahead: the
# child has no thread that would bring them.  (On one processor the
# threads are still at it when the program starts.)
one=$(command -v taskset >/dev/null && echo "taskset -c 0")
cat >"$d/fork.scm" <<'E'
(define pid (primitive-fork))
(use-modules (t top) (ice-9 match) (ice-9 textual-ports))
(when (zero? pid) (primitive-_exit (if (equal? (length (top)) 4) 0 1)))
(write (status:exit-val (cdr (waitpid pid))))
E
run "$d/fork.scm" >/dev/null
out=; i=0
while [ $i -lt 40 ]; do i=$((i + 1)); out="$out$($one timeout 20 "$RVM" "$d/fork.scm" 2>/dev/null)"; done
check "fork at the start, 40 times" "$out" "0000000000000000000000000000000000000000"

rm -rf "$d"
exit $fail
