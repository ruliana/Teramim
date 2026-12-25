;; Plain recursion millions of calls deep, as Guile's stack allows.
(define (count n) (if (= n 0) 0 (+ 1 (count (- n 1)))))
(display (count 7000000)) (newline)
