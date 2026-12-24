;; A thread that an async interrupts in `wait-condition-variable' does not
;; miss a signal that comes while the async runs, or while the thread takes
;; the mutex again.
(use-modules (ice-9 threads))

(define mutex (make-mutex))
(define ready (make-condition-variable))
(define turn 0)
(define done #f)

;; Two threads take turns; each waits only for the other.
(define (player me rounds)
  (do ((i 0 (+ i 1))) ((= i rounds))
    (with-mutex mutex
      (let wait ()
        (unless (= (modulo turn 2) me)
          (wait-condition-variable ready mutex)
          (wait)))
      (set! turn (+ turn 1))
      (signal-condition-variable ready))))

(define main (current-thread))
(define other (call-with-new-thread (lambda () (player 1 20000))))
(define interrupter
  (call-with-new-thread
   (lambda ()
     (let lp ()
       (unless done
         (system-async-mark (lambda () (make-vector 10 0)) main)
         (system-async-mark (lambda () (make-vector 10 0)) other)
         (usleep 20)
         (lp))))))
(player 0 20000)
(join-thread other)
(set! done #t)
(join-thread interrupter)
(display turn)
(newline)

;; `call-with-new-thread' waits for the new thread the same way.
(set! done #f)
(define interrupter-2
  (call-with-new-thread
   (lambda ()
     (let lp () (unless done (system-async-mark (const #t) main) (usleep 20) (lp))))))
(define sum 0)
(do ((i 0 (+ i 1))) ((= i 1000))
  (set! sum (+ sum (join-thread (call-with-new-thread (lambda () i))))))
(set! done #t)
(join-thread interrupter-2)
(display sum)
(newline)
