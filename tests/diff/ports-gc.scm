;; A port that is collected while open is closed, which flushes it
;; (finalize_port in ports.c); a revealed one stays open.  Guile closes
;; from a finalizer thread at a time of its own, so the expected output
;; is recorded by hand.
(use-modules (ice-9 rdelim))
(define (collect)
  (gc)
  (let lp ((i 0)) (if (< i 1000) (lp (+ i 1)))))
(define (open? fd)
  (catch 'system-error
    (lambda () (seek fd 0 SEEK_CUR) #t)
    (lambda args (if (= EBADF (system-error-errno args)) #f args))))
(define (leak-input)
  (fileno (open-input-file "/dev/null")))
(define fd1 (leak-input))
(collect)
(write (open? fd1)) (newline)

(define name (string-append (or (getenv "TMPDIR") "/tmp") "/rvm-ports-gc-" (number->string (getpid))))
(define (leak-output)
  (let ((p (open-output-file name)))
    (display "written before the port was dropped" p)
    (fileno p)))
(define fd2 (leak-output))
(collect)
(write (open? fd2)) (newline)
(write (call-with-input-file name read-line)) (newline)
(delete-file name)

(define (leak-revealed)
  (port->fdes (open-input-file "/dev/null")))
(define fd3 (leak-revealed))
(collect)
(write (open? fd3)) (newline)
