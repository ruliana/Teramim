;;; compile.scm -- Guile's compiler on rvm (docs/architecture.md, M6).
;;;
;;; Guile compiles tree-il to CPS and CPS to its own bytecode, which rvm
;;; cannot run.  Here the bytecode language holds rvm's form instead:
;;; Guile's tree-il -> CPS, rvm's lowering ((rvm lower)), and the text of
;;; the lowered CPS as a bytevector, behind a line that names the version
;;; (%code-header).  `load-thunk-from-memory' compiles it with rvm's
;;; backend.  So everything of Guile's that goes through bytecode (a
;;; value, `compile-file', `load-compiled', `eval-string') works
;;; unchanged.  This module replaces the tree-il language with a copy
;;; whose compiler chooser takes that route.  It loads when (language
;;; tree-il spec) does (kernel.scm, %after-load); (rvm repl) points Guile's REPL
;;; at it.
(define-module (rvm compile)
  #:use-module (system base compile)
  #:use-module (system base language)
  #:use-module (system base target)
  #:use-module (language tree-il)
  #:use-module (rnrs bytevectors)
  #:use-module (system vm loader)
  #:export (tree-il->cps-text compile-thunk))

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
(lazy split-folds (rvm split-fold))

(define (tree-il->cps-text exp env level)
  (let ((opts (opts-for-level (cps-level level))))
    (call-with-values (lambda () (compile-cps exp env opts))
      (lambda (cps . _)
        (call-with-output-string
          (lambda (port) (emit-program (lower cps opts) port (eq? (vm-engine) 'debug))))))))

;; The thunk that computes the value of X (what Guile's REPL runs).
(define (compile-thunk x . options)
  (load-thunk-from-memory (apply compile x #:to 'bytecode options)))

(let* ((spec (resolve-module '(language tree-il spec)))
       (old (module-ref spec 'tree-il))
       (value (lookup-language 'value))
       (bytecode (lookup-language 'bytecode))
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
    #:lowerer (lambda (level opts)
                (let ((lower ((language-lowerer old) level opts)))
                  (lambda (exp env) (split-folds (lower exp env)))))
    #:analyzer (language-analyzer old)
    #:compiler-chooser
    (lambda (target level opts)
      ;; Code for a target that `with-target' names, this machine
      ;; included, is for a Guile there.
      (if (and (or (eq? target bytecode) (eq? target value))
               (eq? (target-type) %host-type))
          (cons 'bytecode
                (lambda (exp env opts)
                  (values (string->utf8
                           (string-append %code-header (tree-il->cps-text exp env level)))
                          env env)))
          (choose target level opts))))))
