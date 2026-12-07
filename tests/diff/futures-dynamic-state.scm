;; rvm only (expected output in futures-dynamic-state.scm.expected):
;; a fork runs in the dynamic state it was made in, whether its joiner
;; runs it or a worker steals it. Guile 3.0.9 futures run in the state of
;; whichever thread runs them, so its output depends on the schedule
;; (docs/guile-bugs.md).
(use-modules (ice-9 futures) (ice-9 threads))

(define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))

;; A future sees the dynamic state it was made in.
(define p (make-parameter 'outer))
(define fl (make-fluid 'fluid-outer))
(let ((fs (parameterize ((p 'inner))
            (with-fluids ((fl 'fluid-inner))
              (map (lambda (i) (future (begin (fib 20) (list i (p) (fluid-ref fl))))) (iota 6))))))
  (display (map touch fs)) (newline))
(display (list (p) (fluid-ref fl))) (newline)

;; Joined deeper than forked, and after the fork's extent closed.
(let ((f (parameterize ((p 'made)) (future (p)))))
  (display (parameterize ((p 'joined)) (touch f))) (newline))
(let ((f (future (list (p) (fluid-ref fl)))))
  (display (with-fluids ((fl 'deeper)) (parameterize ((p 'deeper)) (touch f)))) (newline))
(display (par-map (lambda (i) (parameterize ((p i)) (par-map (lambda (j) (list (p) j)) (iota 3)))) (iota 4)))
(newline)
