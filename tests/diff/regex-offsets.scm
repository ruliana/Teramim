;; Match offsets of `regexp-exec` against a model: strings of every
;; character width and of lengths around the index block size (64),
;; whole, shared and widened, searched from random start offsets. The
;; match must be where a scan of the characters finds it.
;; Compiled Guile misreads shared substrings (docs/guile-bugs.md, G27),
;; so the expected output is recorded; Guile's evaluator prints the same.
(use-modules (ice-9 regex))
(define seed 4321)
(define (rnd n)
  (set! seed (modulo (+ (* seed 1103515245) 12345) 2147483648))
  (modulo (quotient seed 65536) n))
(define (rnd-char kind)
  (case (if (= kind 4) (rnd 4) kind)
    ((0) (integer->char (+ 97 (rnd 26))))
    ((1) (integer->char (+ #xC0 (rnd 400))))
    ((2) (integer->char (+ #x4E00 (rnd 5000))))
    (else (integer->char (+ #x1F600 (rnd 80))))))
(define rx (make-regexp "<([0-9]+)>"))
(define checks 0)
(define (fail . what) (display "MISMATCH ") (write what) (newline) (exit 1))

;; A string of `n` characters of `kind` with "<digits>" markers.
(define (text kind n)
  (let ((s (make-string n #\a)))
    (do ((i 0 (+ i 1))) ((= i n)) (string-set! s i (rnd-char kind)))
    (do ((k 0 (+ k 1))) ((= k (+ 1 (quotient n 40))))
      (let ((at (rnd (+ 1 n))))
        (set! s (string-append (substring s 0 at) "<" (number->string (rnd 1000)) ">"
                               (substring s at)))))
    s))

;; The first "<digits>" at or after `from`: (start . end) or #f.
(define (model s from)
  (let ((n (string-length s)))
    (let loop ((p from))
      (and (< p n)
           (if (char=? (string-ref s p) #\<)
               (let digits ((q (+ p 1)))
                 (cond ((and (< q n) (char-numeric? (string-ref s q)) (char<? (string-ref s q) #\x80))
                        (digits (+ q 1)))
                       ((and (< q n) (> q (+ p 1)) (char=? (string-ref s q) #\>))
                        (cons p (+ q 1)))
                       (else (loop (+ p 1)))))
               (loop (+ p 1)))))))

(define (check s)
  (let ((n (string-length s)))
    (do ((k 0 (+ k 1))) ((= k 6))
      (let* ((from (rnd (+ 1 n)))
             (m (regexp-exec rx s from))
             (want (model s from)))
        (set! checks (+ checks 1))
        (or (if want
                (and m
                     (= (match:start m) (car want))
                     (= (match:end m) (cdr want))
                     (= (match:start m 1) (+ (car want) 1))
                     (= (match:end m 1) (- (cdr want) 1))
                     (string=? (match:substring m) (substring s (car want) (cdr want))))
                (not m))
            (fail n from want (and m (match:start m)) (and m (match:end m))))))))

(for-each
 (lambda (kind)
   (for-each
    (lambda (n)
      (let ((s (text kind n)))
        (check s)
        ;; A shared substring that starts and ends inside the text.
        (let* ((len (string-length s)) (a (rnd (+ 1 len))) (b (+ a (rnd (+ 1 (- len a))))))
          (check (substring/shared s a b))
          (check (substring s a b)))
        ;; A write of another width.
        (when (> n 0)
          (let ((c (string-copy s)) (i (rnd n)))
            (unless (memv (string-ref c i) '(#\< #\>))
              (string-set! c i (rnd-char (modulo (+ kind 1) 4))))
            (check c)))))
    '(0 1 7 8 9 31 32 33 55 63 64 65 127 128 129 191 192 193 500 1000 4096)))
 '(0 1 2 3 4))
(display checks) (display " offsets ok") (newline)
