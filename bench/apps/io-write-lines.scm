;; text and I/O: write a 100 MB file line by line
(define file (string-append (or (getenv "BENCH_TMP") "/tmp") "/bench-io-write.txt"))
(call-with-output-file file
  (lambda (p)
    (do ((i 0 (+ i 1))) ((= i 2000000))
      (display "line " p) (display i p)
      (display " the quick brown fox jumps over the lazy dog 0123456789" p)
      (newline p))))
(display (stat:size (stat file))) (newline)
(delete-file file)
