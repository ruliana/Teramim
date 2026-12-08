;; text and I/O: read a 100 MB file char by char
(use-modules (ice-9 rdelim))
(define file (string-append (or (getenv "BENCH_TMP") "/tmp") "/bench-io-100mb.txt"))
(unless (file-exists? file)
  (call-with-output-file file
    (lambda (p)
      (do ((i 0 (+ i 1))) ((= i 2000000))
        (display "line " p) (display i p)
        (display " the quick brown fox jumps over the lazy dog 0123456789" p)
        (newline p)))))
(call-with-input-file file
  (lambda (p)
    (let lp ((n 0) (lines 0))
      (let ((c (read-char p)))
        (cond ((eof-object? c) (display n) (newline) (display lines) (newline))
              ((char=? c #\newline) (lp (+ n 1) (+ lines 1)))
              (else (lp (+ n 1) lines)))))))
