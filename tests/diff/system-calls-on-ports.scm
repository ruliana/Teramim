;; What a primitive does to a port besides the system call it is for, and
;; errors of the system that are not those of the primitive (found by Guix's
;; own tests).
(use-modules (ice-9 textual-ports) (srfi srfi-1))

(define-syntax-rule (show form)
  (begin
    (write 'form) (display " => ")
    (write (catch #t (lambda () form) (lambda (key . args) (cons 'raised key))))
    (newline)))

(define dir (mkdtemp (string-append (or (getenv "TMPDIR") "/tmp") "/ports-XXXXXX")))
(define (in-dir name) (string-append dir "/" name))
(define (contents name) (call-with-input-file (in-dir name) get-string-all))
(define (put name text) (call-with-output-file (in-dir name) (lambda (p) (display text p))))

;; sendfile and fsync write what the port has buffered first.
(put "in" "0123456789")
(define (send count . offset)
  (let ((in (open-input-file (in-dir "in"))) (out (open-output-file (in-dir "out"))))
    (display "<" out)
    (let ((sent (apply sendfile out in count offset)))
      (display ">" out)
      (close-port out)
      (close-port in)
      (list sent (contents "out")))))
(show (send 4))
(show (send 4 3))
(show (send 40 0))
(define out (open-output-file (in-dir "sync")))
(display "text" out)
(show (stat:size (stat out)))
(fsync out)
(show (stat:size (stat out)))
(show (stat:type (stat out)))
(close-port out)
(show (stat out))

;; A refused connection can be written, and is no exceptional condition.
(define (refused)
  (let ((listener (socket PF_INET SOCK_STREAM 0)) (s (socket PF_INET SOCK_STREAM 0)))
    (bind listener AF_INET INADDR_LOOPBACK 0)
    (let ((address (getsockname listener)))
      (close-port listener)
      (fcntl s F_SETFL (logior O_NONBLOCK (fcntl s F_GETFL)))
      (connect s address))
    (let ((ready (select '() (list s) (list s) 10)))
      (list (map length ready) (= ECONNREFUSED (getsockopt s SOL_SOCKET SO_ERROR))))))
(show (refused))
;; A pipe nobody writes to any more can be read, and not more.
(define (hung-up)
  (let ((p (pipe)))
    (close-port (cdr p))
    (map length (select (list (car p)) '() (list (car p)) 10))))
(show (hung-up))

;; A void port takes any mode.
(define (void-port mode)
  (let ((p (%make-void-port mode)))
    (list (port? p) (input-port? p) (output-port? p))))
(for-each (lambda (mode) (show (void-port mode))) '("" "r" "w" "r+" "x" "xr"))
(show (open-file (in-dir "in") ""))

;; A library that is not there is an error at once, for the handler of the call.
(show (dynamic-link "libthere-is-no-such-library"))
(show (false-if-exception (dynamic-link "/no/such/library")))

(define (f) (backtrace) 1)
(show (number? (string-contains (with-output-to-string f) "Backtrace:\n")))

;; A file name that the locale cannot write.
(setlocale LC_ALL "C")
(fluid-set! %default-port-conversion-strategy 'error)
(define lambda-name (in-dir (string (integer->char 955))))
(for-each
 (lambda (name proc) (write name) (show (proc lambda-name)))
 '(mkdir open-file stat delete-file file-exists? opendir getenv)
 (list mkdir (lambda (f) (open-file f "w")) stat delete-file file-exists? opendir getenv))

(for-each (lambda (name) (delete-file (in-dir name))) '("in" "out" "sync"))
(rmdir dir)
