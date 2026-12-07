;;; (fibers timers): operations that complete at a time. Interface of the
;;; Fibers library.

(define-module (fibers timers)
  #:use-module (fibers internal)
  #:use-module (fibers operations)
  #:use-module (ice-9 threads)
  #:use-module (ice-9 atomic)
  #:export (sleep-operation
            timer-operation)
  #:replace (sleep))

(define (timer-operation expiry)
  "An operation that completes once the internal real time (see
`get-internal-real-time') passes EXPIRY."
  (define (try)
    (and (<= expiry (now)) values))
  (define (fire flag resume)
    (let loop ()
      (case (atomic-box-compare-and-swap! flag 'W 'S)
        ((W) (resume values))
        ((S) #f)
        (else (loop)))))
  (define (block flag sched resume)
    (if sched
        (add-timer! sched expiry (lambda () (fire flag resume)))
        ;; A thread outside the scheduler: a helper thread keeps the time.
        (call-with-new-thread
         (lambda ()
           (let ((left (- expiry (now))))
             (when (> left 0)
               (usleep (quotient (* left 1000000) internal-time-units-per-second))))
           (fire flag resume)))))
  (make-base-operation #f try block))

(define (sleep-operation seconds)
  "An operation that completes SECONDS from now."
  (timer-operation (+ (now) (seconds->units seconds))))

(define (sleep seconds)
  "Wait SECONDS; other fibers run meanwhile."
  (perform-operation (sleep-operation seconds)))
