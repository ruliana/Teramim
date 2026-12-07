;;; (ice-9 futures) on the rvm task scheduler (docs/architecture.md 10.5,
;;; rvm/src/runtime/tasks.rs). Replaces Guile's module: same interface,
;;; so `par-map', `parallel' and `letpar' of (ice-9 threads) run on it.
;;;
;;; A future is a latent fork: making one costs an object and a push.
;;; `touch' runs it on the spot unless a worker stole it after a
;;; heartbeat promoted it; then the toucher waits, running other
;;; promoted forks meanwhile.

(define-module (ice-9 futures)
  #:export (future make-future future? touch))

(define %started? #f)

(define (%run thunk)
  ;; The result as a thunk: returns the values or rethrows (as Guile).
  (catch #t
    (lambda ()
      (call-with-values thunk
        (lambda results
          (lambda () (apply values results)))))
    (lambda args
      (lambda () (apply throw args)))))

(define (%run-stolen g)
  (%task-finish! g (%run (%task-thunk g))))

(define (%worker-loop)
  (let loop ()
    (let ((g (%task-steal)))
      (if g (%run-stolen g) (%task-idle)))
    (loop)))

(%task-set-worker! %worker-loop)

(define (make-future thunk)
  "Return a new future for THUNK.  Execution may start at any point
concurrently, or it can start at the time when the returned future is
touched."
  (unless %started?
    (%task-start!)
    (set! %started? #t))
  (%task-fork thunk))

(define (touch future)
  "Return the result of FUTURE, computing it if not already done."
  (let loop ()
    (let ((c (%task-claim! future)))
      (cond ((eq? c #t)
             ((%task-result future)))
            (c
             (let ((r (%run c)))
               (%task-done! future r)
               (r)))
            (else
             ;; Stolen and running: help, or wait.
             (let ((g (%task-steal)))
               (if g (%run-stolen g) (%task-wait future)))
             (loop))))))

(define-syntax-rule (future body)
  "Return a new future for BODY."
  (make-future (lambda () body)))
