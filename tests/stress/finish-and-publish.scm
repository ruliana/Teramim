;; Futures end while the one that made them publishes them. Their results are
;; shared from then on: the check of the schedule wants their pins.
(use-modules (ice-9 futures))
(define n 200)
(define published (make-vector n #f))
(define (wait-until ready?) (let loop () (if (not (ready?)) (begin (usleep 1) (loop)))))
(define (fork f)
  (let* ((started? #f) (future (make-future (lambda () (set! started? #t) (f)))))
    (%task-beat!)
    (wait-until (lambda () started?))
    future))

(define (finish-and-publish)
  (let ((futures (map (lambda (i)
                        (let ((future (fork (lambda () (list i)))))
                          (vector-set! published i future)
                          future))
                      (iota n))))
    (gc)
    (for-each touch futures)))

(touch (fork finish-and-publish))
(display "pinned\n")
