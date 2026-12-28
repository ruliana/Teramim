;; For module-threads.scm: waits for threads while it loads.
(define-module (starts-threads)
  #:use-module (ice-9 threads)
  #:export (answer answers sums))
(define m (make-mutex))
(define (square x) (with-mutex m (* x x)))
(define answer (join-thread (call-with-new-thread (lambda () (square 7))) (+ (current-time) 30) 'waits-for-the-load))
(define answers (par-map square '(1 2 3 4 5 6)))
;; Loops that are long enough to finish on several cores.
(define (slow x)
  (let loop ((i 0) (x x)) (if (< i 2000) (loop (+ i 1) (modulo (+ (* x 31) i) 1009)) x)))
(define sums
  (join-thread
   (call-with-new-thread
    (lambda ()
      (let ((v (make-vector 1000)))
        (array-map! v slow (list->vector (iota 1000)))
        (list (apply + (map slow (iota 1000))) (apply + (vector->list v))))))
   (+ (current-time) 30) 'waits-for-the-load))
