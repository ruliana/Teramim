;; An order that depends on the schedule: par-map elements and two
;; threads note themselves in a shared list. tests/stress/det-replay.sh
;; checks that one seed of the schedule always prints the same order.
(use-modules (ice-9 threads))
(define m (make-mutex))
(define order '())
(define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
(define (note x) (with-mutex m (set! order (cons x order))))
(par-map (lambda (i) (fib (+ 12 (modulo (* i 7) 5))) (note i)) (iota 40))
(define t (call-with-new-thread (lambda () (do ((i 0 (+ i 1))) ((= i 5)) (fib 15) (note (list 't i))))))
(do ((i 0 (+ i 1))) ((= i 5)) (fib 15) (note (list 'main i)))
(join-thread t)
(display (reverse order)) (newline)
