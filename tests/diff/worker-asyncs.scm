;;; An async that throws in a worker of the futures while it runs none: the
;;; worker drops it, as a run's catch would, and goes on.  (Out of memory is
;;; raised that way, in the thread that collected.)  rvm-only.
(use-modules (ice-9 futures) (ice-9 threads))

(define (spin n) (if (> n 0) (spin (- n 1)) (current-thread)))
;; The threads that ran 32 forks.
(define (runners) (map touch (map (lambda (_) (make-future (lambda () (spin 200000)))) (iota 32))))
(define (a-worker tries)
  (or (or-map (lambda (t) (and (not (eq? t (current-thread))) t)) (runners))
      (and (> tries 0) (a-worker (- tries 1)))))

(define worker (a-worker 200))
(define ran (make-mutex))
(define count 0)
(define (async)
  (with-mutex ran (set! count (+ count 1)))
  (throw 'late))
(define (wait-for n tries)
  (if (and (< (with-mutex ran count) n) (> tries 0)) (begin (usleep 10000) (wait-for n (- tries 1)))))
(when worker                            ; none: one processor
  (do ((i 1 (+ i 1))) ((> i 5))
    (system-async-mark async worker)
    (wait-for i 1000)))
(display (if worker count 5)) (newline)
(display (length (runners))) (newline)
