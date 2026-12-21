;; Speculative tier (rvm/src/jit/spec.rs): calls inlined behind guards.
;; Each loop runs long enough to be compiled; then what flows to its
;; calls changes, fails inside the inlined code, or leaves it.
(use-modules (oop goops) (srfi srfi-9))

(define (fold-with f acc lst)
  (let loop ((acc acc) (lst lst))
    (if (null? lst) acc (loop (f acc (car lst)) (cdr lst)))))

(define (map-with f lst)
  (let loop ((lst lst) (out '()))
    (if (null? lst) (reverse out) (loop (cdr lst) (cons (f (car lst)) out)))))

(define xs (iota 5000))

;; Phase changes: another closure, then a primitive, then the first again
;; (guard misses, recompilation).
(define (adder k) (lambda (acc x) (+ acc (* k x))))
(define (phases)
  (let loop ((i 0) (out '()))
    (if (= i 12)
        (reverse out)
        (loop (+ i 1)
              (cons (case (modulo i 4)
                      ((0) (fold-with (adder 1) 0 xs))
                      ((1) (fold-with (adder 3) 0 xs))
                      ((2) (fold-with + 0 xs))
                      (else (fold-with max 0 xs)))
                    out)))))
(write (phases)) (newline)

;; Fixnums turn into bignums and flonums inside inlined arithmetic.
(write (fold-with (lambda (acc x) (* acc 3)) 1 (iota 200))) (newline)
(write (fold-with (lambda (acc x) (+ acc (/ x 2))) 0 xs)) (newline)
(write (fold-with (lambda (acc x) (+ acc (* x 0.5))) 0 xs)) (newline)

;; Errors raised in inlined code come out as the plain call raises them.
(define (try thunk)
  (catch #t thunk (lambda (key . args) (list 'caught key (and (pair? args) (car args))))))
(define pairs (append (map (lambda (x) (cons x x)) xs) (list 7)))
(write (try (lambda () (fold-with (lambda (acc p) (+ acc (car p))) 0 pairs)))) (newline)
(define v (make-vector 4000 1))
(write (try (lambda () (fold-with (lambda (acc i) (+ acc (vector-ref v i))) 0 xs)))) (newline)
(write (try (lambda () (fold-with (lambda (acc x) (+ acc (if (= x 4000) 'oops x))) 0 xs)))) (newline)
(write (try (lambda () (fold-with (lambda (acc x) (if (= x 4500) (throw 'mine x) (+ acc x))) 0 xs)))) (newline)

;; A tail call the inlined code cannot inline (it writes a top-level
;; variable): made for real.
(define seen '())
(define (note! acc x) (set! seen (cons x seen)) acc)
(write (fold-with (lambda (acc x) (if (zero? (modulo x 1000)) (note! acc x) (+ acc x))) 0 xs))
(write seen) (newline)

;; A non-tail call it cannot inline.
(write (fold-with (lambda (acc x) (+ (if (zero? (modulo x 1000)) (begin (note! acc x) 1) 0) acc)) 0 xs))
(write seen) (newline)

;; case-lambda: the clause for each argument count.
(define (summer)
  (case-lambda (() 0) ((acc) (list 'done acc)) ((acc x) (+ acc x))))
(define (reduce-with r lst)
  (let loop ((acc (r)) (lst lst))
    (if (null? lst) (r acc) (loop (r acc (car lst)) (cdr lst)))))
(write (reduce-with (summer) xs)) (newline)
(write (reduce-with (case-lambda (() '()) ((acc) (length acc)) ((acc x) (cons x acc))) xs)) (newline)

;; Nested closures (free variables chained), multiple values dropped.
(define (compose f g) (lambda (x) (f (g x))))
(write (fold-with + 0 (map-with (compose (lambda (x) (* x x)) (lambda (x) (- x 1))) xs))) (newline)
(write (fold-with + 0 (map-with (compose (lambda (x) (values x 1)) 1+) xs))) (newline)
(write (map-with (lambda (x) (if (= x 4999) (call-with-values (lambda () (values 1 2)) list) x)) (list-tail xs 4990))) (newline)

;; A generic function inside the inlined code.
(define-class <sq> () (side #:init-keyword #:side))
(define-class <rect> () (w #:init-keyword #:w) (h #:init-keyword #:h))
(define-generic area)
(define-method (area (s <sq>)) (* (slot-ref s 'side) (slot-ref s 'side)))
(define-method (area (r <rect>)) (* (slot-ref r 'w) (slot-ref r 'h)))
(define shapes (map (lambda (i) (if (even? i) (make <sq> #:side i) (make <rect> #:w i #:h 2))) (iota 3000)))
(write (fold-with (lambda (acc s) (+ acc (area s))) 0 shapes)) (newline)
(write (try (lambda () (fold-with (lambda (acc s) (+ acc (area s))) 0 (append shapes (list 'not-a-shape)))))) (newline)

;; A closure redefined at top level while its caller is compiled.
(define (step acc x) (+ acc x))
(define (run-step) (fold-with (lambda (acc x) (step acc x)) 0 xs))
(write (run-step))
(set! step (lambda (acc x) (- acc x)))
(write (run-step)) (newline)

;; Inlined code with side effects: after a store, a failure goes on in
;; the inlined callee (its frames rebuilt), not by calling it again.
;; Each case has its own loop: a loop recompiled too often stays plain.
(define-syntax-rule (define-fold name)
  (begin
    (define (name f acc lst)
      (let loop ((acc acc) (lst lst))
        (if (null? lst) acc (loop (f acc (car lst)) (cdr lst)))))
    ;; Not a constant: the compiler does not inline it at its one call.
    (set! name name)))
(define-fold fold-e1) (define-fold fold-e2) (define-fold fold-e3) (define-fold fold-e4)
(define-fold fold-e5) (define-fold fold-e6) (define-fold fold-e7) (define-fold fold-e8)
(define-fold fold-e9) (define-fold fold-e10) (define-fold fold-e11)
(define n 0)
(write (try (lambda () (fold-e1 (lambda (acc p) (set! n (+ n 1)) (+ acc (car p))) 0 pairs))))
(write n) (newline)
(define (sq x) (* x x))
(define (cube x) (* x x x))
(define (stepper)
  (let ((f sq) (k 0))
    (lambda (acc x)
      (set! k (+ k 1))
      (when (= x 3000) (set! f cube))
      (+ acc (f x) k))))
(write (fold-e2 (stepper) 0 xs)) (newline)
(define hist (make-vector 10 0))
(write (try (lambda ()
              (fold-e3 (lambda (acc x)
                           (let ((b (modulo x 10)))
                             (vector-set! hist b (+ 1 (vector-ref hist b)))
                             (+ acc (vector-ref v x))))
                         0 xs))))
(write hist) (newline)
(define log '())
(write (fold-e4 (lambda (acc x)
                    (when (zero? (modulo x 1250))
                      (set! log (cons x log))
                      (display "."))
                    (+ acc x))
                  0 xs))
(write log) (newline)
(define-record-type point (make-point x y) point? (x point-x) (y point-y set-point-y!))
(define pts (map (lambda (i) (make-point i (* 2 i))) xs))
(write (fold-e5 (lambda (acc p) (set-point-y! p (+ (point-y p) 1)) (if (point? p) (+ acc (point-y p)) acc)) 0 pts))
(write (cadr (try (lambda () (fold-e6 (lambda (acc p) (set-point-y! p 0) (+ acc (point-x p))) 0 (append pts '(oops)))))))
(write (point-y (car pts))) (newline)
;; A stateful step whose next step changes between runs (inner guard
;; misses after the store).
(define (every-other rf)
  (let ((on #t))
    (lambda (acc x)
      (set! on (not on))
      (if on (rf acc x) acc))))
(write (fold-e7 (every-other +) 0 xs))
(write (fold-e8 (every-other (lambda (a x) (+ a 1))) 0 xs))
(write (fold-e9 (every-other max) 0 xs)) (newline)
;; An error two inlined calls deep, after a store in the outer one.
(define k2 0)
(define (getter p) (+ 1 (car p)))
(set! getter getter)
(define (deep-step get)
  (lambda (acc p) (set! k2 (+ k2 1)) (+ acc (get p))))
(write (try (lambda () (fold-e11 (deep-step getter) 0 pairs))))
(write k2) (newline)
;; One shared loop, many procedures (variants per call site): stateless,
;; stateful, same code with other free variables, one that calls what
;; cannot be inlined, and an error after a store in a later variant.
(define-fold fold-e12)
(define k3 0)
(define (counting-step acc x) (set! k3 (+ k3 1)) (+ acc (vector-ref v x)))
(define (pipelines)
  (map (lambda (round)
         (list (fold-e12 (adder 2) 0 xs)
               (fold-e12 (every-other +) 0 xs)
               (fold-e12 (every-other max) 0 xs)
               (fold-e12 (lambda (acc x) (+ acc (apply max (list x 1)))) 0 xs)
               (fold-e12 + 0 xs)
               (try (lambda () (fold-e12 counting-step 0 (if (= round 2) (append xs '(9999)) xs))))
               k3))
       '(0 1 2)))
(write (pipelines)) (newline)
;; Generic functions at a loop's own call site (methods inlined behind
;; guards on the generic, its dispatcher and the classes): a method
;; added while the loop is compiled, next-method, an accessor, a second
;; argument's class, and a class redefined (its old instances migrate).
(define-fold fold-g1)
(define-generic weight)
(define-class <a> () (n #:init-keyword #:n #:getter n-of))
(define-class <b> (<a>))
(define-method (weight (x <a>)) (n-of x))
(define-method (weight (x <b>)) (+ 100 (next-method)))
(define as (map (lambda (i) (if (zero? (modulo i 3)) (make <b> #:n i) (make <a> #:n i))) (iota 3000)))
(define (by-weight acc x) (+ acc (weight x)))
(write (fold-g1 by-weight 0 as))
(define-method (weight (x <b>)) -1)
(write (fold-g1 by-weight 0 as))
(define-method (weight (x <integer>)) x)
(write (fold-g1 by-weight 0 (append as (iota 100))))
(define-fold fold-g2)
(write (fold-g2 (lambda (acc x) (+ acc (n-of x))) 0 as))
(define-generic pair-up)
(define-method (pair-up (x <a>) (y <integer>)) (+ (n-of x) y))
(define-method (pair-up (x <a>) (y <real>)) (inexact->exact (floor (+ (n-of x) y))))
(define-fold fold-g3)
(write (fold-g3 (lambda (acc x) (+ acc (pair-up x 1) (pair-up x 0.5))) 0 as)) (newline)
;; The generic called by the loop itself.
(define (sum-weights l)
  (let lp ((l l) (s 0)) (if (null? l) s (lp (cdr l) (+ s (weight (car l)))))))
(set! sum-weights sum-weights)
(write (list (sum-weights as) (sum-weights (append (iota 50) as))))
(define-method (weight (x <b>)) -2)
(write (sum-weights as)) (newline)
(define-class <a> () (n #:init-keyword #:n #:getter n-of) (extra #:init-value 7))
(write (sum-weights as))
(write (fold-g1 by-weight 0 as))
(write (try (lambda () (fold-g1 by-weight 0 (append as (list "no"))))))
(newline)
;; Inlined code that often stops where it cannot go on (a recursive
;; call, an error it raises, several values): the real frames go on
;; there, and the next compile leaves that procedure out.
(define (tree-sum t) (if (pair? t) (apply + (map-with tree-sum t)) t))
(define trees (map (lambda (i) (if (even? i) i (list i (list i 1) 2))) (iota 3000)))
(write (fold-with (lambda (acc t) (+ acc (tree-sum t))) 0 trees))
(define (checked x) (if (zero? (modulo x 7)) (throw 'seven x) x))
(write (fold-with (lambda (acc x) (+ acc (catch 'seven (lambda () (checked x)) (lambda (k v) (- v))))) 0 xs))
(define (two x) (if (odd? x) (values x 1) (values x 2)))
(write (fold-with (lambda (acc x) (call-with-values (lambda () (two x)) (lambda (a b) (+ acc a b)))) 0 xs))
(newline)
