;;; `(%effect-of f #t)': #f promises that the answer of F depends on its
;;; arguments alone (docs/architecture.md 10.6).  rvm-only.
(use-modules (srfi srfi-1) (srfi srfi-9) (ice-9 match) (ice-9 format) (ice-9 i18n))

(define wrong 0)
(define-syntax check
  (syntax-rules ()
    ((_ constant? f ...)
     (begin
       (let ((why (%effect-of f #t)))
         (unless (eq? constant? (not why))
           (set! wrong (+ wrong 1))
           (write (list 'f why)) (newline)))
       ...))))

(define-record-type <point> (make-point x y) point? (x point-x set-point-x!) (y point-y))
(define size 10)
(define counter 0)
(define table (vector 1 2 3))
(define quoted '(1 2 3))
(define quoted-vector #(1 2))
(define text "abc")
(define made (string-append "a" "b"))
(define later (list 1 2))
(define hash (make-hash-table))
(define parameter (make-parameter 1))
(define fluid (make-fluid 1))
(define origin (make-point 0 0))
(define (area x) (* x size))
(define (count!) (set! counter (+ counter 1)) counter)
(define (adder a) (lambda (x) (+ x a)))

;; What it reads never changes.
(check #t
  (lambda (x) (* x x)) (lambda (x) (+ x size)) (lambda (i) (list-ref quoted i)) (lambda (i) (vector-ref quoted-vector i))
  (lambda () (string-length text)) (lambda (l) (map area l)) (lambda (l) (sort l <)) (lambda (l) (fold + 0 (filter even? l)))
  (lambda (l) (car l)) (lambda (v i) (vector-ref v i)) (lambda (h k) (hash-ref h k))
  make-point point-x point? (lambda (p) (+ (point-x p) 1)) (lambda () (make-point 1 2))
  (adder 3) (compose (adder 1) (adder 2)) (lambda (x) (let ((v (vector 1 x))) (vector-set! v 0 5) (vector-ref v 0)))
  (lambda (s) (string-tokenize s)) (lambda (s) (string-trim s)) (lambda (x) (format #f "~a ~s" x size))
  (lambda (x) (object->string x)) (lambda (x) (match x ((a b) a) (_ #f))) (lambda (l) (delete-duplicates l))
  (lambda (s) (string->number s)) (lambda (s) (string-upcase s)) (lambda (l) (assoc 1 l)) iota string-join car)

;; It may.
(check #f
  (lambda (x) (+ x counter)) (lambda (i) (vector-ref table i)) (lambda () (string-length made)) (lambda () (car later))
  (lambda (x) (hash-ref hash x)) (lambda () (parameter)) (lambda () (fluid-ref fluid)) (lambda () (point-x origin))
  (lambda () origin) (adder (list 1)) (lambda (x) (hashq x 10)) (lambda () (current-output-port)) (lambda () (current-module))
  (lambda (l) (map (lambda (x) (+ x counter)) l)) (compose (adder 1) (lambda (x) (+ x counter)))
  fluid-ref current-output-port string-locale<?)

;; Not pure at all.
(check #f count! (lambda () (random 5)) (lambda () (display 1)) (lambda (f) (f 1)) (lambda (x) (not-defined-anywhere x)))

;; Captured variables.  The compiler keeps the ones that are assigned in
;; boxes, and also those of definitions that refer to each other; several
;; functions share them in pairs and vectors.
(define (keep . fs) (apply values fs))
(define-values (get set) (let ((x 0)) (keep (lambda () x) (lambda (v) (set! x v)))))
(define-values (get-pair set-pair) (let ((p (cons 0 1))) (keep (lambda () (car p)) (lambda (v) (set-car! p v)))))
(define-values (get-vector set-vector)
  (let ((v (vector 1 2))) (keep (lambda () (vector-ref v 0)) (lambda (x) (vector-set! v 0 x)))))
(define (own a b) (let ((p (cons a b))) (lambda () (+ (car p) (cdr p)))))
(define summed
  (let ((x 0))
    (let lp ((i 0)) (if (< i 3) (begin (set! x (+ x i)) (lp (+ i 1)))))
    (lambda () x)))
(define-values (even odd)
  (letrec* ((even (lambda (n) (if (= n 0) limit (odd (- n 1)))))
            (limit (string->number "12"))
            (odd (lambda (n) (if (= n 0) (- limit) (even (- n 1))))))
    (keep even odd)))
(define seen (vector #f))
(define-values (known unknown)
  (letrec* ((f (lambda () (g))) (n (let ((v (vector 1))) (vector-set! seen 0 v) v)) (m (string->number "3")) (g (lambda () (vector-ref n 0))) (h (lambda () m)))
    (keep (lambda () (h)) (lambda () (f)))))
(check #t (own 1 2) even odd known)
(check #f get set get-pair set-pair get-vector set-vector (own (list 1) 2) summed unknown)

;; Asked too early: the variable gets its value later.  (Written: whether
;; it may change, the last question first.)
(define early #f)
(define (ask f) (set! early (cons (and (%effect-of f #t) #t) (or early '()))))
(define (box-later k) (let* ((x #f) (f (lambda () x))) (k f) (set! x (string->number "5")) (k f) f))
(define (pair-later k) (let* ((p (cons 0 1)) (f (lambda () (car p)))) (k f) (set-car! p 9) (k f) f))
(define (pair-later* k) (let* ((p (cons #f 1)) (f (lambda () (car p)))) (k f) (set-car! p 9) f))
(define (knot-later k) (letrec* ((f (lambda () (h))) (x (begin (k f) (string->number "5"))) (h (lambda () x))) (k f) f))
(for-each (lambda (g) (g ask)) (list box-later pair-later pair-later*))
(write early) (newline)
(set! early #f)
(false-if-exception (knot-later ask))
(write early) (newline)

;; Assigned by code of another unit, that has not run.
(define shared 5)
(define (unit exp) ((@ (system base compile) compile) exp #:env (current-module)))
(define user (unit '(lambda (x) (+ x shared))))
(check #t user)
(define change! (unit '(lambda () (set! shared 6))))
(check #f user)

;; Why.
(define (names why) (map (lambda (x) (if (procedure? x) (procedure-name x) x)) why))
(define (outer x) (list (inner x)))
(define (inner x) (parameter))
(define (reader x) (count x))
(define (count x) counter)
(write (names (%effect-of reader #t))) (newline)
(write (last (%effect-of outer #t))) (newline)

(write (list 'wrong wrong))
(newline)
