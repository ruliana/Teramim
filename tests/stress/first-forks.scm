;; Several threads fork for the first time at once, while another one
;; collects.  The first one starts the workers, which waits for a collection
;; under way; the collection waits for every thread that runs Scheme.
(use-modules (ice-9 atomic) (ice-9 futures) (ice-9 threads))

(define go (make-atomic-box #f))
(define stop (make-atomic-box #f))
(define (until box) (unless (atomic-box-ref box) (until box)))

(define (collect)
  (unless (atomic-box-ref stop) (gc) (collect)))
(define collector (call-with-new-thread collect))
(define threads
  (map (lambda (i)
         (call-with-new-thread
          (lambda () (until go) (touch (make-future (lambda () i))))))
       (iota 3)))
(usleep 200)
(atomic-box-set! go #t)
(write (map join-thread threads))
(newline)
(atomic-box-set! stop #t)
(join-thread collector)
