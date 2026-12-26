;;; `%pure?' of calls that a macro writes (docs/architecture.md 10.6).
;;; rvm-only.  A macro that defines a macro leaves its syntax in the
;;; program as a constant, and that holds the very list that names the
;;; module of the calls: the exporter once wrote these as shared
;;; constants, and the analysis saw calls to unknown procedures.
(add-to-load-path "tests/diff/aux")
(use-modules (pure-macros))
(define-caller call)
(define-logger logged)

(define (f x) (call x))
(define (g x) (pair-up 1 x))
(define (h x) (logged x))
(write (list (f 2) (%pure? f) (%effect-of f)))
(newline)
(write (list (g 2) (%pure? g) (%effect-of g)))
(newline)
(write (list (h 2) (%pure? h) (->bool (%effect-of h))))
(newline)
