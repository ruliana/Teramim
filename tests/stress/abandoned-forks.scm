;; Nested par-map whose inner calls all throw: every inner par-map
;; abandons the fork of its tail, which a worker may be running when the
;; task that made it ends (tests/stress/par-seeds.sh). Found by P15 in CI:
;; a thief folded its heap into the heap of the task that had abandoned
;; the fork, and two threads allocated from one heap.
(use-modules (ice-9 futures) (ice-9 threads) (ice-9 atomic) (srfi srfi-1))
(define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
(define shared (make-vector 8 '()))
(define tbl (make-hash-table))
(define etbl (make-hash-table))
(define keys (list->vector (map (lambda (i) (list 'k i)) (iota 8))))
(define m (make-mutex))
(define counter (make-atomic-box 0))
(define p (make-parameter 'p0))
(define (bump!)
  (let loop ((old (atomic-box-ref counter)))
    (let ((seen (atomic-box-compare-and-swap! counter old (+ old 1))))
      (if (eqv? seen old) old (loop seen)))))
(define (push! k v) (with-mutex m (vector-set! shared k (cons v (vector-ref shared k)))))
(define (show x) (call-with-output-string (lambda (port) (write x port))))
(define (work0 i) (let ((x (number->string (* i 8)))) (with-mutex m (hash-set! tbl (list 1 i) x)) (length (list x))))
(write (par-map work0 (iota 2)))
(newline)
(define (work1 i) (let ((x (fib (+ 7 (modulo i 5))))) (gc) x))
(write (par-map work1 (iota 10)))
(newline)
(define (work2 i) (catch 'boom (lambda () (par-map (lambda (j5) (if (= j5 1) (throw 'boom (list j5 i)) (number->string (* j5 7)))) (iota 6))) (lambda (key x) (list 'caught x))))
(write (par-map work2 (iota 5)))
(newline)
(write (atomic-box-ref counter)) (newline)
(write (map (lambda (l) (sort (map show l) string<?)) (vector->list shared))) (newline)
(write (sort (hash-map->list (lambda (k v) (show (cons k v))) tbl) string<?)) (newline)
(write (sort (hash-map->list (lambda (k v) (show (cons k v))) etbl) string<?)) (newline)

