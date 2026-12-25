;; What a signal handler throws reaches the program, also when the signal
;; comes while a finalizer runs, whose own errors are ignored.
(use-modules (ice-9 fdes-finalizers))

(define (deliver) (kill (getpid) SIGUSR1))
(define (wait until) (let lp ((i 0)) (if (and (not (until)) (< i 2000)) (begin (usleep 1000) (lp (+ i 1))))))
(sigaction SIGUSR1 (lambda (s) (throw 'signalled)))

;; A finalizer of a file descriptor.
(define ran #f)
(define port (open-input-file "/dev/null"))
(add-fdes-finalizer! (fileno port)
  (lambda (fd)
    (deliver)
    (usleep 20000)
    (set! ran #t)
    (error "nobody's")))
(display (catch 'signalled
           (lambda () (close-port port) (wait (lambda () #f)) 'lost)
           (lambda (key . args) key)))
(display ran)
(newline)
