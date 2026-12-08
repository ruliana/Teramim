;; threads.test "don't hang when joined thread terminates in SCM_TICK",
;; with the sleeps scaled down (seconds -> milliseconds) so it can run
;; thousands of times (tests/stress/threads-hang.sh). The joined thread
;; ends while the main thread is inside a chain of asyncs and a sleep,
;; right before join-thread.
(use-modules (ice-9 threads))
(define (msleep ms) (usleep (* 1000 ms)))
(define other-thread (call-with-new-thread (lambda () (msleep 5))))
(letrec ((delay-count 10)
         (aproc (lambda ()
                  (set! delay-count (- delay-count 1))
                  (if (zero? delay-count)
                      (msleep 5)
                      (system-async-mark aproc)))))
  (msleep 2)
  (system-async-mark aproc)
  (join-thread other-thread))
;; Variations: join exactly when the thread ends, and with a timeout.
(let lp ((i 0))
  (when (< i 50)
    (let ((t (call-with-new-thread (lambda () (if (even? i) (usleep 100) #t)))))
      (if (zero? (modulo i 3))
          (join-thread t 1)
          (join-thread t)))
    (lp (+ i 1))))
(display "ok\n")
