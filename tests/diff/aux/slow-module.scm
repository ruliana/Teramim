;; For module-locks.scm: its last name is there a while after its first.
(define-module (slow-module) #:export (times last-name))
(define times (begin (set! (@@ (shared-mutex) loads) (+ 1 (@@ (shared-mutex) loads))) 1))
(usleep 50000)
(define last-name 'there)
