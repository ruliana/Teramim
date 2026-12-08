;; numbers: pi digits by Gibbons' unbounded spigot (bignums)
(define (pi-digits n)
  (let lp ((q 1) (r 0) (t 1) (k 1) (m 3) (x 3) (count 0) (acc 0))
    (if (= count n)
        acc
        (if (< (+ (* 4 q) (- r t)) (* m t))
            (lp (* 10 q) (* 10 (- r (* m t))) t k
                (- (quotient (* 10 (+ (* 3 q) r)) t) (* 10 m)) x
                (+ count 1) (modulo (+ (* acc 10) m) 1000000007))
            (lp (* q k) (* (+ (* 2 q) r) x) (* t x) (+ k 1)
                (quotient (+ (* q (+ (* 7 k) 2)) (* r x)) (* t x)) (+ x 2)
                count acc)))))
(display (pi-digits 3000)) (newline)
