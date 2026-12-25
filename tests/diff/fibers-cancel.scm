;; Cancelling a thread while it runs a fiber. Guile runs a fiber as a
;; delimited continuation on its scheduler's stack, so the thread's
;; cancel prompt encloses the fiber: the abort leaves the fiber (its
;; unwinders run) and the thread ends with the cancel values.
(use-modules (fibers) (ice-9 threads) (ice-9 atomic))

(define (spin-in-fiber started unwound)
  (call-with-new-thread
   (lambda ()
     (run-fibers
      (lambda ()
        (dynamic-wind
          (lambda () #f)
          (lambda () (atomic-box-set! started #t) (let lp () (lp)))
          (lambda () (atomic-box-set! unwound #t))))
      #:parallelism 1 #:hz 0))))

(let lp ((n 0) (ok 0))
  (if (< n 20)
      (let* ((started (make-atomic-box #f))
             (unwound (make-atomic-box #f))
             (th (spin-in-fiber started unwound)))
        (let wait () (unless (atomic-box-ref started) (usleep 100) (wait)))
        (cancel-thread th 'cancelled 42)
        (call-with-values (lambda () (join-thread th))
          (lambda vals
            (lp (+ n 1)
                (if (and (equal? vals '(cancelled 42)) (atomic-box-ref unwound))
                    (+ ok 1)
                    ok)))))
      (begin (display (list 'cancelled-while-in-fiber ok)) (newline))))

;; Upstream run-fibers stops its helper threads with cancel-thread
;; while they may be running fibers (#:drain? waits for the work).
;; (A tenth of a millisecond, whether the loop is compiled or evaluated.)
(define (loop-long-enough)
  (let ((end (+ (get-internal-real-time) (quotient internal-time-units-per-second 10000))))
    (let again ()
      (let lp ((i 0)) (when (< i 1000) (lp (1+ i))))
      (when (< (get-internal-real-time) end) (again)))))
(let lp ((n 0))
  (when (< n 10)
    (run-fibers (lambda ()
                  (do ((i 0 (1+ i))) ((= i 500))
                    (spawn-fiber loop-long-enough #:parallel? #t)))
                #:drain? #t)
    (lp (1+ n))))
(display "drained runs: ok") (newline)
