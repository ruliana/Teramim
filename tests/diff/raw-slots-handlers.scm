;; A loop counter kept as a raw number is not in a call's stack map (the
;; collector does not scan it), but a handler entered from that call
;; reads it: a call saves it to the frame all the same.  Each loop runs
;; long enough to be compiled while it runs.
(define (throws n)
  (let loop ((i 0) (acc 0))
    (if (< i n)
        (loop (+ i 1)
              (+ acc (catch 'oops
                       (lambda () (+ i (throw 'oops -63)))
                       (lambda (key v) (- v)))))
        acc)))
(write (throws 5000)) (newline)

(define (aborts n)
  (let ((tag (make-prompt-tag)))
    (let loop ((i 0) (acc 0))
      (if (< i n)
          (loop (+ i 1)
                (+ acc (call-with-prompt tag
                         (lambda () (+ i (abort-to-prompt tag i)))
                         (lambda (k v) (+ v i)))))
          acc))))
(write (aborts 5000)) (newline)

(define (flo-throws n)
  (let loop ((i 0) (x 0.5) (acc 0.0))
    (if (< i n)
        (loop (+ i 1) (+ x 1.0)
              (+ acc (catch #t
                       (lambda () (+ x (vector-ref (vector) i)))
                       (lambda (key . rest) x))))
        acc)))
(write (flo-throws 5000)) (newline)

(define (handled n)
  (let loop ((i 0) (acc 0))
    (if (< i n)
        (loop (+ i 1)
              (+ acc (with-exception-handler
                       (lambda (e) i)
                       (lambda () (+ 1 (raise-exception 'c #:continuable? #t))))))
        acc)))
(write (handled 5000)) (newline)
