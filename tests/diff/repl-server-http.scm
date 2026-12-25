;;; The REPL server's guard against HTTP requests (CVE-2016-8606) drains
;;; the request before closing (docs/guile-bugs.md, G36): a client still
;;; sending its request when the server sees the request line must not
;;; get EPIPE or ECONNRESET in the middle of it.  The pauses make the
;;; server see the request line long before the rest arrives (Guile
;;; 3.0.9 closes at once: the later writes fail).
(use-modules (system repl server) (ice-9 rdelim))

(sigaction SIGPIPE SIG_IGN)
(define dir (mkdtemp "/tmp/rvm-repl-http-XXXXXX"))
(define path (string-append dir "/socket"))
(define server (make-unix-domain-server-socket #:path path))
(spawn-server server)
(define s (socket PF_UNIX SOCK_STREAM 0))
;; The server thread starts listening when it gets to run.
(let retry ((n 0))
  (catch 'system-error
    (lambda () (connect s AF_UNIX path))
    (lambda args (when (< n 100) (usleep 10000) (retry (+ n 1))))))
(setvbuf s 'none)

;; Up to the first prompt (it ends in "> ").
(let loop ((prev #f))
  (let ((c (read-char s)))
    (unless (or (eof-object? c) (and (eqv? prev #\>) (eqv? c #\space)))
      (loop c))))

(define (send-slowly pieces)
  (catch 'system-error
    (lambda ()
      (for-each (lambda (piece) (display piece s) (usleep 30000)) pieces)
      'sent)
    (lambda args (list 'error (strerror (system-error-errno args))))))

(write (send-slowly '("GET / HTTP/1.1\r\n" "Host: localhost\r\n" "User-Agent: x\r\n" "\r\n")))
(newline)
;; The server has shut its side down: reading ends.
(write (catch 'system-error
         (lambda () (eof-object? (peek-char s)))
         (lambda args 'reset)))
(newline)
(stop-server-and-clients!)
(delete-file path)
(rmdir dir)
