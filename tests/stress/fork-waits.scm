;; A thread that has waited for a condition forks, and the child waits again:
;; for a time, and for a thread of its own.
(use-modules (ice-9 threads))

(define m (make-mutex))
(define cv (make-condition-variable))
(define ready #f)

(define (wait-for-a-thread)
  (set! ready #f)
  (with-mutex m
    (let ((t (call-with-new-thread
              (lambda ()
                (with-mutex m (set! ready #t) (signal-condition-variable cv))))))
      (let loop ()
        (unless ready (wait-condition-variable cv m) (loop)))
      t)))

(define (wait-for-a-time)
  (let ((now (gettimeofday)))
    (with-mutex m
      (wait-condition-variable cv m (cons (car now) (+ (cdr now) 1000))))))

(join-thread (wait-for-a-thread))
(wait-for-a-time)
(let ((pid (primitive-fork)))
  (when (zero? pid)
    (wait-for-a-time)
    (join-thread (wait-for-a-thread))
    (primitive-_exit 7))
  (write (status:exit-val (cdr (waitpid pid))))
  (newline))
