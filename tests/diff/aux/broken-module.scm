;; For module-locks.scm: does not load.
(define-module (broken-module))
(usleep 20000)
(throw 'broken)
