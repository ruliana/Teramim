;; (gc) returns after a collection, whichever thread runs it: a guardian
;; has its object by then.
(use-modules (ice-9 threads))
(define (once _)
  (let ((guardian (make-guardian)))
    (let ((object (cons #f #f))) (guardian object) (set! object #f))
    (gc)
    (guardian)))
(define (rounds) (map once (iota 50)))
(define (all? results) (and-map (lambda (l) (and-map pair? l)) results))
(write (all? (map join-thread (map (lambda (_) (call-with-new-thread rounds)) (iota 4)))))
(newline)
(write (all? (par-map (lambda (_) (rounds)) (iota 4))))
(newline)
