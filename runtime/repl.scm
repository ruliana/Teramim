;;; repl.scm -- what `rvm' runs with no program: Guile's REPL, compiling
;;; each expression with Guile's compiler running on rvm ((rvm compile)).
(use-modules (ice-9 top-repl))
(top-repl)
