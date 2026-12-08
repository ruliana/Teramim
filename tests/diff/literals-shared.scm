;; Literal tails are shared within a compilation unit, as in Guile, also
;; on the first (uncached) run; #e decimals are exact as written.
(define m '(a b c))
(write (list (eq? (cdr m) (list-tail m 1)) (eq? (cddr m) (list-tail m 2))))
(newline)
(define (t) (let ((lst '(2 0 1))) (eq? (cddr lst) (memv 1 lst))))
(write (t))
(newline)
(write (list #e0.76 #e0.723 #e-10.2 #e3.14159265 #e.3 #e1e3 #e1.5e-3 (string->number "#e1.2")))
(newline)
