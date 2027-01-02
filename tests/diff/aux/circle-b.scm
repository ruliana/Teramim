;; For module-locks.scm: imports (circle-a), which imports this.
(define-module (circle-b) #:export (b from-b))
(usleep 20000)
(use-modules (circle-a))
(define b 2)
(define (from-b) (* 10 b))
