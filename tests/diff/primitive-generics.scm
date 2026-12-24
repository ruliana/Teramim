;; Every primitive that a GOOPS method can extend, called on an instance
;; from compiled code: the compiler has instructions of its own for some,
;; which must reach the method like the procedure does. Each is called by
;; name, as a value, with the instance in each place, and in a loop.
;; (`>`, `<=` and `>=`: order-generics.scm.)
(use-modules (oop goops))

(define-class <thing> ())
(define thing (make <thing>))

(define-syntax-rule (hot e)
  (let lp ((i 0) (r #f)) (if (< i 3000) (lp (+ i 1) e) r)))
(define-syntax-rule (try e)
  (catch #t (lambda () (call-with-values (lambda () e) list)) (lambda (key . _) key)))

(define-syntax-rule (one name ...)
  (begin
    (begin
      (add-method! name (method ((x <thing>)) (list 'name 'x)))
      (let ((as-value name))
        (write (list 'name (try (name thing)) (try (as-value thing)) (try (hot (name thing)))
                     (try (if (name thing) 'yes 'no))))
        (newline)))
    ...))
(define-syntax-rule (two name ...)
  (begin
    (begin
      (add-method! name (method ((x <thing>) (y <top>)) (list 'name 'x y)))
      (add-method! name (method ((x <number>) (y <thing>)) (list 'name x 'y)))
      (let ((as-value name) (n (string->number "7")))
        (write (list 'name (try (name thing 3)) (try (name 3 thing)) (try (name thing n)) (try (name n thing))
                     (try (as-value thing 3)) (try (as-value n thing))
                     (try (hot (name thing 3))) (try (hot (name n thing)))
                     (try (if (name thing 3) 'yes 'no)) (try (if (name 3 thing) 'yes 'no))
                     (try (if (name n thing) 'yes 'no))))
        (newline)))
    ...))

(one exact? inexact? odd? even? finite? inf? nan? abs zero? positive? negative?
     truncate round floor ceiling sin cos tan sinh cosh tanh asin acos atan asinh acosh atanh
     real-part imag-part numerator denominator magnitude angle exact->inexact inexact->exact
     log log10 exp sqrt)
(two quotient remainder modulo floor-quotient floor-remainder ceiling-quotient
     ceiling-remainder truncate-quotient truncate-remainder centered-quotient
     centered-remainder round-quotient round-remainder gcd lcm = < max min
     + - * /)

(define-syntax-rule (two-valued name ...)
  (begin
    (begin
      (add-method! name (method ((x <thing>) (y <top>)) (values 'x y)))
      (add-method! name (method ((x <number>) (y <thing>)) (values x 'y)))
      (let ((as-value name))
        (write (list 'name (try (name thing 3)) (try (name 3 thing)) (try (as-value thing 3))
                     (try (as-value 3 thing)) (try (name 7 2)) (try (name 7 0)) (try (name 'x 1))
                     (try (hot (call-with-values (lambda () (name thing 3)) list)))))
        (newline)))
    ...))
(two-valued floor/ ceiling/ truncate/ centered/ round/)
(add-method! expt (method ((x <number>) (y <thing>)) (list 'expt x 'y)))
(write (list 'expt (try (expt 3 thing)) (try (hot (expt 3 thing)))))
(newline)
