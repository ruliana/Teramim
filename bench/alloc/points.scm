;; short-lived small vectors used as records
(define (make-point x y) (vector x y))
(define (px p) (vector-ref p 0))
(define (py p) (vector-ref p 1))
(define (add p q) (make-point (+ (px p) (px q)) (+ (py p) (py q))))
(define (norm1 p) (+ (abs (px p)) (abs (py p))))
(define (run n)
  (let lp ((i 0) (acc 0))
    (if (= i n) acc
        (lp (+ i 1) (+ acc (norm1 (add (make-point i 1) (make-point 2 (- i)))))))))
(display (run 1000000)) (newline)
