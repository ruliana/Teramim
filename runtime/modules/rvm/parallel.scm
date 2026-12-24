;;; (rvm parallel): automatic parallelism for pure element-wise loops
;;; (docs/architecture.md 10.6).
;;;
;;; `vector-map' (one or several vectors, `(rnrs base)', `(scheme base)',
;;; `(srfi srfi-43)' with its index argument), srfi-43 `vector-map!',
;;; `vector-for-each' and `array-map!' over a procedure whose effect
;;; summary is pure run as a tree of latent forks over index ranges. A fork costs an object and a
;;; push; it only becomes a task if a heartbeat promotes it and a worker
;;; steals it, so the sequential case pays the forks and nothing else.
;;;
;;; Same answers as the sequential loop:
;;; - the error raised is the one of the lowest index: a node runs its
;;;   left half itself and raises its error before it looks at the right
;;;   half;
;;; - when the left half raises, the right half is cancelled: it never
;;;   starts, or the worker running it (or a fork it made) is
;;;   interrupted by an async, and nobody waits for it;
;;; - forks see the dynamic state of the loop (the scheduler's rule);
;;; - each range builds its own chunk, in its own heap; the chunks are
;;;   copied into the result after the joins, so no task stores into an
;;;   object that another one owns.

;;; - `vector-for-each' over a pure procedure has no effect to order:
;;;   only its errors and its termination show, and they are those of the
;;;   loop in order;
;;; - `vector-map!' and `array-map!' store the results after all the
;;;   calls, in order; if a call raises, the sequential loop runs again
;;;   to store the elements before it and raise (the procedure's order of application is unspecified
;;;   for both, as for `vector-map'; a pure procedure that reads the
;;;   target itself sees it unchanged).

(define-module (rvm parallel)
  #:use-module (ice-9 futures)
  #:export (parallel-vector-map
            parallel-build
            vector-map/auto
            vector-for-each/auto
            srfi-43-vector-map/auto
            srfi-43-vector-map!/auto
            srfi-43-vector-for-each/auto
            parallelizable?))

;; Leaves per worker: enough slack for uneven element costs.
(define %leaves-per-thread 8)

(define (%grain n)
  (max 1 (quotient n (* %leaves-per-thread (+ 1 (%task-workers))))))

(define (parallelizable? f n)
  "Whether a loop of N calls to F may run in parallel: F is pure and
there are workers."
  (and (> n 1)
       (> (%task-workers) 0)
       ;; The question must not cost more than the loop: a step takes
       ;; about as long as calling a small procedure a few times.
       (%pure? f (* 8 n))))

(define (%range elt lo hi grain)
  ;; (ELT i) for lo..hi-1: a chunk vector, or a pair of subtrees.
  (if (<= (- hi lo) grain)
      (begin
        (when (%task-cancelled?) (throw '%task-cancelled))
        (let ((out (make-vector (- hi lo))))
          (let loop ((i lo))
            (when (< i hi)
              (vector-set! out (- i lo) (elt i))
              (loop (+ i 1))))
          out))
      (let* ((mid (ash (+ lo hi) -1))
             (right (make-future (lambda () (%range elt mid hi grain))))
             (left (catch #t
                     (lambda () (%range elt lo mid grain))
                     (lambda args
                       (%task-cancel! right)
                       (apply throw args)))))
        (cons left (touch right)))))

(define (%blit! tree out at)
  ;; Copy the chunks of TREE into OUT from index AT; the next index.
  (if (pair? tree)
      (%blit! (cdr tree) out (%blit! (car tree) out at))
      (let ((n (vector-length tree)))
        (vector-move-left! tree 0 n out at)
        (+ at n))))

(define (%tree elt n)
  (%range elt 0 n (%grain n)))

(define (parallel-build elt n)
  "A fresh vector of (ELT i) for i below N, ELT called in parallel."
  (let ((out (make-vector n)))
    (%blit! (%tree elt n) out 0)
    out))

(define (parallel-vector-map f v)
  "As (vector-map F V) for a pure F, as a tree of latent forks."
  (parallel-build (lambda (i) (f (vector-ref v i))) (vector-length v)))

;; Index I's element of one loop over the vectors VS: (F x ...), or
;; (F i x ...) with INDEX?.
(define (%element f vs index?)
  (cond ((and (null? (cdr vs)) (not index?))
         (let ((v (car vs))) (lambda (i) (f (vector-ref v i)))))
        ((null? (cdr vs))
         (let ((v (car vs))) (lambda (i) (f i (vector-ref v i)))))
        (else
         (lambda (i)
           (let ((xs (map (lambda (v) (vector-ref v i)) vs)))
             (if index? (apply f i xs) (apply f xs)))))))

;; The loop's length if the parallel path applies: F a procedure, VS
;; vectors whose lengths SAME? accepts (otherwise the sequential
;; procedure reports the error), F pure, workers.
(define (%loop-length f vs same?)
  (and (procedure? f)
       (pair? vs)
       (and-map vector? vs)
       (let ((n (apply min (map vector-length vs))))
         (and (or (not same?) (and-map (lambda (v) (= (vector-length v) n)) vs))
              (parallelizable? f n)
              n))))

;; A wrapper of the sequential loop SEQ. SAME?: the vectors must have
;; one length (R6RS); otherwise the shortest decides. INDEX?: F gets the
;; index first (SRFI 43). DONE: what to do with the results: 'vector
;; (return them), 'store (into the first vector), 'none (for-each).
(define (%auto seq same? index? done)
  (define (run f vs)
    (let ((n (%loop-length f vs same?)))
      (if n
          (case done
            ((vector) (parallel-build (%element f vs index?) n))
            ;; The sequential loop stores the elements before the one
            ;; that raises: on an error, run it (F is pure: calling it
            ;; again shows only as time) to store them and raise.
            ((store) (if (catch #t
                           (lambda () (%blit! (%tree (%element f vs index?) n) (car vs) 0))
                           (lambda args #f))
                         *unspecified*
                         (apply seq f vs)))
            (else (%tree (%element f vs index?) n) *unspecified*))
          (apply seq f vs))))
  (case-lambda
    ((f v) (run f (list v)))
    ((f . vs) (run f vs))))

;; A loop over a pure procedure is pure in its turn, except the one that
;; stores: the vectors and tasks a run makes are its own.
(define (%pure-auto . args)
  (%stand-in! (apply %auto args)
              (lambda (f . vs) (apply f 0 vs) (make-vector 0))))

;; (rnrs base) and (scheme base): vectors of unequal lengths go to the
;; sequential loop, which raises (R6RS) or does what Guile does.
(define (vector-map/auto seq) (%pure-auto seq #t #f 'vector))
(define (vector-for-each/auto seq) (%pure-auto seq #t #f 'none))
(define (srfi-43-vector-map/auto seq) (%pure-auto seq #f #t 'vector))
(define (srfi-43-vector-map!/auto seq) (%auto seq #f #t 'store))
(define (srfi-43-vector-for-each/auto seq) (%pure-auto seq #f #t 'none))
