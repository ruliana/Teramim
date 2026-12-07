;; Futures tree: fib 36 forking futures down to depth 6, then sequential.
(use-modules (ice-9 futures))
(define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
(define (pfib n d)
  (if (= d 0) (fib n)
      (let ((a (future (pfib (- n 1) (- d 1))))
            (b (pfib (- n 2) (- d 1))))
        (+ (touch a) b))))
(display (pfib (+ 35 (length (program-arguments))) 6)) (newline)
