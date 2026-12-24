;; An alarm during loops that run in parallel by themselves.
(define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
(define (work x) (fib (+ 12 (modulo x 7))))
(define l (iota 300))

;; What a signal handler throws while the loop runs is not lost.
(display (catch 'alarm
           (lambda ()
             (sigaction SIGALRM (lambda (sig) (throw 'alarm 'rang)))
             (setitimer ITIMER_REAL 0 0 0 50000)
             (let loop ((n 0))
               (map work l)
               (loop (+ n 1))))
           (lambda args args)))
(newline)
