;; Live data past the memory there is raises `out-of-memory', and what
;; the program drops then is there again.
;= out-of-memory
;= out-of-memory
;= out-of-memory
;= out-of-memory
;= out-of-memory
;= out-of-memory
;= out-of-memory
;= 499999500000
(use-modules (rnrs bytevectors))
(define kept '())
(define (keep make) (set! kept (cons (make) kept)) (keep make))
(define (show-error thunk)
  (display (catch #t thunk (lambda (key . args) key)))
  (newline)
  (set! kept '()))
(show-error (lambda () (keep (lambda () (make-vector 1000 0)))))
(show-error (lambda () (keep (lambda () (make-vector 1000 0)))))
(show-error (lambda () (let loop ((s "x")) (loop (string-append s s)))))
(show-error (lambda () (keep (lambda () (make-bytevector 100000 1)))))
(show-error (lambda () (make-vector 1000000000 0)))
;; A character that the string has to be made wider for.
(show-error (lambda () (keep (lambda () (let ((s (make-string 10000000 #\a))) (string-set! s 0 #\λ) s)))))
(show-error (lambda () (let loop ((n 3)) (if (> n 0) (loop (* n n))))))
(display (apply + (iota 1000000)))
(newline)
