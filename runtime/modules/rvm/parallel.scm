;;; (rvm parallel): loops over a pure procedure that turned out long run
;;; on several cores (docs/architecture.md 10.6).
;;;
;;; A loop starts in order, on its own thread, and reads the time now and
;;; then (`%loop-clock', `%loop-late'). Once it is late and what is left
;;; is long, `parallel-chunks' runs the rest, if the procedure is pure:
;;; the elements are divided into chunks, and the chunks run as a tree of
;;; latent forks. A fork costs an object and a push; it only becomes a
;;; task if a heartbeat promotes it and a worker steals it.
;;;
;;; Same answers as the loop in order:
;;; - a chunk that raises stops the chunks after it (they never start, or
;;;   the worker running one is interrupted by an async, and nobody waits
;;;   for it). The results before it count, and the loop goes on in order
;;;   from there: the procedure is pure, so all that shows is the error,
;;;   raised where and how the loop in order raises it;
;;; - forks see the dynamic state of the loop (the scheduler's rule);
;;; - each chunk builds its result in its own heap, and the loop's thread
;;;   puts them together after the joins, so no task stores into an
;;;   object that another one owns.
;;;
;;; `vector-map!' and `array-map!' store a chunk's results after the calls
;;; of all chunks (the procedure's order of application is unspecified for both, as for
;;; `vector-map'; a pure procedure that reads the target itself sees it
;;; unchanged).

(define-module (rvm parallel)
  #:use-module (ice-9 futures)
  #:export (parallel-chunks
            in-chunks
            loop/auto
            vector-map/auto
            vector-for-each/auto
            srfi-43-vector-map/auto
            srfi-43-vector-map!/auto
            srfi-43-vector-for-each/auto))

;; Chunks per thread: enough slack for uneven element costs.
(define %chunks-per-thread 8)
;; What a chunk takes at least.
(define %chunk-us 40)

;; What the thunk of FORK returns; only its maker joins it, once. (`touch'
;; keeps the result in the future for others, which publishes all of it.)
(define %run-stolen (@@ (ice-9 futures) %run-stolen))
(define (%join fork)
  (let ((c (%task-claim! fork)))
    (cond ((eq? c #t)
           ((%task-result fork)))
          (c
           (let ((r (if (procedure? c)
                        (c)
                        (with-dynamic-state c (%task-thunk fork)))))
             (%task-done! fork #f)
             r))
          (else
           ;; Stolen and running. Not `touch''s help with another fork
           ;; meanwhile: that can be a later chunk of this loop, or of one
           ;; that waits for this thread, and such a chunk may never end.
           (%task-wait fork)
           (%join fork)))))

;; The results of chunks LO..HI-1, in order, up to the first one that
;; raises; the last pair is then the arguments of its throw, after a mark.
;; Nothing here or in a run stores into an object older than what it
;; stores: a heartbeat gives the task a new heap, and an object that one
;; of an older heap refers to is published, with all it refers to.
(define %raised (list 'raised))
(define (%run-chunks run lo hi)
  (if (= (- hi lo) 1)
      (catch #t
        (lambda () (list (run lo)))
        (lambda args
          ;; (The fork this runs in was cancelled: not this loop's affair.)
          (when (eq? (car args) '%task-cancelled) (apply throw args))
          (cons %raised args)))
      (let* ((mid (ash (+ lo hi) -1))
             (right (make-future (lambda () (%run-chunks run mid hi))))
             (left (catch #t
                     (lambda ()
                       (%task-beat!)
                       (%run-chunks run lo mid))
                     (lambda args
                       (%task-cancel! right)
                       (apply throw args)))))
        (if (memq %raised left)
            (begin
              (%task-cancel! right)
              left)
            (append left (%join right))))))

;; How many chunks for N elements that take LEFT microseconds, and where
;; chunk K starts.
(define (%count left n)
  (max 2 (min n (quotient left %chunk-us)
              (* %chunks-per-thread (+ 1 (%task-workers))))))
(define (%at n count)
  (lambda (k) (quotient (* k n) count)))

(define (parallel-chunks left n make-run)
  "Run what is left of a loop, N elements that take LEFT microseconds, in
parallel: cut it into COUNT chunks, chunk K from element (AT K) on, and
return the list of ((MAKE-RUN AT COUNT) K), in order, up to the first
chunk that raises. A run has no effects."
  (let* ((count (%count left n))
         (run (make-run (%at n count) count))
         (done (%run-chunks run 0 count))
         (raised (memq %raised done)))
    (if (not raised)
        done
        (let ((done (list-head done (- (length done) (length raised)))))
          ;; A chunk that finishes now has nothing wrong with it: what
          ;; stopped it came from outside (an async: a signal handler).
          (when (catch #t (lambda () (run (length done)) #t) (lambda args #f))
            (apply throw (cdr raised)))
          done))))

;; (RUN K) in a list; what it raised instead, in a vector.
(define (%attempt run k)
  (catch #t
    (lambda () (list (run k)))
    (lambda args
      (when (eq? (car args) '%task-cancelled) (apply throw args))
      (list->vector args))))

(define (in-chunks left n make-run proc)
  "As `parallel-chunks', for a loop that takes the results one by one, each
as soon as it is there: a later chunk that takes for ever does not keep an
earlier one from raising an error, or from ending the loop. Return what
(PROC NEXT) returns. (NEXT K), asked for each K from 0 on, is a list of
the result of chunk K, or #f when the loop in order takes over at chunk K:
because that one raises, there are no more, or PROC was entered again
through a continuation. PROC may have effects, if a run does not see them."
  (let* ((count (%count left n))
         (run (make-run (%at n count) count))
         (at 0)
         ;; The forks not joined yet: the last one made is the next chunk.
         (forks (let fork ((k (- count 1)) (forks '()))
                  (if (= k 0)
                      forks
                      (fork (- k 1) (cons (make-future (lambda () (%attempt run k)))
                                          forks))))))
    (define (stop!)
      (when forks (for-each %task-cancel! forks))
      (set! forks #f))
    (define (next k)
      (cond ((or (not forks) (not (= k at)) (= k count)) #f)
            (else
             (%task-beat!)
             (let ((result (if (= k 0)
                               (%attempt run 0)
                               (let ((fork (car forks)))
                                 (set! forks (cdr forks))
                                 (%join fork)))))
               (cond ((pair? result)
                      (set! at (+ k 1))
                      result)
                     (else
                      (stop!)
                      ;; (As in `parallel-chunks': an async stopped it.)
                      (when (pair? (%attempt run k))
                        (apply throw (vector->list result)))
                      #f))))))
    (dynamic-wind
      (lambda () #f)
      (lambda () (proc next))
      stop!)))

;;; Loops over an index

(define (loop/auto f start n elt put)
  "(PUT i (ELT i)) for i below N, in order, where ELT calls F and does
nothing else; a long loop over a pure F calls ELT in parallel. START is
what `%loop-clock' answered."
  (define (in-order i)
    (when (< i n)
      (put i (elt i))
      (in-order (+ i 1))))
  (define (chunks from left)
    (%pure-chunks
     f left (- n from)
     (lambda (at count)
       (lambda (k)
         ;; The results, last first. (Not stored into a vector made
         ;; before them: see `%run-chunks'.)
         (let ((end (+ from (at (+ k 1)))))
           (let loop ((i (+ from (at k))) (out '()))
             (if (< i end)
                 (loop (+ i 1) (cons (elt i) out))
                 (cons end out))))))))
  (define (store chunks i)
    (if (null? chunks)
        (in-order i)
        (let ((end (caar chunks)))
          (let loop ((j (- end 1)) (out (cdar chunks)))
            (when (pair? out)
              (put j (car out))
              (loop (- j 1) (cdr out))))
          (store (cdr chunks) end))))
  (let loop ((i 0) (look 1))
    (when (< i n)
      (let* ((us (and (= i look) (%loop-late start)))
             (left (and us (%long-rest f us i (- n i)))))
        (if left
            (store (chunks i left) i)
            (begin
              (put i (elt i))
              (loop (+ i 1) (if (= i look) (* 4 look) look))))))))

;;; Vectors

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

;; A wrapper of the sequential loop SEQ over vectors, in order. SAME?:
;; the vectors must have one length (R6RS), and SEQ reports it; otherwise
;; the shortest decides. INDEX?: F gets the index first (SRFI 43). DONE:
;; what to do with the results: 'vector (return them), 'store (into the
;; first vector), 'none (for-each).
(define (%auto seq same? index? done)
  (define (run f start vs)
    (let* ((n (apply min (map vector-length vs)))
           (out (case done
                  ((vector) (make-vector n))
                  ((store) (car vs))
                  (else #f))))
      (loop/auto f start n (%element f vs index?)
                 (if out
                     (lambda (i x) (vector-set! out i x))
                     (lambda (i x) #f)))
      (if (eq? done 'vector) out *unspecified*)))
  (case-lambda
    ((f v)
     (let ((start (and (vector? v) (%loop-clock f (vector-length v)))))
       (if (exact-integer? start)
           (run f start (list v))
           (seq f v))))
    ((f . vs)
     (let ((start (and (pair? vs)
                       (and-map vector? vs)
                       (or (not same?)
                           (apply = (map vector-length vs)))
                       (%loop-clock f (vector-length (car vs))))))
       (if (exact-integer? start)
           (run f start vs)
           (apply seq f vs))))))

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

;; (Not under stock Guile, which loads this file for its interface when it
;; compiles a program for rvm.)
(when (defined? '%engine)
  (hashq-set! (@@ (guile) %engine) 'parallel-chunks parallel-chunks)
  (hashq-set! (@@ (guile) %engine) 'in-chunks in-chunks))
