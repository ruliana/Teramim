;;; repl.scm -- Guile's REPL on rvm.  Loaded when (system repl common)
;;; is (kernel.scm, %after-load).
(define-module (rvm repl)
  #:use-module (system base language)
  #:use-module (system repl common)
  #:use-module (rvm compile))

;; Guile's REPL compiles to bytecode and loads that; on rvm it compiles to
;; a thunk through (rvm compile).
(let ((common (resolve-module '(system repl common))))
  (define (private name) (module-ref common name))
  (module-set!
   common 'repl-prepare-eval-thunk
   (lambda (repl form)
     (let ((lang (repl-language repl)))
       (if (and (language-evaluator lang)
                (or (null? (language-compilers lang))
                    (repl-option-ref repl 'interp)))
           (lambda () ((language-evaluator lang) form (current-module)))
           (compile-thunk form
                          #:from lang
                          #:opts ((private 'repl-compile-options) repl)
                          #:optimization-level ((private 'repl-optimization-level) repl)
                          #:warning-level ((private 'repl-warning-level) repl)
                          #:env (current-module)))))))
