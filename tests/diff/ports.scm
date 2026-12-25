(use-modules (ice-9 binary-ports) (ice-9 textual-ports) (rnrs bytevectors)
             (ice-9 rdelim))
(define (show . xs) (for-each (lambda (x) (write x) (display " ")) xs) (newline))

;; bytevector ports
(let ((p (open-bytevector-input-port #vu8(1 2 3 4 5))))
  (show (get-u8 p) (lookahead-u8 p) (get-bytevector-n p 2) (get-bytevector-all p)
        (eof-object? (get-u8 p))))
(call-with-values open-bytevector-output-port
  (lambda (p get)
    (put-u8 p 65) (put-bytevector p #vu8(66 67 68) 1 2)
    (show (get))
    (put-u8 p 1)
    (show (get))))

;; custom binary input port
(let* ((data #vu8(10 20 30 40 50 60 70))
       (pos 0)
       (p (make-custom-binary-input-port "cust"
            (lambda (bv start count)
              (let ((n (min count 3 (- (bytevector-length data) pos))))
                (bytevector-copy! data pos bv start n)
                (set! pos (+ pos n)) n))
            #f #f #f)))
  (show (get-bytevector-n p 5) (get-bytevector-all p)))

;; custom binary output port
(let* ((acc '())
       (p (make-custom-binary-output-port "out"
            (lambda (bv start count)
              (set! acc (cons (bytevector->u8-list (let ((b (make-bytevector count)))
                                                     (bytevector-copy! bv start b 0 count) b))
                              acc))
              count)
            #f #f #f)))
  (put-bytevector p #vu8(1 2 3))
  (force-output p)
  (show (apply append (reverse acc))))

;; soft port
(let* ((out '())
       (p (make-soft-port
           (vector (lambda (c) (set! out (cons c out)))
                   (lambda (s) (set! out (append (reverse (string->list s)) out)))
                   (lambda () #t)
                   #f #f)
           "w")))
  (display "hi!" p) (write-char #\x p)
  (show (list->string (reverse out))))
(let* ((chars (string->list "abc"))
       (p (make-soft-port
           (vector #f #f #f
                   (lambda () (if (null? chars) (eof-object)
                                  (let ((c (car chars))) (set! chars (cdr chars)) c)))
                   #f)
           "r")))
  (show (read-char p) (read-char p) (read-char p) (eof-object? (read-char p))))

;; files: write, read, seek, ftell
(define dir (mkdtemp "/tmp/rvm-ports-XXXXXX"))
(define f (string-append dir "/text"))
(call-with-output-file f
  (lambda (p) (display "line one\nline two\nλ three\n" p)))
(call-with-input-file f
  (lambda (p)
    (show (read-line p) (ftell p))
    (seek p 0 SEEK_SET)
    (show (read-char p) (get-string-n p 3))
    (seek p 5 SEEK_SET)
    (show (read-line p) (read-line p) (read-line p) (eof-object? (read-line p)))))
(show (port-encoding (open-input-file f)))
(let ((p (open-file f "rb")))
  (show (port-encoding p) (get-bytevector-n p 4))
  (close-port p))
(let ((p (open-input-file f #:encoding "ISO-8859-1")))
  (read-line p) (read-line p)
  (show (string-length (read-line p))))
(let ((p (open-input-file f)))
  (show (get-string-all p)))

;; string ports
(let ((p (open-input-string "héllo world")))
  (show (read-char p) (read-char p) (ftell p))
  (unread-char #\Z p)
  (show (read-char p) (read p) (read p)))
(show (call-with-output-string (lambda (p) (write 'a p) (put-string p "bcd" 1) (put-char p #\!))))
(show (with-output-to-string (lambda () (display 42) (write "x"))))

;; binary file
(define g (string-append dir "/binary"))
(let ((p (open-file g "wb")))
  (put-bytevector p #vu8(0 255 128 7))
  (close-port p))
(let ((p (open-file g "rb")))
  (show (get-bytevector-all p))
  (seek p 1 SEEK_SET)
  (show (get-u8 p) (ftell p))
  (close-port p))
(show (port? (current-output-port)) (input-port? (current-input-port))
      (output-port? (current-error-port)))
(delete-file f) (delete-file g) (rmdir dir)
