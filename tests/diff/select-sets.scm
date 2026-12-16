;; One descriptor in two sets (read and exceptional) is reported in the
;; set it is ready for; macOS poll loses the first of two entries for it.
(define p (pipe))
(define in (car p))
(define out (cdr p))
(write (select (list in) '() (list in) 0.05)) (newline)
(display "x" out) (force-output out)
(write (equal? (select (list in) '() (list in) 1) (list (list in) '() '()))) (newline)
(write (equal? (select (list in) (list out) (list in out) 1) (list (list in) (list out) '()))) (newline)
(write (equal? (select (vector in) (vector out) (vector) 1) (list (vector in) (vector out) (vector)))) (newline)
