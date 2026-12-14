;; The JIT's short forms of char comparisons, char predicates,
;; eof-object?, read-char, peek-char, write-char and variable-set!:
;; same answers and errors as the primitives, once the loops are hot.
(use-modules (ice-9 textual-ports) (ice-9 binary-ports) (rnrs bytevectors))

(define (try thunk)
  (catch #t thunk (lambda (key . args) (list 'error key))))

(define (cmp a b) (list (char=? a b) (char<? a b) (char>? a b) (char<=? a b) (char>=? a b)))
(define (classes c) (list (char-whitespace? c) (char-alphabetic? c) (char-numeric? c) (eof-object? c)))

(define (count-port port)
  (let loop ((nl 0) (nw 0) (nc 0) (in? #f))
    (let ((p (peek-char port)) (x (read-char port)))
      (cond ((eof-object? x) (list nl nw nc (eof-object? p)))
            ((not (eqv? p x)) 'peek-differs)
            ((char=? x #\space) (loop nl nw (+ nc 1) #f))
            ((char=? x #\newline) (loop (+ nl 1) nw (+ nc 1) #f))
            (else (loop nl (if in? nw (+ nw 1)) (+ nc 1) #t))))))

(define (copy in out)
  (let ((x (read-char in)))
    (unless (eof-object? x)
      (write-char x out)
      (copy in out))))

(define text
  (let loop ((i 0) (acc '()))
    (if (= i 400)
        (apply string-append acc)
        (loop (+ i 1) (cons "héllo wörld λ\tfoo 42\nbar\r\n" acc)))))

;; Hot loops first.
(do ((i 0 (+ i 1))) ((= i 3000)) (cmp #\a #\b) (classes #\a))
(write (list (cmp #\a #\b) (cmp #\b #\a) (cmp #\a #\a) (cmp #\x0 #\x10ffff) (cmp #\λ #\z)))
(newline)
(write (map classes (list #\a #\space #\5 #\λ #\x3000 #\٣)))
(newline)
(write (list (try (lambda () (cmp 1 #\a))) (try (lambda () (cmp #\a "b"))) (try (lambda () (classes 5)))
             (try (lambda () (classes (read-char (open-input-string ""))))) (eof-object? (eof-object)) (eof-object? #f)))
(newline)

(write (count-port (open-input-string text)))
(newline)
(let ((p (open-input-string text)))
  (count-port p)
  (write (list (port-line p) (port-column p) (read-char p) (peek-char p)))
  (newline))

;; Line and column after a copy; the copy itself.
(let ((in (open-input-string text)) (out (open-output-string)))
  (copy in out)
  (write (list (string=? text (get-output-string out)) (port-line out) (port-column out) (port-line in)))
  (newline))

;; Files: a seekable port, ISO-8859-1, a line-buffered port, read after write.
(define file (string-append (or (getenv "TMPDIR") "/tmp") "/rvm-char-io-" (number->string (getpid))))
(let ((out (open-output-file file)))
  (copy (open-input-string text) out)
  (close-port out))
(write (call-with-input-file file count-port))
(newline)
(let ((in (open-input-file file #:encoding "ISO-8859-1")))
  (write (count-port in))
  (newline))
(let ((out (open-file file "wl")))
  (copy (open-input-string "ab\ncd") out)
  (write (call-with-input-file file (lambda (p) (get-string-all p))))
  (close-port out)
  (write (call-with-input-file file (lambda (p) (get-string-all p))))
  (newline))
(let ((p (open-file file "r+")))
  (write (list (read-char p) (peek-char p)))
  (write-char #\X p)
  (write-char #\Y p)
  (write (read-char p))
  (close-port p)
  (write (call-with-input-file file (lambda (p) (get-string-all p))))
  (newline))
(delete-file file)

;; Wrong arguments, closed ports, the wrong direction.
(let ((in (open-input-string "abc")) (out (open-output-string)))
  (define (rd p) (read-char p))
  (define (pk p) (peek-char p))
  (define (wr c p) (write-char c p))
  (do ((i 0 (+ i 1))) ((= i 3000)) (rd in) (pk in) (wr #\a out))
  (close-port in)
  (write (list (try (lambda () (rd in))) (try (lambda () (pk in))) (try (lambda () (rd out)))
               (try (lambda () (wr #\a in))) (try (lambda () (wr 97 out))) (try (lambda () (rd 5)))
               (try (lambda () (wr #\λ out))) (string-length (get-output-string out))))
  (newline)
  (close-port out)
  (write (try (lambda () (wr #\a out))))
  (newline))

;; A custom port: every character goes through its procedures.
(let* ((src (string->utf8 "one two\nthree"))
       (pos 0)
       (in (make-custom-binary-input-port "c"
             (lambda (bv start count)
               (let ((n (min 2 count (- (bytevector-length src) pos))))
                 (bytevector-copy! src pos bv start n)
                 (set! pos (+ pos n))
                 n))
             #f #f #f)))
  (write (count-port in))
  (newline))

;; set! of a captured variable in a hot loop, and of something that is
;; no variable.
(define (counter)
  (let ((n 0) (last #f))
    (lambda (x) (set! n (+ n 1)) (set! last x) (cons n last))))
(let ((c (counter)))
  (do ((i 0 (+ i 1))) ((= i 5000)) (c i))
  (write (c 'end))
  (newline))
(define (vset v x) (variable-set! v x))
(let ((v (make-variable 0)))
  (do ((i 0 (+ i 1))) ((= i 3000)) (vset v i))
  (write (list (variable-ref v) (try (lambda () (vset 'no 1)))))
  (newline))
