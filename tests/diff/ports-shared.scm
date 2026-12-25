;; Threads that use one port at the same time, and Scheme code that
;; changes a port's buffers under it: the text can get mixed up, the
;; process goes on. (Guile 3.0.12 can crash here, so its output is in
;; the .expected file.)
(use-modules (ice-9 threads) (ice-9 rdelim) (ice-9 textual-ports) (ice-9 binary-ports)
             (rnrs bytevectors) (srfi srfi-1) ((ice-9 ports internal) #:prefix i:))

(define (in-threads n f)
  (for-each join-thread
            (map (lambda (i)
                   (call-with-new-thread
                    (lambda () (catch #t (lambda () (f i)) (lambda _ #f)))))
                 (iota n))))

(define dir (mkdtemp (string-append (or (getenv "TMPDIR") "/tmp") "/tera-ports-shared-XXXXXX")))
(define file (string-append dir "/file"))
(define text (string-concatenate (make-list 4000 "aλb line €\n")))
(call-with-output-file file (lambda (p) (set-port-encoding! p "UTF-8") (display text p)))

(define-syntax-rule (check name e)
  (begin e (display name) (display " ok") (newline)))

(define (read-to-end read p)
  (let lp () (unless (eof-object? (read p)) (lp))))
(define readers
  `(("read-char" . ,read-char)
    ("peek-char" . ,(lambda (p) (peek-char p) (read-char p)))
    ("read-line" . ,read-line)
    ("get-u8" . ,get-u8)
    ("get-bytevector-n" . ,(lambda (p) (get-bytevector-n p 700)))
    ("get-string-n" . ,(lambda (p) (get-string-n p 50)))
    ("unread-char" . ,(lambda (p) (let ((c (read-char p))) (when (and (char? c) (char=? c #\b)) (unread-char c p) (read-char p)) c)))
    ("setvbuf" . ,(lambda (p) (setvbuf p 'block (+ 1 (random 300))) (read-char p)))))
(define (open-file-port) (let ((p (open-input-file file))) (set-port-encoding! p "UTF-8") p))

(for-each
 (lambda (reader)
   (for-each
    (lambda (kind open)
      (check (string-append kind " " (car reader))
             (let ((p (open)))
               (in-threads 4 (lambda (i) (read-to-end (cdr reader) p))))))
    '("string" "bytevector" "file")
    (list (lambda () (open-input-string text))
          (lambda () (open-bytevector-input-port (string->utf8 text)))
          open-file-port)))
 readers)

(define (write-much p)
  (lambda (i)
    (do ((k 0 (+ k 1))) ((= k 4000))
      (case (modulo k 5)
        ((0) (write-char #\a p))
        ((1) (display "line λ\n" p))
        ((2) (write (list i "€" k) p))
        ((3) (put-u8 p 65))
        ((4) (if (= i 0) (force-output p) (newline p)))))))
(check "string output" (let ((p (open-output-string)))
                         (in-threads 4 (lambda (i) ((write-much p) i) (get-output-string p)))))
(check "bytevector output" (call-with-values open-bytevector-output-port
                             (lambda (p get) (in-threads 4 (lambda (i) ((write-much p) i) (get))))))
(check "file output" (let ((p (open-output-file file))) (in-threads 4 (write-much p)) (close-port p)))
(check "file output, setvbuf"
       (let ((p (open-output-file file)))
         (in-threads 4 (lambda (i)
                         (if (= i 0)
                             (do ((k 0 (+ k 1))) ((= k 2000)) (setvbuf p 'block (+ 1 (random 100))))
                             ((write-much p) i))))
         (close-port p)))
(check "custom output"
       (let ((p (make-custom-binary-output-port "w" (lambda (bv start n) n) #f #f #f)))
         (in-threads 4 (write-much p))))
(check "read, write and seek"
       (let ((p (open-file file "r+")))
         (in-threads 4 (lambda (i)
                         (do ((k 0 (+ k 1))) ((= k 2000))
                           (case (modulo (+ i k) 4)
                             ((0) (read-char p)) ((1) (write-char #\x p))
                             ((2) (seek p (random 3000) SEEK_SET)) ((3) (read-line p))))))
         (close-port p)))
(check "close while reading"
       (do ((k 0 (+ k 1))) ((= k 50))
         (let ((p (open-file-port)))
           (in-threads 3 (lambda (i) (if (= i 0) (close-port p) (read-to-end read-char p)))))))

;; The cursors of a buffer are fields Scheme code can set.
(check "cursors out of bounds"
       (for-each
        (lambda (cur end)
          (let* ((p (open-input-string text)) (b (begin (peek-char p) (i:port-read-buffer p))))
            (i:set-port-buffer-cur! b cur)
            (i:set-port-buffer-end! b end)
            (for-each (lambda (reader)
                        (catch #t (lambda () ((cdr reader) p)) (lambda _ #f)))
                      readers))
          (let* ((p (open-output-string)) (b (i:port-write-buffer p)))
            (i:set-port-buffer-cur! b cur)
            (i:set-port-buffer-end! b end)
            (display "aλ" p) (write-char #\b p) (get-output-string p)))
        '(5 1000000 0 -1 3) '(2 3 1000000 1 -1)))
(delete-file file)
(rmdir dir)
