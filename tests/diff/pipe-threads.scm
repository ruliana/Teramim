;; One thread fills a pipe and a socket, and waits, while another empties
;; them: each write is of more than they hold. The writer closes its end, and
;; the reader finds the end of file; also in a named pipe.
(use-modules (ice-9 threads) (ice-9 binary-ports) (ice-9 textual-ports) (rnrs bytevectors))

(define bytes (make-bytevector 1000000 7))
(define (through in out)
  (let ((writer (call-with-new-thread
                 (lambda () (put-bytevector out bytes) (close-port out) 'written))))
    (let ((got (get-bytevector-all in)))
      (close-port in)
      (write (list (equal? got bytes) (join-thread writer)))
      (newline))))

(let ((p (pipe))) (through (car p) (cdr p)))
(let ((s (socketpair PF_UNIX SOCK_STREAM 0))) (through (car s) (cdr s)))

(define dir (mkdtemp "/tmp/tera-pipe-XXXXXX"))
(define fifo (string-append dir "/fifo"))
(mknod fifo 'fifo #o600 0)
(let* ((reader (call-with-new-thread
                (lambda () (call-with-input-file fifo get-string-all)))))
  (call-with-output-file fifo (lambda (port) (display "hello" port)))
  (write (join-thread reader))
  (newline))
(delete-file fifo)
(rmdir dir)
