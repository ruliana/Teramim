;; Leaving a future that a waiting thread runs for another one: by an
;; escape continuation from outside it, and by a signal handler that
;; throws.  Either way the thread goes on as before.
(use-modules (ice-9 futures) (ice-9 control) (ice-9 threads))
(define (spin ms)
  (let ((end (+ (get-internal-real-time)
                (* ms (quotient internal-time-units-per-second 1000)))))
    (let loop ()
      (if (< (get-internal-real-time) end) (loop)))))

;; A worker takes SLOW, so the main thread, waiting for it, runs ESC.
(define (once i)
  (let/ec k
    (let* ((slow (make-future (lambda () (spin 3) 'slow)))
           (esc (make-future (lambda () (k 'escaped)))))
      (spin 1)
      (touch slow)
      (catch #t (lambda () (touch esc)) (lambda (key . args) key)))))
(define done 0)
(do ((i 0 (+ i 1))) ((= i 200))
  (once i)
  (make-vector 1000 (list i))
  (if (= 0 (modulo i 20)) (gc))
  (set! done (+ done 1)))
(write done) (newline)
(write (apply + (par-map 1+ (iota 1000)))) (newline)

;; A signal at some moment of a long chain of futures.
(define (chain n)
  (if (= n 100000)
      '()
      (let ((t (make-future (lambda () (chain (+ n 1))))))
        (cons n (touch t)))))
(sigaction SIGALRM (lambda (sig) (throw 'late (format #f "~a" sig))))
(define ends 0)
(do ((i 0 (+ i 1))) ((= i 12))
  ;; The outer catch is for a signal that comes when the chain has ended;
  ;; usleep runs its handler, however late the thread hears of it.
  (catch 'late
    (lambda ()
      (catch 'late
        (lambda ()
          (setitimer ITIMER_REAL 0 0 0 (+ 2000 (* 1500 i)))
          (chain 0))
        (lambda _ #f))
      (setitimer ITIMER_REAL 0 0 0 0)
      (usleep 1000))
    (lambda _ #f))
  (set! ends (+ ends 1)))
(write ends) (newline)
(write (length (chain 90000))) (newline)
