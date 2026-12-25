;; A loop entered from its head only through a `case' (a dispatch table):
;; the arm that goes back to the head is code the head reaches by no plain
;; jump, and the JIT once took head and arm alone for the whole loop.
(define (prefix port)
  (define type #f)
  (let lp ((prev 0))
    (let ((char (read-char port)))
      (case char
        ((#\+) (set! type 'positive) (list type prev))
        ((#\-) (set! type 'negative) (list type prev))
        ((#\:) (set! type 'bytes) (list type prev))
        ((#\') (set! type 'symbol) (list type prev))
        ((#\") (set! type 'string) (list type prev))
        ((#\0 #\1 #\2 #\3 #\4 #\5 #\6 #\7 #\8 #\9)
         (lp (+ (* prev 10) (- (char->integer char) (char->integer #\0)))))
        (else (list 'invalid char))))))
(define (all string)
  (call-with-input-string string
    (lambda (port)
      (let* ((a (prefix port)) (b (prefix port)) (c (prefix port)))
        (list a b c)))))
(let lp ((i 0))
  (let ((result (all "12+345678:9x")))
    (if (< i 5000) (lp (+ i 1)) (begin (write result) (newline)))))
