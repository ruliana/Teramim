;; For module-locks.scm: waits for a thread that loads another module.
(define-module (uses-thread)
  #:use-module (ice-9 threads)
  #:export (found))
(define found
  (join-thread
   (call-with-new-thread
    (lambda () (module-ref (resolve-interface '(small-module)) 'small)))
   (+ (current-time) 30) 'waits-for-the-load))
