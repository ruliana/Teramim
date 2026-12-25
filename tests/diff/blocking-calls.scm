;;; A thread that waits inside a system call does not hold up the
;;; others: they allocate, which needs collections, while it waits for a
;;; connection, a datagram and the other end of a FIFO.
(use-modules (ice-9 threads) (rnrs bytevectors))

(define (while-waiting what start finish)
  (define waiter (call-with-new-thread start))
  (usleep 50000)
  (let lp ((i 0) (l '()))
    (when (< i 3000000) (lp (+ i 1) (if (= 0 (remainder i 1000)) '() (cons i l)))))
  (gc)
  (finish)
  (write (list what (join-thread waiter)))
  (newline))

(define dir (mkdtemp "/tmp/tera-blocking-XXXXXX"))
(define base (string-append dir "/a"))

(define server (socket PF_UNIX SOCK_STREAM 0))
(bind server AF_UNIX (string-append base ".sock"))
(listen server 1)
(while-waiting 'accept
  (lambda () (port? (car (accept server))))
  (lambda ()
    (connect (socket PF_UNIX SOCK_STREAM 0) AF_UNIX (string-append base ".sock"))))
(delete-file (string-append base ".sock"))

(define pair (socketpair PF_UNIX SOCK_DGRAM 0))
(while-waiting 'recv
  (lambda () (recv! (car pair) (make-bytevector 10)))
  (lambda () (send (cdr pair) #vu8(1 2 3))))

(define fifo (string-append base ".fifo"))
(mknod fifo 'fifo #o600 0)
(while-waiting 'open
  (lambda () (read (open-file fifo "r")))
  (lambda () (let ((p (open-file fifo "w"))) (write 'hello p) (close-port p))))
(delete-file fifo)
(rmdir dir)
