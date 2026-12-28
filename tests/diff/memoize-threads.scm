;; Threads that make the first call of a memoized procedure at the same moment:
;; one of them warns that it is not proven constant, once.
(use-modules (teramim memoize) (ice-9 threads))
(define warnings (open-output-string))
(current-warning-port warnings)
(define calls 0)
(define (first-calls)
  (let ((f (memoize (lambda (x) (set! calls (+ calls 1)) x))))
    (par-map f (iota 8))))
(define (times n) (when (> n 0) (first-calls) (times (- n 1))))
(times 200)
(write (string-count (get-output-string warnings) #\newline)) (newline)
