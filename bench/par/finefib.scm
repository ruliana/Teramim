;; A future at every call of fib, with no depth cut-off: what heartbeat
;; promotion is for (10.5). The forks are far finer than a task is worth.
(use-modules (ice-9 futures))
(define (pfib n)
  (if (< n 2) n
      (let ((a (future (pfib (- n 1))))
            (b (pfib (- n 2))))
        (+ (touch a) b))))
(display (pfib (+ 26 (length (program-arguments))))) (newline)
