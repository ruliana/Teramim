;;; export.scm -- compile a Scheme file with stock Guile to lowered CPS
;;; for the Rust VM.  Usage: guile export/export.scm IN.scm > OUT.cps
(use-modules (system base compile)
             (system base language)
             (system base optimize)
             (language cps)
             (language cps intmap)
             (language cps optimize)
             (language cps split-rec)
             (language cps closure-conversion)
             (language cps renumber)
             (ice-9 match))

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

(define (emit-program cps)
  (display "(program\n")
  (intmap-fold (lambda (k v _)
                 (write (cons k (unparse-cps v)))
                 (newline))
               cps #f)
  (display ")\n"))

(define (syntax-definition? form)
  (match form
    (((or 'define-syntax 'define-syntax-rule 'define-macro) . _) #t)
    (_ #f)))

;; All files are compiled as ONE unit, like Guile's compile-file does for a
;; single file.  At -O3 Guile treats top-level definitions in the unit as
;; declarative: it may inline them or drop unused ones, so compiling form
;; by form would lose definitions that a later form uses.
;;
;; Macro definitions are compiled first, one at a time, for their
;; expansion-time effect only; they are not emitted (no run-time expander).
(define (main files level)
  ;; Not declarative: the runtime looks prelude definitions up by name
  ;; (raise-exception, %continuation-apply), so -O3 must not drop or
  ;; inline them away.
  (user-modules-declarative? #f)
  (let ((opts (opts-for-level level))
        (env (make-fresh-user-module))
        (forms '()))
    (for-each
     (lambda (file)
       (let ((port (open-input-file file)))
         (let lp ()
           (let ((form (read port)))
             (unless (eof-object? form)
               (if (syntax-definition? form)
                   (compile form #:from 'scheme #:to 'cps #:env env
                            #:optimization-level level)
                   (set! forms (cons form forms)))
               (lp))))))
     files)
    (emit-program
     (lower (compile `(begin ,@(reverse forms) (if #f #f))
                     #:from 'scheme #:to 'cps #:env env
                     #:optimization-level level)
            opts))))

(define level
  (let ((v (getenv "RVM_OPT_LEVEL")))
    (if v (string->number v) 2)))

(match (command-line)
  ((_ . files) (main files level)))
