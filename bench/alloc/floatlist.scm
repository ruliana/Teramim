;; floats in lists, higher-order functions
(define (iota-f n) (let lp ((i n) (l '())) (if (= i 0) l (lp (- i 1) (cons (* 0.5 (exact->inexact i)) l)))))
(define (fold f acc l) (if (null? l) acc (fold f (f acc (car l)) (cdr l))))
(define (run k acc)
  (if (= k 0) acc
      (run (- k 1)
           (+ acc (fold + 0.0 (map (lambda (x) (* x 1.5)) (iota-f 1000)))))))
(display (run 1000 0.0)) (newline)
