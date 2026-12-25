;; Threads until the system or tera refuses one; those there are run on.
;= refused
;= joined
(use-modules (ice-9 threads))
(define m (make-mutex))
(define threads '())
(lock-mutex m)
(catch 'system-error
  (lambda ()
    (let loop ((i 0))
      (when (< i 100000)
        (set! threads (cons (call-with-new-thread (lambda () (with-mutex m #t))) threads))
        (loop (+ i 1)))))
  (lambda args (display "refused\n")))
(unlock-mutex m)
(for-each join-thread threads)
(gc)
(display "joined\n")
