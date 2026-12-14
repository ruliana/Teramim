;; Integer division of bignums and fixnums under every rounding mode.
(define big (expt 10 30))
(define xs (list big (- big) (+ big 7) (- (+ big 7)) (* big big) 17 -17 (expt 2 62) (- (expt 2 62)) (expt 2 61) 0))
(define ys (list 7 -7 big (- big) (+ big 1) (- (expt 2 62)) (expt 2 64) 1 -1 (- (* 3 big))))
(define ops (list quotient remainder modulo floor-quotient floor-remainder ceiling-quotient ceiling-remainder
                  truncate-quotient truncate-remainder euclidean-quotient euclidean-remainder
                  round-quotient round-remainder centered-quotient centered-remainder))
(for-each (lambda (op)
  (for-each (lambda (x) (for-each (lambda (y) (write (op x y)) (display " ")) ys)) xs)
  (newline)) ops)
(call-with-values (lambda () (floor/ (- big) 7)) (lambda (q r) (write (list q r)) (newline)))
