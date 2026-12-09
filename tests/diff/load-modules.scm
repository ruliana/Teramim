;; `load' expands a file in the module it is loaded from (its imports
;; and its own macros), and a file that defines two modules resolves
;; each name in the module its form belongs to (docs/guile-bugs.md, G20).
;; The truth is Guile's evaluator (.expected).
(use-modules (ice-9 match))
(define (t th) (catch #t th (lambda a (write a) (newline))))
(define-syntax-rule (show e) (t (lambda () (write e) (newline))))
(load "aux/load-lib.scm")
(show (list (classify '(1 2)) (classify 5)))
(define-syntax-rule (twice x) (list x x))
(load "aux/load-macro.scm")
(show doubled)
(define here (current-module))
(load "aux/load-two-modules.scm")
(set-current-module here)
(show ((@ (diff two-b) two-b-result)))
(show (module-name (current-module)))
