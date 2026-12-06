;; floats crossing function boundaries
(define (iter cr ci)
  (let lp ((zr 0.0) (zi 0.0) (k 0))
    (if (or (= k 100) (> (+ (* zr zr) (* zi zi)) 4.0))
        k
        (lp (+ (- (* zr zr) (* zi zi)) cr) (+ (* 2.0 zr zi) ci) (+ k 1)))))
(define (scale i n lo hi) (+ lo (* (- hi lo) (/ (exact->inexact i) (exact->inexact n)))))
(define (run n)
  (let lpy ((y 0) (sum 0))
    (if (= y n) sum
        (lpy (+ y 1)
             (let lpx ((x 0) (sum sum))
               (if (= x n) sum
                   (lpx (+ x 1) (+ sum (iter (scale x n -2.0 1.0) (scale y n -1.5 1.5))))))))))
(display (run 400)) (newline)
