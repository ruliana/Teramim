;; Loading this once fills the code cache with rvm's compiler: a
;; top-level macro makes the exporter evaluate a transformer, which
;; loads rvm's evaluator too. Used by tools/bootstrap.sh (stage 0) and
;; by CI to warm the cache before parallel runs.
(define-syntax seed (syntax-rules () ((_ x) x)))
(display (eval '(seed 1) (current-module)))
(newline)
