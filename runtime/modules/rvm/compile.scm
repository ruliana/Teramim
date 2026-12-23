;;; compile.scm -- Guile's compiler on rvm (docs/architecture.md, M6).
;;;
;;; Guile compiles to a value through its own bytecode, which rvm cannot
;;; run.  This module routes tree-il -> value the way the exporter goes:
;;; Guile's tree-il -> CPS, rvm's lowering ((rvm lower)), then rvm's
;;; backend (%compile-cps-text).  It replaces the tree-il language with a
;;; copy whose compiler chooser picks that route for the value language,
;;; so `compile' and `compile-and-load' use it.  It loads when (system base
;;; compile) does (kernel.scm, %after-load); (rvm repl) points Guile's REPL
;;; at it.
(define-module (rvm compile)
  #:use-module (system base compile)
  #:use-module (system base language)
  #:use-module (language tree-il)
  #:export (tree-il->cps-text rvm-compile-tree-il compile-thunk))

;; Guile's levels 0 and 1 use its baseline compiler, which never makes
;; CPS: rvm compiles those at level 2.
(define (cps-level level) (max 2 (min 3 level)))

;; The CPS pipeline (~100 modules) loads on the first compilation, as
;; Guile's does, not when the REPL or (system base compile) starts.
(define-syntax-rule (lazy name module)
  (define name
    (let ((proc #f))
      (lambda args
        (unless proc (set! proc (module-ref (resolve-interface 'module) 'name)))
        (apply proc args)))))
(lazy compile-cps (language tree-il compile-cps))
(lazy opts-for-level (rvm lower))
(lazy lower (rvm lower))
(lazy emit-program (rvm lower))
(lazy vm-engine (system vm vm))

(define (tree-il->cps-text exp env level)
  (let ((opts (opts-for-level (cps-level level))))
    (call-with-values (lambda () (compile-cps exp env opts))
      (lambda (cps . _)
        (call-with-output-string
          (lambda (port) (emit-program (lower cps opts) port (eq? (vm-engine) 'debug))))))))

;; Set by `compile-thunk': return the thunk instead of its value.
(define %want-thunk (make-parameter #f))

(define (rvm-compile-tree-il exp env level)
  (let ((thunk (%compile-cps-text (tree-il->cps-text exp env level))))
    (cond
     ((%want-thunk) (values thunk env env))
     ((eq? env (current-module)) (values (thunk) env env))
     (else
      (save-module-excursion
       (lambda ()
         (set-current-module env)
         (values (thunk) env env)))))))

;; Like `compile' to a value, but return the thunk that computes the
;; value instead of calling it (what Guile's REPL gets from
;; load-thunk-from-memory).
(define* (compile-thunk x #:key (from (current-language)) (env (current-module))
                        (optimization-level (default-optimization-level))
                        (warning-level (default-warning-level)) (opts '()))
  (parameterize ((%want-thunk #t))
    (compile x #:from from #:to 'value #:env env #:opts opts
             #:optimization-level optimization-level
             #:warning-level warning-level)))

(let* ((spec (resolve-module '(language tree-il spec)))
       (old (module-ref spec 'tree-il))
       (value (lookup-language 'value))
       (choose (language-compiler-chooser old)))
  (module-set!
   spec 'tree-il
   (make-language
    #:name (language-name old)
    #:title (language-title old)
    #:reader (language-reader old)
    #:printer (language-printer old)
    #:parser (language-parser old)
    #:compilers (language-compilers old)
    #:decompilers (language-decompilers old)
    #:evaluator (language-evaluator old)
    #:joiner (language-joiner old)
    #:for-humans? (language-for-humans? old)
    #:make-default-environment (language-make-default-environment old)
    #:lowerer (language-lowerer old)
    #:analyzer (language-analyzer old)
    #:compiler-chooser
    (lambda (target level opts)
      (if (eq? target value)
          (cons 'value
                (lambda (exp env opts) (rvm-compile-tree-il exp env level)))
          (choose target level opts))))))
