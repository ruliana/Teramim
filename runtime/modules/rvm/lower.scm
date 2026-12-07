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
(eval
 '(define-primitive-effects
    ((car p)                        (&read-field &pair 0)      &type-check)
    ((cdr p)                        (&read-field &pair 1)      &type-check)
    ((set-car! p x)                 (&write-field &pair 0)     &type-check)
    ((set-cdr! p x)                 (&write-field &pair 1)     &type-check)
    ((cons a b)                     (&allocate &pair))
    ((box v)                        (&allocate &box))
    ((%box-ref b)                   (&read-object &box)        &type-check)
    ((%box-set! b v)                (&write-object &box)       &type-check)
    ((box-ref b)                    (&read-object &box)        &type-check)
    ((box-set! b v)                 (&write-object &box)       &type-check)
    ((vector-length v)              &type-check)
    ((vector-ref v i)               (&read-object &vector)     &type-check)
    ((vector-ref/immediate v)       (&read-object &vector)     &type-check)
    ((vector-set! v i x)            (&write-object &vector)    &type-check)
    ((vector-set!/immediate v x)    (&write-object &vector)    &type-check)
    ((vector-init! v x)             (&write-object &vector))
    ((allocate-vector)              (&allocate &vector))
    ((make-vector n x)              (&allocate &vector)        &type-check)
    ((make-vector/immediate x)      (&allocate &vector))
    ((struct-vtable s)              &type-check)
    ((struct-ref s i)               (&read-object &struct)     &type-check)
    ((struct-ref/immediate s)       (&read-object &struct)     &type-check)
    ((struct-set! s i x)            (&write-object &struct)    &type-check)
    ((struct-set!/immediate s x)    (&write-object &struct)    &type-check)
    ((string-length s)              &type-check)
    ((string-ref s i)               (&read-object &string)     &type-check)
    ((string-set! s i c)            (&write-object &string)    &type-check)
    ((integer->char i)              &type-check)
    ((char->integer c)              &type-check))
 (resolve-module '(language cps effects-analysis)))

;;; Type inference for the same primcalls.  Guile infers index and size
;;; types from the lowered forms (the u64 range checks around scm-ref);
;;; without these, a loop counter used as a vector index stays a generic
;;; number and specialize-numbers cannot unbox arithmetic on it (mbrot:
;;; (inexact x) after (vector-ref m x) stayed a generic `mul').
(eval
 '(begin
    ;; (target-max-size-t/scm) is a fraction in 3.0.9 ((2^48-1)/8); an
    ;; index or length range must stay integral (ash on it throws).
    (define (scm-size-max) (floor (target-max-size-t/scm)))
    (define-syntax-rule (&size-max x) (min (&max x) (scm-size-max)))
    (define-syntax-rule (&index-max v) (1- (&size-max v)))
    (define-type-inferrer (vector-ref v idx result)
      (restrict! v &vector (1+ (&min/0 idx)) (scm-size-max))
      (restrict! idx &fixnum 0 (&index-max v))
      (define! result &all-types -inf.0 +inf.0))
    (define-type-inferrer (vector-set! v idx val)
      (restrict! v &mutable-vector (1+ (&min/0 idx)) (scm-size-max))
      (restrict! idx &fixnum 0 (&index-max v)))
    (define-type-inferrer (vector-length v result)
      (restrict! v &vector 0 (scm-size-max))
      (define! result &fixnum (&min/0 v) (&size-max v)))
    (define-type-inferrer (make-vector n init result)
      (restrict! n &fixnum 0 (scm-size-max))
      (define! result &mutable-vector (&min/0 n) (&size-max n)))
    (define-type-inferrer (string-ref s idx result)
      (restrict! s &string (1+ (&min/0 idx)) (scm-size-max))
      (restrict! idx &fixnum 0 (&index-max s))
      (define! result &char 0 #x10ffff))
    (define-type-inferrer (string-set! s idx c)
      (restrict! s &string (1+ (&min/0 idx)) (scm-size-max))
      (restrict! idx &fixnum 0 (&index-max s))
      (restrict! c &char 0 #x10ffff))
    (define-type-inferrer (string-length s result)
      (restrict! s &string 0 (scm-size-max))
      (define! result &fixnum (&min/0 s) (&size-max s)))
    (define-type-inferrer (car p result)
      (restrict! p &pair -inf.0 +inf.0)
      (define! result &all-types -inf.0 +inf.0))
    (define-type-inferrer (cdr p result)
      (restrict! p &pair -inf.0 +inf.0)
      (define! result &all-types -inf.0 +inf.0)))
 (resolve-module '(language cps types)))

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
