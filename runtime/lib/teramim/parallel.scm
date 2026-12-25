;;; (teramim parallel) -- for libraries that write their own loops: finish
;;; a long loop over a pure procedure on several cores, as `map' does by
;;; itself (docs/architecture.md 10.6).
;;;
;;; The loop starts in order.  It notes when it started, looks now and then
;;; whether it takes long, and hands what is left to `in-chunks'.
;;;
;;;   (define start (loop-start f l))          ; #f: just loop in order
;;;   ... after DONE elements, with N left ...
;;;   (let ((left (loop-left start done (lambda () n) f)))
;;;     (cond ((not left) ...)                 ; not long, so far
;;;           ((eq? left 'in-order) ...)       ; stop looking
;;;           (else (in-chunks left n
;;;                            (lambda (at count)
;;;                              (lambda (k) RESULTS-OF-F-FROM-(at k)-TO-(at k+1)))
;;;                            (lambda (next) ... (next 0) ... (next 1) ...)))))

(define-module (teramim parallel)
  #:export (pure? loop-start loop-left in-chunks))

(define (pure? f)
  "True if calling F is proven to have no effect. It may raise an error,
never return, or read what something else changes."
  (%pure? f))

(define (loop-start f x)
  "The time, for `loop-left', at the start of a loop that calls F for each
element of the list X, or for X elements, or for some of them. #f if the
loop need not look at it: loops run in order (there is one core, or the
environment variable RVM_NO_AUTOPAR is set), or the last loops over F that
were not shorter took no time."
  (let ((start (%start-clock f x)))
    (and (exact-integer? start) start)))

(define (loop-left start done count f . data)
  "Whether a loop that calls F for each element, and has done DONE of them
since START, should do the rest in parallel. (COUNT) says how many are
left, or #f if that is unknown; it is only asked of a late loop. DATA: the
lists or vectors that hold what F is called with, one for each of its first
arguments, #f for one that comes from elsewhere. It lets F call a procedure
that it finds there. The answer
is how many microseconds the rest takes in order; `in-order' if it should
stay so, as F is not proven pure or too short; #f if it is too early to
tell."
  (apply %loop-left start done count f data))

(define (in-chunks left n make-run proc)
  "Do N elements, which take LEFT microseconds, in COUNT chunks. Chunk K
starts at element (AT K), and ((MAKE-RUN AT COUNT) K) does it, without
effects. Return what (PROC NEXT) returns: (NEXT K), asked for each K from 0
on, is a list of the result of chunk K. It is #f where the loop must go on
in order, from element (AT K): that chunk raises an error, there are no
more, or PROC was entered again through a continuation. PROC may have
effects, if a run does not see them."
  (%in-chunks left n make-run proc))
