(define (fsum n) (let loop ((i 0) (acc 0.0)) (if (= i n) acc (loop (+ i 1) (+ acc (* 0.5 i))))))
(display (fsum 100000000)) (newline)
