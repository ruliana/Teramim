;; Starting a program leaves the ports alone: text in a buffer stays there, and
;; nobody touches what another thread is writing.
(use-modules (ice-9 threads) (ice-9 atomic) (ice-9 textual-ports) (rnrs bytevectors))

(define (say . xs) (write xs) (newline))
(define (temporary) (string-append (or (getenv "TMPDIR") "/tmp") "/programs-" (symbol->string (gensym "f"))))
(define (non-empty? file) (zero? (system* "test" "-s" file)))

(let* ((file (temporary)) (port (open-output-file file)))
  (display "text" port)
  (say 'in-the-file (non-empty? file))
  (force-output port)
  (say 'after-force-output (non-empty? file))
  (close-port port)
  (delete-file file))

;;; A socket that takes nothing more now: its text waits, a program does not.
;;; (macOS ignores MSG_DONTWAIT in a send.)
(let* ((ends (socketpair PF_UNIX SOCK_STREAM 0)) (out (car ends)) (in (cdr ends)) (flags (fcntl out F_GETFL)))
  (define (fill sent)
    (let ((n (catch 'system-error (lambda () (send out (make-bytevector 10000 65))) (const #f))))
      (if n (fill (+ sent n)) sent)))
  (fcntl out F_SETFL (logior O_NONBLOCK flags))
  (define sent (fill 0))
  (fcntl out F_SETFL flags)
  (setvbuf out 'block)
  (display "more" out)
  (say 'status (system* "true") (system "exit 3"))
  (let ((reader (call-with-new-thread (lambda () (get-string-all in)))))
    (close-port out)
    (say 'arrived (= (string-length (join-thread reader)) (+ sent 4)))))

;;; Two threads write files while programs start.
(define parts (map (lambda (i) (string-append (number->string i) " ")) (iota 5000)))
(define text (string-concatenate parts))
(define over (make-atomic-box #f))
(define (writer _)
  (call-with-new-thread
   (lambda ()
     (let ((file (temporary)))
       (let lp ((wrong 0))
         (call-with-output-file file
           (lambda (port) (for-each (lambda (part) (display part port)) parts)))
         (let ((wrong (if (string=? text (call-with-input-file file get-string-all)) wrong (+ wrong 1))))
           (if (atomic-box-ref over)
               (begin (delete-file file) wrong)
               (lp wrong))))))))
(let ((writers (map writer (iota 2))))
  (let lp ((i 0)) (if (< i 100) (begin (system* "true") (lp (+ i 1)))))
  (atomic-box-set! over #t)
  (say 'wrong (map join-thread writers)))
