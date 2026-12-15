;;; (rvm parallel): automatic parallelism for pure element-wise loops
;;; (docs/architecture.md 10.6).
;;;
;;; `vector-map' over a procedure whose effect summary is pure runs as a
;;; tree of latent forks over index ranges. A fork costs an object and a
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

(define-module (rvm parallel)
  #:use-module (ice-9 futures)
  #:export (parallel-vector-map
            vector-map/auto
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
       (%pure? f)))

(define (%range f v lo hi grain)
  ;; The elements lo..hi-1 mapped: a chunk vector, or a pair of subtrees.
  (if (<= (- hi lo) grain)
      (begin
        (when (%task-cancelled?) (throw '%task-cancelled))
        (let ((out (make-vector (- hi lo))))
          (let loop ((i lo))
            (when (< i hi)
              (vector-set! out (- i lo) (f (vector-ref v i)))
              (loop (+ i 1))))
          out))
      (let* ((mid (ash (+ lo hi) -1))
             (right (make-future (lambda () (%range f v mid hi grain))))
             (left (catch #t
                     (lambda () (%range f v lo mid grain))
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

(define (parallel-vector-map f v)
  "As (vector-map F V) for a pure F, as a tree of latent forks."
  (let* ((n (vector-length v))
         (out (make-vector n)))
    (%blit! (%range f v 0 n (%grain n)) out 0)
    out))

(define (vector-map/auto seq)
  "Wrap the sequential one-vector `vector-map' SEQ: pure procedures over
vectors run in parallel."
  (case-lambda
    ((f v)
     (if (and (vector? v) (procedure? f) (parallelizable? f (vector-length v)))
         (parallel-vector-map f v)
         (seq f v)))
    ((f . vs) (apply seq f vs))))
