;; data and text: string ports and string building
(define (build n)
  (call-with-output-string
    (lambda (p)
      (do ((i 0 (+ i 1))) ((= i n))
        (write i p) (write-char #\space p) (display "item" p) (newline p)))))
(define s (build 300000))
(define (count-words str)
  (call-with-input-string str
    (lambda (p)
      (let lp ((c 0))
        (let ((x (read p)))
          (if (eof-object? x) c (lp (+ c 1))))))))
(display (string-length s)) (newline)
(display (count-words s)) (newline)
(define parts (let lp ((i 0) (acc '())) (if (= i 200000) acc (lp (+ i 1) (cons (number->string i) acc)))))
(display (string-length (apply string-append parts))) (newline)
(display (string-length (string-join parts ","))) (newline)
