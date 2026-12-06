(define (g v) (let ((x (* (vector-ref v 2) -4))) (< 2 (if (< x -11) 0 (let loop ((i 0) (a x)) (if (< i 9) (loop (+ i 1) (modulo (+ a a) 100000)) a))))))
(write (g (vector 1 2 -4)))
(newline)
