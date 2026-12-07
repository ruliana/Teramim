;; par-map of a CPU-bound function: 64 x fib 30, no shared mutation.
;; N comes from the command line length so Guile cannot fold it at compile time.
(use-modules (ice-9 threads))
(define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
(define n (+ 29 (length (program-arguments))))
(define (go) (apply + (par-map fib (make-list 64 n))))
(display (go)) (newline)
