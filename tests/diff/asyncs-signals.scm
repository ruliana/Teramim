;; Asyncs, signal handlers, timers, interruptible waits.
(use-modules (ice-9 threads))

(define (show . xs) (for-each (lambda (x) (write x) (display " ")) xs) (newline))

;; An async for this thread runs soon; blocked asyncs wait.
(let ((ran '()))
  (system-async-mark (lambda () (set! ran (cons 'a ran))))
  (let loop ((i 0)) (if (< i 1000) (loop (+ i 1))))
  (call-with-blocked-asyncs
   (lambda ()
     (system-async-mark (lambda () (set! ran (cons 'b ran))))
     (let loop ((i 0)) (if (< i 1000) (loop (+ i 1))))
     (set! ran (cons 'still-blocked ran))))
  (let loop ((i 0)) (if (< i 1000) (loop (+ i 1))))
  (show (reverse ran)))

;; A handler runs while the program waits.  (Waiting in a loop that
;; makes no calls would hang, in compiled Guile too: the compiler reads
;; the flag once, before the loop.)
(define hits 0)
(sigaction SIGALRM (lambda (sig) (set! hits (+ hits 1))))
(setitimer ITIMER_REAL 0 0 0 5000)
(let loop () (if (zero? hits) (begin (usleep 1000) (loop))))
(show 'handler-ran hits)
(show (procedure? (car (sigaction SIGALRM SIG_DFL))))

;; A handler leaves a loop that makes no calls, through a prompt.
(show (call-with-prompt 'out
        (lambda ()
          (sigaction SIGALRM (lambda (sig) (abort-to-prompt 'out 'aborted)))
          (setitimer ITIMER_REAL 0 0 0 5000)
          (let loop () (loop)))
        (lambda (k v) v)))

;; sleep ends early and reports what was left.  (On a busy machine
;; Guile's ends before the alarm at times: wait for it, or the timer is
;; still set below.)
(define rang #f)
(sigaction SIGALRM (lambda (sig) (set! rang #t)))
(setitimer ITIMER_REAL 0 0 0 20000)
(show 'sleep-interrupted (> (sleep 3) 0))
(let loop () (if (not rang) (begin (usleep 1000) (loop))))
(sigaction SIGALRM SIG_DFL)

;; kill and raise deliver to this thread's handlers.
(define got '())
(sigaction SIGUSR1 (lambda (sig) (set! got (cons 'usr1 got))))
(sigaction SIGUSR2 (lambda (sig) (set! got (cons 'usr2 got))))
(kill (getpid) SIGUSR1)
(let loop () (if (null? got) (begin (usleep 1000) (loop))))
(raise SIGUSR2)
(let loop () (if (null? (cdr got)) (begin (usleep 1000) (loop))))
(show (reverse got))
(sigaction SIGUSR1 SIG_DFL)
(sigaction SIGUSR2 SIG_DFL)

;; setitimer returns the previous setting.
(show (setitimer ITIMER_REAL 0 0 0 0))
(show (pair? (getitimer ITIMER_REAL)))
(show (catch 'out-of-range (lambda () (sigaction SIGINT 51)) (lambda (k . a) k)))

;; An async runs in a thread that waits on a condition variable, which
;; goes on waiting; cancel-thread ends it.
(define woke #f)
(define release #f)
(let* ((m (make-mutex))
       (c (make-condition-variable))
       (t (begin-thread
           (lock-mutex m)
           (let wait ()
             (if (not release)
                 (begin (wait-condition-variable c m) (wait))))
           (unlock-mutex m)
           'done)))
  (usleep 20000)
  (system-async-mark (lambda () (set! woke #t)) t)
  (let loop ((n 0)) (if (and (not woke) (< n 400)) (begin (usleep 5000) (loop (+ n 1)))))
  (show 'async-in-waiting-thread woke)
  (cancel-thread t 'cancelled)
  (show (join-thread t)))

;; after-gc-hook.
(let ((n 0))
  (define (count) (set! n (+ n 1)))
  (add-hook! after-gc-hook count)
  (gc)
  (remove-hook! after-gc-hook count)
  (show 'after-gc (> n 0)))
(show (> (assq-ref (gc-stats) 'heap-total-allocated) 0))
