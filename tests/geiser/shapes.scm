(define-module (shapes)
  #:use-module (srfi srfi-1)
  #:export (area total never-called))

(define (area w h)
  "Return the area of W by H."
  (* w h))

(define (total sizes)
  (fold + 0 (map (lambda (s) (area (car s) (cdr s))) sizes)))

(define (never-called)
  (total (list (cons 1 2))))
