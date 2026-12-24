;; `map' over a pure procedure runs in parallel by itself. An element raises
;; an error late, and every element after it never ends: the thread that waits
;; for the error must not start with one of those.
(define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
(define l (iota 300))
(define (one at)
  (catch 'first
    (lambda ()
      (map (lambda (x)
             (cond ((< x at) (fib 14))
                   ((= x at) (fib 27) (throw 'first x))
                   (else (let loop () (loop)))))
           l))
    (lambda (key x) (list key x))))
(for-each (lambda (at) (display (one at)) (newline)) '(20 40 80 120 170 250))
