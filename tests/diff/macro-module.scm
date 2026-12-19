;;; A macro a compiled program defines, used by code that `eval' and
;;; `load' expand at run time: the names it introduces are looked up in
;;; the program's module (docs/guile-bugs.md, G38).  rvm-only: compiled
;;; stock Guile 3.0.10 to 3.0.12, loaded with `load-compiled', cannot find
;;; them; the truth is its evaluator.
(define (show x) (write x) (newline))
(define counter 0)
(define-syntax-rule (twice e) (begin e e))
(eval '(twice (set! counter (+ counter 1))) (current-module))
(show (eval 'counter (current-module)))
(define-syntax-rule (pair-of x) (list x (vector x)))
(show (eval '(pair-of 'a) (current-module)))
