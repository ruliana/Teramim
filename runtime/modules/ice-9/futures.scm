;;; (ice-9 futures) on the rvm task scheduler (docs/architecture.md 10.5,
;;; rvm/src/runtime/tasks.rs). Replaces Guile's module: same interface,
;;; so `par-map', `parallel' and `letpar' of (ice-9 threads) run on it.
;;;
;;; A future is a latent fork (kernel.scm, `%fork'). `touch' runs it on the
;;; spot unless a worker stole it; then the toucher waits, running other
;;; promoted forks meanwhile.

(define-module (ice-9 futures)
  #:export (future make-future future? touch))

(define (future? obj)
  "Whether OBJ is a future."
  (%future? obj))

(define (make-future thunk)
  "A future for THUNK: a latent fork. THUNK runs when the future is
touched, or earlier on a worker that steals it."
  (%fork thunk))

(define (touch future)
  "The values of FUTURE's thunk, running it now if nobody has yet. An
error it raised is raised again by every touch."
  (let loop ()
    (let ((c (%task-claim! future)))
      (cond ((eq? c #t)
             ((%task-result future)))
            (c
             (let ((r (if (procedure? c)
                          (%outcome c)
                          (with-dynamic-state c
                            (lambda () (%outcome (%task-thunk future)))))))
               (%task-done! future r)
               (r)))
            (else
             ;; Stolen and running: help, or wait.
             (let ((g (%task-steal)))
               (if g (%run-stolen g) (%task-wait future)))
             (loop))))))

(define-syntax-rule (future body)
  "A future for the expression BODY."
  (make-future (lambda () body)))
