;; Ports whose stream is Scheme procedures: soft ports, custom binary
;; ports, transcoded ports; buffering, seeking, encodings.
(use-modules (rnrs io ports) (rnrs bytevectors) (ice-9 binary-ports)
             (ice-9 rdelim) (ice-9 textual-ports))

(define (show . xs) (for-each (lambda (x) (write x) (display " ")) xs) (newline))

;; Soft port: every character goes through the procedures.
(let* ((out '())
       (p (make-soft-port
           (vector (lambda (c) (set! out (cons c out)))
                   (lambda (s) (set! out (cons s out)))
                   (lambda () (set! out (cons 'flush out)))
                   (let ((chars (string->list "soft input")))
                     (lambda ()
                       (and (pair? chars)
                            (let ((c (car chars))) (set! chars (cdr chars)) c))))
                   (lambda () (set! out (cons 'close out))))
           "r+")))
  (show (read-char p) (peek-char p) (read-line p))
  (write-char #\x p)
  (display "yz" p)
  (force-output p)
  (close-port p)
  (show (reverse out)))

;; Custom binary input port with position procedures.
(let* ((bv (u8-list->bytevector (iota 200)))
       (pos 0)
       (p (make-custom-binary-input-port
           "custom"
           (lambda (buf start count)
             (let ((n (min count 7 (- (bytevector-length bv) pos))))
               (bytevector-copy! bv pos buf start n)
               (set! pos (+ pos n))
               n))
           (lambda () pos)
           (lambda (new) (set! pos new))
           #f)))
  (show (get-u8 p) (lookahead-u8 p) (bytevector->u8-list (get-bytevector-n p 5)))
  (show (port-position p))
  (set-port-position! p 190)
  (show (bytevector->u8-list (get-bytevector-all p)) (eof-object? (get-u8 p))))

;; Custom binary output port, then a transcoder on top of it.
(let* ((chunks '())
       (p (make-custom-binary-output-port
           "sink"
           (lambda (buf start count)
             (set! chunks (cons (bytevector->u8-list
                                 (let ((b (make-bytevector count)))
                                   (bytevector-copy! buf start b 0 count)
                                   b))
                                chunks))
             count)
           #f #f #f))
       (t (transcoded-port p (make-transcoder (utf-16-codec)))))
  (put-string t "hé")
  (close-port t)
  (show (apply append (reverse chunks))))

;; Encodings through string and bytevector ports.
(for-each
 (lambda (enc)
   (let ((bv (call-with-output-bytevector
              (lambda (p) (set-port-encoding! p enc) (display "aé€" p)))))
     (show enc (bytevector->u8-list bv)
           (let ((p (open-bytevector-input-port bv)))
             (set-port-encoding! p enc)
             (get-string-all p)))))
 '("UTF-8" "ISO-8859-15" "UTF-16LE" "UTF-32BE"))

;; Conversion strategies.
(let ((p (open-bytevector-input-port #vu8(97 255 98))))
  (set-port-encoding! p "UTF-8")
  (set-port-conversion-strategy! p 'substitute)
  (show (get-string-all p)))
(show (catch 'decoding-error
        (lambda ()
          (let ((p (open-bytevector-input-port #vu8(97 255 98))))
            (set-port-encoding! p "UTF-8")
            (set-port-conversion-strategy! p 'error)
            (get-string-all p)))
        (lambda (key . args) key)))
(show (call-with-output-string
        (lambda (p)
          (set-port-encoding! p "ISO-8859-1")
          (set-port-conversion-strategy! p 'escape)
          (display "a€b" p))))

;; Buffering and seeking on a file.
(let ((name (tmpnam)))
  (call-with-output-file name
    (lambda (p)
      (setvbuf p 'block 16)
      (display "0123456789abcdefghijklmnopqrstuvwxyz" p)
      (seek p 10 SEEK_SET)
      (display "ABC" p)
      (show (ftell p))))
  (call-with-input-file name
    (lambda (p)
      (show (read-string 5 p) (ftell p))
      (seek p -4 SEEK_END)
      (show (read-line p) (eof-object? (read-char p)))
      (unread-string "back" p)
      (show (read-string p))))
  (delete-file name))
