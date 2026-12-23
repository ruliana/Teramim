;; Integer operations on a sum with a constant that is no integer.
;; Guile's compiler stops on many of these (docs/guile-bugs.md, G45):
;; expected are the errors its evaluator raises.
(define-syntax-rule (try e) (catch #t (lambda () e) (lambda (key . rest) key)))

(define-syntax-rule (check k ...)
  (begin (check-sum k (+ k)) ... (check-sum k (- k)) ...))

(define-syntax-rule (check-sum k (op c))
  (for-each
   (lambda (f) (write (list 'op k (try (f 2)) (try (f 13)))) (newline))
   (list (lambda (b) (logand (op c (if (and (exact-integer? b) (<= 0 b 7)) b 0)) 5))
         (lambda (b) (logior (op c (if (and (exact-integer? b) (<= 0 b 7)) b 0)) 5))
         (lambda (b) (logxor (op c (if (and (exact-integer? b) (<= 0 b 7)) b 0)) -3))
         (lambda (b) (logtest 5 (op c (if (and (exact-integer? b) (<= 0 b 7)) b 0))))
         (lambda (b) (lognot (op c (if (and (exact-integer? b) (<= 0 b 7)) b 0))))
         (lambda (b) (ash (op c (if (and (exact-integer? b) (<= 0 b 7)) b 0)) 60))
         (lambda (b) (ash (op c (if (and (exact-integer? b) (<= 0 b 7)) b 0)) -3))
         (lambda (b) (ash 5 (op c (if (and (exact-integer? b) (<= 0 b 7)) b 0))))
         (lambda (b) (modulo 5 (op c (if (and (exact-integer? b) (<= 0 b 7)) b 0))))
         (lambda (b) (remainder (op c (if (and (exact-integer? b) (<= 0 b 7)) b 0)) 5))
         (lambda (b) (logior (* c (if (and (exact-integer? b) (<= 0 b 7)) b 0)) 5))
         ;; And what is no error.
         (lambda (b) (< (op c (if (and (exact-integer? b) (<= 0 b 7)) b 0)) 17))
         (lambda (b) (= (op c (if (and (exact-integer? b) (<= 0 b 7)) b 0)) 16)))))

(check 49/3 -7/2 1.5 2.0 -3.0 1e30 16 -5)
