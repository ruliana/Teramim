;; numbers: fixnum arithmetic in a tight loop
(define (loop i acc)
  (if (= i 0) acc
      (loop (- i 1) (logand (+ (* acc 31) i (quotient i 7)) #xfffffff))))
(display (loop 60000000 1)) (newline)
