;;; prelude.scm -- procedures that take Scheme callbacks are written in
;;; Scheme so no Rust frame sits between Scheme frames.

(define (map f l . ls)
  (if (null? ls)
      (let lp ((l l))
        (if (null? l) '() (let ((x (f (car l)))) (cons x (lp (cdr l))))))
      (let lp ((ls (cons l ls)))
        (if (memq '() ls)
            '()
            (let ((x (apply f (let cars ((ls ls)) (if (null? ls) '() (cons (car (car ls)) (cars (cdr ls))))))))
              (cons x (lp (let cdrs ((ls ls)) (if (null? ls) '() (cons (cdr (car ls)) (cdrs (cdr ls))))))))))))

(define (for-each f l . ls)
  (if (null? ls)
      (let lp ((l l))
        (if (null? l) (if #f #f) (begin (f (car l)) (lp (cdr l)))))
      (let lp ((ls (cons l ls)))
        (if (memq '() ls)
            (if #f #f)
            (begin
              (apply f (let cars ((ls ls)) (if (null? ls) '() (cons (car (car ls)) (cars (cdr ls))))))
              (lp (let cdrs ((ls ls)) (if (null? ls) '() (cons (cdr (car ls)) (cdrs (cdr ls)))))))))))

;; First-class call-with-values.  The body refers to Guile's primitive
;; explicitly, which the compiler open-codes; a plain reference would be
;; this very definition once the whole program is one compilation unit.
(define (call-with-values producer consumer)
  ((@ (guile) call-with-values) producer (lambda args (apply consumer args))))

