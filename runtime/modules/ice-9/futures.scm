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
  ;; As on a thread of its own: no prompt outside is in reach
  ;; (`%push-task!'), and an async may throw only inside %run's catch
  ;; (`%task-arm!'). A cancel ends the run at the prompt; only a run that
  ;; is cancelled too can ask for the result.
  (%push-task!)
  (let* ((thunk (%task-thunk g))
         (r (call-with-prompt %task-prompt
              (lambda () (%run (lambda () (%task-arm!) (thunk))))
              (lambda (k) %task-escape))))
    (%dynstack-pop!)
    (%task-finish! g r)))

(define (%worker-loop)
  ;; The asyncs of a worker that runs no fork, such as `out-of-memory'
  ;; after a collection of its own: what they throw is dropped, as there is
  ;; nobody to get it.  From the first time on they wait outside this catch
  ;; and the one in `%run-stolen'.
  (define (run-asyncs unblock)
    (catch #t
      (lambda () (%task-arm!) (unblock) (%rvm-run-asyncs))
      (lambda _ #f)))
  ;; A thread starts with asyncs blocked; a worker takes them, so that
  ;; cancelling the fork it runs interrupts it (`%task-cancel!').
  (run-asyncs (lambda () (%rvm-block-asyncs! -1)))
  (let loop ()
    (let ((g (%task-steal)))
      (if g (%run-stolen g) (%task-idle)))
    (run-asyncs noop)
    (loop)))

;; (Not under stock Guile, which loads this file for its interface when
;; it compiles a program for rvm.)
(when (defined? '%task-set-worker!)
  (%task-set-worker! %worker-loop))

(define (future? obj)
  "Whether OBJ is a future."
  (%future? obj))

(define (make-future thunk)
  "A future for THUNK: a latent fork. THUNK runs when the future is
touched, or earlier on a worker that steals it."
  (unless %started?
    (%task-start!)
    (set! %started? #t))
  (%task-fork thunk))

(define (touch future)
  "The values of FUTURE's thunk, running it now if nobody has yet. An
error it raised is raised again by every touch."
  (let loop ()
    (let ((c (%task-claim! future)))
      (cond ((eq? c #t)
             ((%task-result future)))
            (c
             (let ((r (if (procedure? c)
                          (%run c)
                          (with-dynamic-state c
                            (lambda () (%run (%task-thunk future)))))))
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
