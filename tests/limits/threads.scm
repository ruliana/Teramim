;; Futures, a collection large enough for several markers, threads and a
;; signal handler, where the system refuses threads from some point on.
;= 6765
;= (6765 10946 17711)
;= 4499998500000
;= #t
;= #t
;= done
(use-modules (ice-9 futures) (ice-9 threads))
(define (show x) (write x) (newline))
(define (refused? thunk)
  (catch 'system-error thunk
    (lambda args (= (system-error-errno args) EAGAIN))))
(define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
(show (touch (future (fib 20))))
(show (par-map fib '(20 21 22)))
(define l (iota 3000000))
(gc)
(show (apply + l))
(show (and-map (lambda (i) (refused? (lambda () (call-with-new-thread (lambda () (usleep 100000))) #t)))
               (iota 8)))
(gc)
(show (refused? (lambda () (sigaction SIGUSR1 (lambda (s) s)) #t)))
(gc)
(display "done\n")
