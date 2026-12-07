;;; (fibers operations): Concurrent ML operations, with the interface of
;;; the Fibers library. An operation is a set of base operations; each has
;;; a try procedure (a thunk returning a result thunk if the operation can
;;; complete now, else #f), a block procedure (called with the operation's
;;; state flag, the scheduler and a resume procedure once the caller is
;;; suspended) and an optional wrap procedure for the result.
;;;
;;; The state flag is an atomic box: W (waiting), C (claimed: someone is
;;; committing a rendezvous), S (synchronized). Whoever moves it from W to
;;; S owns the right to resume the waiter, so a choice completes exactly
;;; one of its operations.

(define-module (fibers operations)
  #:use-module (fibers internal)
  #:use-module (ice-9 threads)
  #:use-module (ice-9 atomic)
  #:use-module (srfi srfi-9)
  #:export (make-base-operation
            wrap-operation
            choice-operation
            perform-operation
            operation?))

(define-record-type <base-operation>
  (make-base-operation wrap-fn try-fn block-fn)
  base-operation?
  (wrap-fn base-wrap-fn)
  (try-fn base-try-fn)
  (block-fn base-block-fn))

(define-record-type <choice-operation>
  (make-choice-operation base-ops)
  choice-operation?
  (base-ops choice-base-ops))             ; a vector

(define (operation? x) (or (base-operation? x) (choice-operation? x)))

(define (base-ops op)
  (if (base-operation? op) (vector op) (choice-base-ops op)))

(define (wrap-operation op f)
  "An operation like OP whose results are passed through F."
  (define (wrap base)
    (let ((inner (base-wrap-fn base)))
      (make-base-operation
       (if inner
           (lambda args (call-with-values (lambda () (apply inner args)) f))
           f)
       (base-try-fn base)
       (base-block-fn base))))
  (if (base-operation? op)
      (wrap op)
      (make-choice-operation (vector-map* wrap (choice-base-ops op)))))

(define (vector-map* f v)
  (let* ((n (vector-length v)) (out (make-vector n)))
    (let loop ((i 0))
      (when (< i n)
        (vector-set! out i (f (vector-ref v i)))
        (loop (+ i 1))))
    out))

(define (choice-operation . ops)
  "An operation that completes exactly one of OPS."
  (if (and (pair? ops) (null? (cdr ops)))
      (car ops)
      (make-choice-operation
       (list->vector (apply append (map (lambda (op) (vector->list (base-ops op))) ops))))))

(define (perform-operation op)
  "Complete OP, waiting if none of its base operations can complete now.
In a fiber the fiber is suspended; elsewhere the thread blocks."
  (let* ((bases (base-ops op))
         (n (vector-length bases)))
    (define (wrapped-resume resume wrap-fn)
      (if wrap-fn
          (lambda (thunk) (resume (lambda () (call-with-values thunk wrap-fn))))
          resume))
    (define (block sched resume)
      (let ((flag (make-atomic-box 'W)))
        (let loop ((i 0))
          (when (< i n)
            (let ((base (vector-ref bases i)))
              ((base-block-fn base) flag sched (wrapped-resume resume (base-wrap-fn base))))
            (loop (+ i 1))))))
    (define (wait)
      (if (current-fiber)
          (let ((sched (current-scheduler)))
            ((suspend-current-fiber
              (lambda (fiber)
                (block sched (lambda (thunk) (schedule-fiber! sched fiber thunk)))))))
          ;; A thread that is not a fiber: sleep on a condition variable.
          (let ((m (make-mutex)) (cv (make-condition-variable)) (result #f))
            (block #f (lambda (thunk)
                        (lock-mutex m)
                        (set! result thunk)
                        (signal-condition-variable cv)
                        (unlock-mutex m)))
            (lock-mutex m)
            (let loop ()
              (unless result
                (wait-condition-variable cv m)
                (loop)))
            (unlock-mutex m)
            (result))))
    ;; Try each base operation, from a random one on.
    (let ((start (if (> n 1) (random n) 0)))
      (let loop ((k 0))
        (if (= k n)
            (wait)
            (let* ((base (vector-ref bases (modulo (+ start k) n)))
                   (thunk ((base-try-fn base))))
              (if thunk
                  (let ((wrap-fn (base-wrap-fn base)))
                    (if wrap-fn (call-with-values thunk wrap-fn) (thunk)))
                  (loop (+ k 1)))))))))
