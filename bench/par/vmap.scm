;; vector-map of a pure function, no annotation: 64 x fib 30. rvm runs it
;; in parallel (10.6); Guile runs it on one core.
(use-modules (rnrs base))
(define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
(define n (+ 29 (length (program-arguments))))
(define v (make-vector 64 n))
(define (go) (let ((r (vector-map fib v))) (+ (vector-ref r 0) (vector-ref r 63))))
(display (go)) (newline)
