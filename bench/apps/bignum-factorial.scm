;; numbers: bignum factorial
(define (fact n) (let lp ((i 1) (acc 1)) (if (> i n) acc (lp (+ i 1) (* acc i)))))
(define f (fact 20000))
(display (string-length (number->string f))) (newline)
(display (modulo f 1000000007)) (newline)
