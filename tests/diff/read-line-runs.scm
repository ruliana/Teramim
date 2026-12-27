;; read-line takes runs of buffered ASCII at once; iconv results for
;; one-byte inputs are remembered.  Positions, long lines, characters
;; outside ASCII and encodings must come out as one character at a time.
(use-modules (ice-9 rdelim) (ice-9 binary-ports) (rnrs bytevectors))

(define dir (mkdtemp (string-append (or (getenv "TMPDIR") "/tmp") "/tera-read-line-runs-XXXXXX")))
(define file (string-append dir "/file"))

(define (lines encoding)
  (call-with-input-file file
    (lambda (p)
      (let lp ((acc '()))
        (let* ((l (read-line p 'split))
               (pos (list (port-line p) (port-column p))))
          (if (eof-object? (cdr l))
              (reverse (cons (list l pos) acc))
              (lp (cons (list (if (> (string-length (car l)) 60)
                                  (list (string-length (car l))
                                        (string-ref (car l) 4999))
                                  l)
                              pos)
                        acc))))))
    #:encoding encoding))

(define text
  (string-append "plain\n" "tab\there\n" "caf\xe9 λ end\n" "cr\r\n" "\n"
                 (make-string 4999 #\a) "λ" (make-string 3000 #\b) "\n"
                 "back\bspace\a\n" "no newline"))

(for-each
 (lambda (enc)
   (call-with-output-file file (lambda (p) (display text p)) #:encoding enc)
   (write (list enc (lines enc)))
   (newline))
 '("UTF-8" "UTF-16LE" "ISO-8859-7"))

;; Bytes that are no ASCII, in an encoding iconv decodes.
(call-with-output-file file
  (lambda (p) (put-bytevector p (u8-list->bytevector '(97 164 10 255 98 10 128 10)))))
(for-each
 (lambda (enc)
   (write (list enc (lines enc)))
   (newline))
 '("ISO-8859-1" "ISO-8859-15" "ANSI_X3.4-1968" "KOI8-R"))

;; Characters an encoding lacks, on output.
(for-each
 (lambda (enc)
   (for-each
    (lambda (strategy)
      (write
       (list enc strategy
             (catch #t
               (lambda ()
                 (call-with-output-file file
                   (lambda (p)
                     ;; Closed also when `display' throws: the collector writes
                     ;; what a port left open still holds, into the next file.
                     (dynamic-wind
                       (const #t)
                       (lambda ()
                         (set-port-conversion-strategy! p strategy)
                         (display "a\xe9λ~z" p)
                         (write "q\xe9€" p)
                         (list (port-line p) (port-column p)))
                       (lambda () (close-port p))))
                   #:encoding enc)
                 (bytevector->u8-list (call-with-input-file file get-bytevector-all #:binary #t)))
               (lambda (key . args) key))))
      (newline))
    '(substitute escape error)))
 '("ANSI_X3.4-1968" "ISO-8859-15" "ISO-8859-1" "UTF-16BE"))
(delete-file file)
(rmdir dir)
