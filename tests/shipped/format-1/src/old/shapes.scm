;; Compiled code of format 1 (tests/shipped.sh). Do not edit: the code in
;; ../../compiled was made from this text.
(define-module (old shapes)
  #:use-module (srfi srfi-9)
  #:use-module (srfi srfi-9 gnu)
  #:use-module (oop goops)
  #:export (make-point point? point-x point-y set-point-x! while-positive
            unless-zero <shape> <square> area side scale limit))

(define-record-type <point>
  (make-point x y)
  point?
  (x point-x set-point-x!)
  (y point-y))
(set-record-type-printer! <point>
  (lambda (p port) (format port "#<point ~a ~a>" (point-x p) (point-y p))))

(define-syntax-rule (while-positive (n init) body ...)
  (let lp ((n init) (acc '()))
    (if (> n 0) (lp (- n 1) (cons (begin body ...) acc)) acc)))
(define-syntax unless-zero
  (syntax-rules (else)
    ((_ x e (else f)) (let ((v x)) (if (zero? v) f (hidden v e))))))
(define (hidden v e) (list 'hidden v e))

(define-class <shape> () (name #:init-keyword #:name #:getter name))
(define-class <square> (<shape>) (side #:init-keyword #:side #:accessor side))
(define-method (area (s <square>)) (* (side s) (side s)))
(define-method (area (s <top>)) 'no-area)

(define limit (make-parameter 10))
(define* (scale x #:optional (by 2) #:key (plus 0) #:allow-other-keys #:rest all)
  (list (+ (* x by) plus) (length all)))
