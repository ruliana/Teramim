;;; An operation on a variable that the loop does not change, under a test
;;; of that variable: it must not run before the test, out of the loop
;;; (docs/guile-bugs.md, G59).
(define-syntax-rule (nested p n e)
  (let outer ((i 0) (x p))
    (if (< i n)
        (let inner ((j 1) (x x))
          (if (< j 3)
              (inner (+ j 1) e)
              (outer (+ i 1) (list x))))
        x)))
(define-syntax try-all
  (syntax-rules ()
    ((_ (name p e) ...)
     (begin
       (begin (define (name p n) (nested p n e))
              (set! name name)
              (for-each (lambda (v) (write (list 'name (name v 3))) (newline))
                        (list 2.5 12 'x "abc" '(1 2) (vector 1 2) 0 #:k)))
       ...))))
(try-all
 (rem p (if (exact-integer? p) (remainder p 5) p))
 (rem-bool p (exact-integer? (if (exact-integer? p) (remainder p 5) p)))
 (quo p (if (and (exact-integer? p) (not (eqv? p 0))) (quotient 100 p) p))
 (and-bits p (if (exact-integer? p) (logand p 7) p))
 (shift p (if (exact-integer? p) (ash p 3) p))
 (plus p (if (number? p) (+ p 1) p))
 (root p (if (and (real? p) (>= p 0)) (sqrt p) p))
 (first p (if (pair? p) (car p) p))
 (size p (if (vector? p) (vector-length p) p))
 (text p (if (string? p) (string-length p) p))
 (name p (if (symbol? p) (symbol->string p) p))
 (key p (if (symbol? p) (symbol->keyword p) p))
 (key-name p (if (keyword? p) (keyword->symbol p) p)))
