;; (* x -1) for a flonum zero keeps IEEE sign rules.  Guile -O2/-O3
;; rewrites it to (- 0 x), which gives 0.0 (docs/guile-bugs.md G12);
;; Guile's evaluator and -O1 give -0.0.  rvm fixes the rewrite.
(define (id x) x)
(define (safe f a b) (if (and (exact? b) (zero? b)) a (if (zero? b) a (f a b))))
(write (* (/ (if (id #f) 1 0) 0.5) -1)) (newline)
(write (let ((x (exact->inexact (if (id #f) 1 0)))) (* x -1))) (newline)
(write (* (safe / (if (= 0 (round -5)) 1 0) 0.5) -1)) (newline)
(write (let ((x (exact->inexact (if (id #f) 1 0)))) (* -1 x))) (newline)
(write (let ((x (- (exact->inexact (if (id #f) 1 0))))) (* x -1))) (newline)
(write (let ((x (if (id #f) 1 0))) (* x -1))) (newline)
(write (let ((x (if (id #t) 7 3))) (* x -1))) (newline)
