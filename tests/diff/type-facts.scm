;; The JIT leaves out a type check that an earlier test or operation
;; already made.  Each function is made hot with values of the expected
;; type, then run with values that break the pattern: a slot that changes
;; type in a loop, a value that arrives through a handler, a second
;; arity clause, a loop entered with the wrong type.
(define (warm f . args)
  (let lp ((i 0)) (when (< i 3000) (apply f args) (lp (+ i 1)))))
(define (try f . args)
  (catch #t (lambda () (apply f args)) (lambda (key . rest) (list 'error key))))
(define (show name f warm-args . cases)
  (apply warm f warm-args)
  (display name)
  (for-each (lambda (c) (display " ") (write (apply try f c))) cases)
  (newline))

;; pair? then car/cdr; the list ends in something that is no pair.
(define (sum-list l)
  (let lp ((l l) (acc 0))
    (if (pair? l) (lp (cdr l) (+ acc (car l))) (cons acc l))))
(show 'sum-list sum-list '((1 2 3)) '((1 2 . 3)) '(()) '(5) '(#(1 2)) '((1 a)))

;; car without a test, twice: the second relies on the first.
(define (two-cars x) (cons (car x) (car x)))
(show 'two-cars two-cars '((1)) '((a . b)) '(5) '(#f) '("s"))

;; A slot that holds a pair, then what its cdr is.
(define (walk x)
  (let lp ((x x) (n 0))
    (cond ((null? x) n)
          ((pair? x) (lp (cdr x) (+ n 1)))
          ((vector? x) (lp (vector-ref x 0) (+ n 10)))
          (else (list 'other x n)))))
(show 'walk walk '((1 2)) '((1 . #((2 3)))) '(#(#(#(())))) '((1 . 5)) '(#(a)))

;; Vector made here, then indexed; the index comes from the caller.
(define (fill n i v)
  (let ((r (make-vector n 0)))
    (vector-set! r i v)
    (vector-set! r 0 (vector-ref r i))
    r))
(show 'fill fill '(3 1 x) '(3 2 y) '(3 3 y) '(3 -1 y) '(3 a y) '(0 0 y) '(3 1.0 y))

;; A vector from the caller in a loop: the first use checks it.
(define (vsum v)
  (let lp ((i 0) (acc 0))
    (if (< i (vector-length v)) (lp (+ i 1) (+ acc (vector-ref v i))) acc)))
(show 'vsum vsum '(#(1 2 3)) '(#()) '((1 2)) '("abc") '(#(1 a)))

;; Writing to a literal (read-only) vector or pair after reading it.
(define (read-then-write v) (let ((x (vector-ref v 0))) (vector-set! v 0 x) v))
(show 'read-then-write read-then-write (list (vector 1 2)) (list (vector 'a)) (list (make-vector 0)) '(5))
(define (car-then-set p) (let ((x (car p))) (set-car! p (cdr p)) (set-cdr! p x) p))
(show 'car-then-set car-then-set (list (cons 1 2)) (list (cons 'a 'b)) '(5) '(#(1)))

;; The value changes type between the test and the use, through a handler.
(define (via-handler x)
  (let ((y (if (pair? x) x (list x))))
    (catch 'retry
      (lambda () (if (null? (cdr y)) (throw 'retry 'not-a-pair) (car y)))
      (lambda (key v) (set! y v) (if (pair? y) (car y) (list 'handler y))))))
(show 'via-handler via-handler '((1 2)) '(1) '((1)) '(#f))

;; Arity clauses: the same slot holds different things.
(define f2
  (case-lambda
    ((p) (if (pair? p) (car p) 'one))
    ((p q) (if (pair? q) (car q) (list 'two p)))
    ((p . rest) (if (pair? rest) (car rest) 'rest))))
(warm f2 '(1))
(warm f2 1 '(2))
(warm f2 1 2 3)
(display (list (try f2 5) (try f2 '(a)) (try f2 '(a) 5) (try f2 5 '(b)) (try f2 1 2 3 4))) (newline)

;; An integer test, then an index.
(define (pick v i) (if (exact-integer? i) (vector-ref v i) (list 'not-integer i)))
(show 'pick pick '(#(a b c) 1) '(#(a b c) 3) '(#(a b c) -1) '(#(a b c) 1.0) '((a b) 0)
      (list #(a) (expt 2 70)))

;; Records: struct? then a field.
(use-modules (srfi srfi-9))
(define-record-type box (make-box v) box? (v box-v set-box-v!))
(define-record-type crate (make-crate a b) crate? (a crate-a) (b crate-b))
(define (unbox x) (if (box? x) (box-v x) (list 'no-box x)))
(show 'unbox unbox (list (make-box 1)) (list (make-box 'z)) (list (make-crate 1 2)) '(5) '(#(1)))
(show 'box-v box-v (list (make-box 1)) (list (make-crate 1 2)) '(5))
(show 'crate-b crate-b (list (make-crate 1 2)) (list (make-box 1)) '(()))

;; A loop that is hot the first time it runs (entered in the middle).
(define (long-loop v n)
  (let lp ((i 0) (acc 0))
    (if (= i n) acc (lp (+ i 1) (+ acc (vector-ref v (modulo i (vector-length v))))))))
(display (long-loop #(1 2 3) 100000)) (newline)
(display (try long-loop '(1 2 3) 100000)) (newline)
(display (try long-loop #() 5)) (newline)
