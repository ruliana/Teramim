;; For module-locks.scm: imports (circle-b), which imports this.
(define-module (circle-a) #:export (a from-a))
(usleep 20000)
(use-modules (circle-b))
(define a 1)
(define (from-a) (+ a (from-b)))
