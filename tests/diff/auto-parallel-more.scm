;; Automatic parallelism beyond one-vector `vector-map' (M11): several
;; vectors, `vector-for-each', SRFI 43's index-passing loops and
;; `vector-map!', `array-map!'. The output must be what the sequential
;; loops print.
(use-modules ((srfi srfi-43) #:prefix s43:))
(define r6-map (@ (rnrs base) vector-map))
(define r6-for-each (@ (rnrs base) vector-for-each))
(define r7-map (@ (scheme base) vector-map))
(define r7-for-each (@ (scheme base) vector-for-each))

(define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
(define v (list->vector (iota 300)))
(define w (list->vector (map (lambda (i) (* 2 i)) (iota 300))))
(define (sum vec) (apply + (vector->list vec)))

;; Several vectors.
(display (sum (r6-map (lambda (x y) (+ (fib (modulo x 15)) y)) v w))) (newline)
(display (sum (r7-map (lambda (x y z) (+ x y z)) v w v))) (newline)
(display (r7-map + (vector 1 2 3) (vector 10 20))) (newline)
(display (catch #t (lambda () (r6-map + (vector 1 2 3) (vector 10 20))) (lambda (k . a) k))) (newline)

;; SRFI 43: the index comes first; the shortest vector decides.
(display (sum (s43:vector-map (lambda (i x) (* i (fib (modulo x 12)))) v))) (newline)
(display (s43:vector-map (lambda (i x y) (list i x y)) (vector 'a 'b 'c) (vector 1 2))) (newline)
(let ((t (vector-copy v)))
  (s43:vector-map! (lambda (i x) (+ i x (fib 10))) t)
  (display (sum t)) (newline))

;; vector-map! stores the elements before the one that raises.
(let ((t (vector-copy v)))
  (display (catch #t
             (lambda () (s43:vector-map! (lambda (i x) (if (= i 200) (car i) (- x))) t))
             (lambda (k . a) k)))
  (display (list (vector-ref t 0) (vector-ref t 199) (vector-ref t 200) (vector-ref t 299)))
  (newline))

;; for-each over a pure procedure: errors are those of the loop in order.
(display (r6-for-each (lambda (x) (fib (modulo x 10))) v)) (newline)
(display (catch #t
           (lambda () (r7-for-each (lambda (x y) (if (> x 100) (vector-ref w (* 10 x)) (+ x y))) v w))
           (lambda (k . a) k)))
(newline)
(display (catch #t
           (lambda () (s43:vector-for-each (lambda (i x) (if (= 0 (modulo i 50)) (vector-ref v (+ 1000 i)) x)) v))
           (lambda (k . a) k)))
(newline)
;; An impure procedure still runs in order.
(define seen '())
(r6-for-each (lambda (x) (set! seen (cons x seen))) (vector 1 2 3 4 5))
(display seen) (newline)

;; array-map!: rank 1 and 2, typed and shared arrays.
(let ((a (make-array 0 300)))
  (array-map! a (lambda (x y) (+ (fib (modulo x 14)) y)) v w)
  (display (apply + (array->list a))) (newline))
(let ((a (make-array 0 '(1 20) '(-3 7)))
      (b (make-array 0 '(1 20) '(-3 7))))
  (array-index-map! b (lambda (i j) (* i j)))
  (array-map! a (lambda (x) (fib (+ 5 (modulo x 10)))) b)
  (display (array-ref a 20 7)) (display " ")
  (display (apply + (map (lambda (row) (apply + row)) (array->list a)))) (newline))
(let ((a (make-typed-array 'f64 0. 100))
      (src (make-shared-array w (lambda (i) (list (* 2 i))) 100)))
  (array-map! a (lambda (x) (exact->inexact (/ x 4))) src)
  (display (array-ref a 99)) (newline))
;; array-map! stores the elements before the one that raises.
(let ((a (make-array 'x 10)))
  (display (catch #t (lambda () (array-map! a (lambda (x) (if (= x 6) (car x) (* x x))) (list->array 1 (iota 10)))) (lambda (k . r) k)))
  (display a) (newline))
;; array-map-in-order! keeps the order for an impure procedure.
(let ((a (make-array 0 5)) (n 0))
  (array-map-in-order! a (lambda (x) (set! n (+ n 1)) (list x n)) (list->array 1 '(a b c d e)))
  (display a) (newline))
