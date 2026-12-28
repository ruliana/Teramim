;; For module-threads.scm: waits for threads while it loads.
(define-module (starts-threads)
  #:use-module (ice-9 threads)
  #:export (answer answers))
(define m (make-mutex))
(define (square x) (with-mutex m (* x x)))
(define answer (join-thread (call-with-new-thread (lambda () (square 7))) (+ (current-time) 30) 'waits-for-the-load))
(define answers (par-map square '(1 2 3 4 5 6)))
