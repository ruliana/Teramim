;;; lower.scm -- the CPS pipeline shared by the exporter (export/export.scm,
;;; on stock Guile) and rvm's own compiler ((rvm compile), on rvm): Guile's
;;; compiler up to CPS, with the converter, effect and type tables
;;; adjusted for rvm's abstract primcalls, then our lowering and the text
;;; form the VM loads.  Loading this module changes those Guile tables
;;; for the whole process.
(define-module (rvm lower)
  #:use-module (system base compile)
  #:use-module (system base language)
  #:use-module (system base optimize)
  #:use-module (language cps)
  #:use-module (language cps intmap)
  #:use-module (language cps optimize)
  #:use-module (language cps split-rec)
  #:use-module (language cps closure-conversion)
  #:use-module (language cps renumber)
  #:use-module (ice-9 match)
  #:use-module ((system syntax internal) #:select (syntax? syntax-expression
                                                   syntax-wrap syntax-module
                                                   syntax-sourcev))
  #:export (lower opts-for-level emit-program encode reflective-file?))

;;; Keep high-level primcalls.  Guile's tree-il->cps lowers these to raw
;;; memory ops on Guile's own heap layout; dropping the converters makes
;;; the default converter emit e.g. (primcall car #f x) instead.
(define converters (@@ (language tree-il compile-cps) *primcall-converters*))
(for-each (lambda (op) (hashq-remove! converters op))
          '(vector-length vector-ref vector-ref/immediate vector-set!
            vector-set!/immediate vector-init! allocate-vector make-vector
            make-vector/immediate
            cons car cdr set-car! set-cdr!
            box %box-ref %box-set! box-ref box-set!
            struct-vtable allocate-struct struct-ref/immediate
            struct-set!/immediate struct-init! struct-ref struct-set!
            bv-length string-length string-ref string-set!
            integer->char char->integer
            make-atomic-box atomic-box-ref atomic-box-set! atomic-box-swap!
            atomic-box-compare-and-swap!))

;;; Effects for the primcalls we keep.  Guile's effects analysis only
;;; knows the lowered forms (scm-ref/immediate, ...); without entries
;;; these would get &all-effects, and CSE, DCE and LICM could not touch
;;; them.  Same descriptions Guile 2.2 used for the high-level forms.
;; (rvm lower-effects), compiled ahead like any module: expanding these
;; forms with `eval' at run time took ~100 ms of every compiler start.
(save-module-excursion (lambda () (primitive-load-path "rvm/lower-effects")))

;;; Type inference for the same primcalls.  Guile infers index and size
;;; types from the lowered forms (the u64 range checks around scm-ref);
;;; without these, a loop counter used as a vector index stays a generic
;;; number and specialize-numbers cannot unbox arithmetic on it (mbrot:
;;; (inexact x) after (vector-ref m x) stayed a generic `mul').
;; Defined in (rvm lower-types), for the same reason.
(save-module-excursion (lambda () (primitive-load-path "rvm/lower-types")))

;;; The tree-il optimizer resolves its passes' modules lazily
;;; (make-optimizer).  Compiling one of those files would otherwise create
;;; its module empty first (define-module, at expansion time), and the
;;; optimizer would then find the pass missing.  Guile's own build avoids
;;; this with a bootstrap compiler; load them all up front instead.
(for-each resolve-interface
          '((language tree-il resolve-free-vars) (language tree-il primitives)
            (language tree-il letrectify) (language tree-il peval)
            (language tree-il eta-expand) (language tree-il inlinable-exports)
            (language tree-il debug)))

(define (cps-optimizations)
  (available-optimizations 'cps))

(define (opts-for-level level)
  (map (match-lambda ((kw lvl) (cons kw (<= lvl level))))
       (cps-optimizations)))

;; Our lowering: Guile's lower-cps minus reify-primitives and
;; add-loop-instrumentation.
(define (lower exp opts)
  (let* ((exp (split-rec exp))
         (exp (optimize-higher-order-cps exp opts))
         (exp (convert-closures exp))
         (exp (optimize-first-order-cps exp opts)))
    (renumber exp)))

;; Constants `write' cannot print readably are encoded as lists headed
;; by a marker symbol; the VM's loader rebuilds them (ir/sexp.rs).
(define (encode x)
  ;; Returns the encoding; `ctor?' says it is a `(%%rvm:NAME%% ...)'
  ;; constructor form (as opposed to data that merely starts with such
  ;; a symbol).
  (define (enc x)
    (cond
     ((syntax? x)
      (values (list '%%rvm:syntax%%
                    (encode (syntax-expression x)) (encode (syntax-wrap x))
                    (encode (syntax-module x)) (encode (syntax-sourcev x)))
              #t))
     ((pair? x)
      (let ((a (encode (car x))))
        (call-with-values (lambda () (enc (cdr x)))
          (lambda (d ctor?)
            (cond
             ;; `write' would splice an encoded cdr into the list.
             (ctor? (values (list '%%rvm:cons%% a d) #t))
             ((and (eq? a (car x)) (eq? d (cdr x))) (values x #f))
             (else (values (cons a d) #f)))))))
     ((vector? x)
      (let* ((l (vector->list x)) (e (map encode l)))
        (values (if (equal? e l) x (list->vector e)) #f)))
     (else (values x #f))))
  (call-with-values (lambda () (enc x)) (lambda (e ctor?) e)))

(define* (emit-program cps #:optional (port (current-output-port)))
  (display "(program\n" port)
  (intmap-fold (lambda (k v _)
                 (write (cons k (encode (unparse-cps v))) port)
                 (newline port))
               cps #f)
  (display ")\n" port))


;;; -O3 seals a declarative module's private definitions: they leave the
;;; module, so `eval', `defined?' or `module-ref' can no longer find them
;;; by name.  rvm compiles programs at -O3 (Guile's `guile FILE' uses -O2),
;;; so a program that names one of these reflective operations is
;;; compiled without sealing, as Guile would run it.
(define %reflective-names
  '(eval primitive-eval local-eval the-environment eval-string compile
    module-ref module-variable module-bound? module-defined? defined?
    module-local-variable module-obarray module-for-each module-map
    module-symbol-binding interaction-environment current-module
    load primitive-load @@))

(define (reflective-file? file)
  (define (mentions? x)
    (cond ((symbol? x) (memq x %reflective-names))
          ((pair? x) (or (mentions? (car x)) (mentions? (cdr x))))
          ((vector? x) (let lp ((i 0))
                         (and (< i (vector-length x))
                              (or (mentions? (vector-ref x i)) (lp (+ i 1))))))
          (else #f)))
  ;; A file the plain reader cannot read is treated as reflective.
  (catch #t
    (lambda ()
      (call-with-input-file file
        (lambda (port)
          (set-port-encoding! port (or (file-encoding port) "UTF-8"))
          (let lp ()
            (let ((x (read port)))
              (cond ((eof-object? x) #f)
                    ((mentions? x) #t)
                    (else (lp))))))))
    (lambda _ #t)))
