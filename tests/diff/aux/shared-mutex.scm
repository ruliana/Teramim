;; For module-locks.scm: a mutex, and whether (wants-mutex) is being loaded.
(define-module (shared-mutex)
  #:use-module (ice-9 threads)
  #:use-module (ice-9 atomic)
  #:export (shared wanted))
(define shared (make-mutex))
(define wanted (make-atomic-box #f))
(define loads 0)
