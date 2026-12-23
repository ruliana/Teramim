;; Constants from 2^63 to 2^64-1 as the immediate operand of raw u64
;; arithmetic and comparisons, and their neighbours on both sides.
(define-syntax-rule (check k ...)
  (begin (check-one k) ...))

(define-syntax-rule (check-one k)
  (let ((fs (list (lambda (b) (+ k (logand b 7)))
                  (lambda (b) (- (+ k (logand b 7)) k))
                  (lambda (b) (- k (logand b 7)))
                  (lambda (b) (- (logand b 7) k))
                  (lambda (b) (* k (logand b 1)))
                  (lambda (b) (logior k (logand b 7)))
                  (lambda (b) (logand k (logand b #xffffffffffffffff)))
                  (lambda (b) (< (logand b #xffffffffffffffff) k))
                  (lambda (b) (> (logand b #xffffffffffffffff) k))
                  (lambda (b) (<= (logand b #xffffffffffffffff) k))
                  (lambda (b) (= (logand b #xffffffffffffffff) k)))))
    (write k) (newline)
    (for-each
     (lambda (f)
       ;; Hot enough to be compiled again.
       (let loop ((i 0))
         (when (< i 3000) (f i) (loop (+ i 1))))
       (write (map f (list 0 13 -1 k (- k 1) (+ k 1))))
       (newline))
     fs)))

(check 2147483647 2147483648 4294967295 4294967296
       2305843009213693951 2305843009213693952
       9223372036854775807 9223372036854775808 9223372036854775809
       12345678901234567890
       18446744071562067967 18446744071562067968
       18446744073709551608 18446744073709551615 18446744073709551616
       -1 -2147483649 -9223372036854775808 -9223372036854775809)
