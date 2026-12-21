;; Speculative tier (rvm/src/jit/spec.rs): calls inlined behind guards.
;; Each loop runs long enough to be compiled; then what flows to its
;; calls changes, fails inside the inlined code, or leaves it.
(use-modules (oop goops))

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
