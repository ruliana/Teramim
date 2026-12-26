;;; The module of tests/diff/purity-macros.scm.
(define-module (pure-macros)
  #:export (define-caller define-logger pair-up))
(define calls 0)
(define (pair-up g x) (list g x))
(define (hidden x) (* 2 x))
(define (count x) (set! calls (+ calls 1)) x)
(define-syntax define-caller
  (lambda (stx)
    (syntax-case stx ()
      ((_ name)
       #'(define-syntax name
           (lambda (s) (syntax-case s () ((_ x) #'(pair-up 1 (hidden x))))))))))
(define-syntax define-logger
  (syntax-rules ()
    ((_ name)
     (define-syntax name
       (lambda (s) (syntax-case s () ((_ x) #'(count x))))))))
