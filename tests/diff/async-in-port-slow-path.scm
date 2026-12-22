;; An async that uses a port with Scheme procedures runs while another
;; such port is on its way to its own procedure: each operation keeps to
;; its own port.  (The clean-up of dead ports after a collection is such
;; an async, so this once happened to any program with custom ports.)
;; Teramim runs the async inside `system-async-mark'; its primitive only
;; queues it, for the next safepoint, which is in the port's slow path.
(use-modules (rnrs io ports) (rnrs bytevectors) (ice-9 rdelim))
(define mark
  (module-ref (resolve-module '(guile)) '%system-async-mark system-async-mark))
(define (port-of text)
  (let ((in (open-bytevector-input-port (string->utf8 text))))
    (make-custom-binary-input-port text
      (lambda (bv start count) (let ((n (get-bytevector-n! in bv start count))) (if (eof-object? n) 0 n)))
      #f #f #f)))
(define (sink)
  (make-custom-binary-output-port "sink" (lambda (bv start count) count) #f #f #f))
(define (try name op)
  (let* ((mine (port-of "mine")) (other (port-of "other")) (out (sink)))
    (define (go) (mark (lambda () (get-u8 other) (put-u8 out 1) (force-output out))) (op mine))
    (let ((r (catch #t go (lambda e e))))
      (write (list name r (get-bytevector-all mine) (get-bytevector-all other))) (newline))))
(try 'get-u8 get-u8)
(try 'peek lookahead-u8)
(try 'n (lambda (p) (get-bytevector-n p 3)))
(try 'all get-bytevector-all)
(try 'char read-char)
(try 'string get-string-all)
(try 'line read-line)
(try 'ready char-ready?)
(let ((written '()))
  (define mine (make-custom-binary-output-port "mine"
     (lambda (bv s n) (let ((c (make-bytevector n))) (bytevector-copy! bv s c 0 n) (set! written (cons (utf8->string c) written)) n)) #f #f #f))
  (define other (port-of "other"))
  (define (step op) (mark (lambda () (get-u8 other))) (op))
  (put-string mine "a") (step (lambda () (force-output mine)))
  (put-string mine "b") (step (lambda () (close-port mine)))
  (write (reverse written)) (newline))
