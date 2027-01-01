;; For module-locks.scm: needs a mutex while it loads.
(define-module (wants-mutex)
  #:use-module (ice-9 threads)
  #:use-module (ice-9 atomic)
  #:use-module (shared-mutex)
  #:export (got))
(atomic-box-set! wanted #t)
(define got (if (lock-mutex shared (+ (current-time) 30)) 3 'waits-for-the-load))
(if (number? got) (unlock-mutex shared))
