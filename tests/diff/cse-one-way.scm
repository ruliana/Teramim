;; Guile's compiler raises `not found' on this one, so with an expected output of its own.
(use-modules (rnrs bytevectors))
;; A type test whose answer the store before it has shown, and whose two ways are one.
(define (known b p q)
  (if (not (and (exact-integer? q) (<= 0 q 9))) (throw 'wrong q))
  (let ((i 0) (x p) (y q))
    (let inner ((j i) (x x) (y y))
      (if (< j 3)
          (begin
            (if (and (exact-integer? j) (<= -100 j 100)) (bytevector-u8-set! b (logand i 15) (logand j 255)))
            (inner (+ j 1) (if (bytevector? b) (bytevector-length b) 0) x))))))
(set! known known)
(write (let ((b (make-bytevector 4 7))) (known b 1 2) b)) (newline)
