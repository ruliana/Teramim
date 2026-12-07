;;; export.scm -- compile a Scheme file with stock Guile to lowered CPS
;;; for the Rust VM.  Usage: guile export/export.scm [--env "guile"] IN.scm > OUT.cps
(use-modules (system base compile)
             (system base language)
             (system base optimize)
             (language cps)
             (language cps intmap)
             (language cps optimize)
             (language cps split-rec)
             (language cps closure-conversion)
             (language cps renumber)
             (ice-9 match)
             ((system syntax internal) #:select (syntax? syntax-expression
                                                syntax-wrap syntax-module
                                                syntax-sourcev)))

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
  (cond
   ((syntax? x)
    (list '%%rvm:syntax%%
          (encode (syntax-expression x)) (encode (syntax-wrap x))
          (encode (syntax-module x)) (encode (syntax-sourcev x))))
   ((pair? x)
    (let ((a (encode (car x))) (d (encode (cdr x))))
      (if (and (eq? a (car x)) (eq? d (cdr x))) x (cons a d))))
   ((vector? x)
    (let* ((l (vector->list x)) (e (map encode l)))
      (if (equal? e l) x (list->vector e))))
   (else x)))

(define (emit-program cps)
  (display "(program\n")
  (intmap-fold (lambda (k v _)
                 (write (cons k (encode (unparse-cps v))))
                 (newline))
               cps #f)
  (display ")\n"))

(define level
  (let ((v (getenv "RVM_OPT_LEVEL")))
    (if v (string->number v) 3)))

;; FILE is compiled the way `compile-file' compiles it: forms are read and
;; expanded one at a time, so `define-module', `eval-when' and macro
;; definitions take effect for the forms after them; then the forms are
;; joined into ONE compilation unit.  Macro definitions are emitted too:
;; they bind syntax transformers in their module at run time, as in Guile.
;;
;; ENV is the module the file starts in: (guile-user) for scripts (like
;; `guile FILE'), (guile) for files that boot-9.scm loads with
;; `primitive-load-path'.  The module the code runs in is decided at run
;; time (`current-module'); ENV only decides which macros the expander
;; sees.
(define (export-file file env-name)
  ;; User programs are declarative, as `guile FILE' and compile-file
  ;; compile them (top-level definitions may be inlined and called
  ;; directly).  Not the kernel and boot files: the VM looks their
  ;; definitions up by name, so -O3 must not drop or inline them away.
  (user-modules-declarative? (equal? env-name '(guile-user)))
  (let* ((env (if (equal? env-name '(guile-user))
                  (make-fresh-user-module)
                  (resolve-module env-name)))
         (cps (call-with-input-file file
                (lambda (port)
                  ;; As compile-file: a coding: comment, else UTF-8.
                  (set-port-encoding! port (or (file-encoding port) "UTF-8"))
                  (read-and-compile port #:from 'scheme #:to 'cps #:env env
                                    #:optimization-level level)))))
    (emit-program (lower cps (opts-for-level level)))))

;; The output is UTF-8 whatever the locale (symbols cannot be escaped).
(set-port-encoding! (current-output-port) "UTF-8")

;; rvm's own modules (runtime/modules) come first, as they do at run
;; time: code must be compiled against the interface it will run with.
;; (Guile's (ice-9 futures) exports `future?' as an inlinable record
;; predicate; compiled against it, `future?' tested for Guile's record
;; type and was #f for every rvm future.) The modules load in stock Guile
;; for their interface only; they guard what needs rvm's primitives.
(let* ((home (dirname (dirname (car (command-line)))))
       (mods (string-append home "/runtime/modules")))
  (set! %load-path (cons mods %load-path))
  ;; Modules of ours that replace one of Guile's: Guile would still pick
  ;; its own compiled file, so load ours from source now.
  (for-each (lambda (f)
              (let ((path (string-append mods "/" f)))
                (when (file-exists? path)
                  (save-module-excursion (lambda () (primitive-load path))))))
            '("ice-9/futures.scm")))

(match (command-line)
  ((_ "--env" env file)
   (export-file file (map string->symbol (string-split env #\space))))
  ((_ file)
   (export-file file '(guile-user))))
