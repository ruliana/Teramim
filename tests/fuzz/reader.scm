;;; Reader fuzz driver: runs on stock Guile and on tera, the outputs
;;; must be the same.  Each line of the input file is the hex of a UTF-8
;;; text; print what `read' makes of it, datum after datum, or the
;;; exception.  Usage: reader.scm INPUTS
(use-modules (ice-9 rdelim) (ice-9 match) (rnrs bytevectors))

(define (hex->string h)
  (let* ((n (quotient (string-length h) 2))
         (bv (make-bytevector n)))
    (do ((i 0 (+ i 1))) ((= i n))
      (bytevector-u8-set! bv i (string->number (substring h (* 2 i) (+ 2 (* 2 i))) 16)))
    (utf8->string bv)))

;; An exception as its user sees it: the procedure and the formatted
;; message.  (The raw arguments differ from Guile's by design where
;; Guile's compiler and evaluator disagree: docs/guile-bugs.md, G4.)
(define (shown args)
  (match args
    ((subr (? string? message) (? list? margs) . _)
     (list subr (catch #t
                  (lambda () (apply format #f message margs))
                  (lambda _ (list message margs)))))
    (_ args)))

(define (read-all s)
  (call-with-input-string s
    (lambda (p)
      (let loop ((acc '()))
        (let ((x (catch #t
                   (lambda () (read p))
                   (lambda (key . args) (list 'raised key (shown args) (port-line p) (port-column p))))))
          (cond ((eof-object? x) (reverse acc))
                ((and (pair? x) (eq? (car x) 'raised)) (reverse (cons x acc)))
                (else (loop (cons x acc)))))))))

(call-with-input-file (cadr (command-line))
  (lambda (in)
    (let loop ((i 0))
      (let ((line (read-line in)))
        (unless (eof-object? line)
          ;; Guile's `write' raises on some symbols (docs/guile-bugs.md,
          ;; G30): such a line is marked, and reader.sh skips it.
          (let ((data (read-all (hex->string line))))
            (format #t "~a ~a\n" i
                    (catch #t
                      (lambda () (format #f "~s" data))
                      (lambda _ "UNPRINTABLE"))))
          (loop (+ i 1)))))))
