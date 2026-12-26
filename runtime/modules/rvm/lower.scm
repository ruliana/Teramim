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
            struct-vtable allocate-struct struct-ref/immediate
            struct-set!/immediate struct-init! struct-ref struct-set!
            string-length string-ref string-set!
            integer->char char->integer
            make-atomic-box atomic-box-ref atomic-box-set! atomic-box-swap!
            atomic-box-compare-and-swap!))

;;; A flonum is an immediate here, not a heap object: `flonum?' (a
;;; primitive for (rnrs arithmetic flonums) since Guile 3.0.12) needs no
;;; `heap-object?' guard in front of it.
(hashq-remove! (@@ (language tree-il cps-primitives) *heap-type-predicates*)
               'flonum?)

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
            (language tree-il letrectify) (language tree-il demux-lambda)
            (language tree-il peval)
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
;;
;; A quoted pair or vector is one object wherever the optimizer copied
;; or folded it to ((cdr '(a b c)) is the tail of that list, not an
;; equal one), and two equal quoted lists are two objects, as in Guile's
;; evaluator: `append-reverse!' on '(1) must not change another '(1).
;; SHARED maps the pairs, vectors and strings that the program's
;; constants reach more than once to an id.  The first reference in the
;; file is written (%%rvm:shared%% ID CAR CDR) or (%%rvm:shared%% ID
;; VECTOR-OR-STRING), the others (%%rvm:shared%% ID), and the loader
;; makes one object per id.  WRITTEN holds the ones written so far:
;; `encode' visits the parts of a constant in the order `write' prints
;; them.  Everything else is written plainly and becomes a fresh object.
(define (encode x shared written)
  ;; Returns the encoding; `ctor?' says it is a `(%%rvm:NAME%% ...)'
  ;; constructor form (as opposed to data that merely starts with such
  ;; a symbol).
  (define (encode x)
    (call-with-values (lambda () (enc x)) (lambda (e ctor?) e)))
  (define (reference x)
    (let ((id (hashq-ref shared x)))
      (and id (hashq-ref written x) (list '%%rvm:shared%% id))))
  (define (enc x)
    (cond
     ((syntax? x)
      (let* ((expression (encode (syntax-expression x)))
             (wrap (encode (syntax-wrap x)))
             (module (encode (syntax-module x)))
             (sourcev (encode (syntax-sourcev x))))
        (values (list '%%rvm:syntax%% expression wrap module sourcev) #t)))
     ((reference x) => (lambda (ref) (values ref #t)))
     ((pair? x)
      (let ((id (hashq-ref shared x)))
        (when id (hashq-set! written x #t))
        (let ((a (encode (car x))))
          (call-with-values (lambda () (enc (cdr x)))
            (lambda (d ctor?)
              (cond
               (id (values (list '%%rvm:shared%% id a d) #t))
               ;; `write' would splice an encoded cdr into the list.
               ;; So it would end a list at #nil with nothing.
               ((or ctor? (eq? d #nil)) (values (list '%%rvm:cons%% a d) #t))
               ((and (eq? a (car x)) (eq? d (cdr x))) (values x #f))
               (else (values (cons a d) #f))))))))
     ((vector? x)
      (let ((id (hashq-ref shared x)))
        (when id (hashq-set! written x #t))
        (let* ((l (vector->list x))
               (e (let lp ((l l))
                    (if (null? l)
                        '()
                        (let ((first (encode (car l))))
                          (cons first (lp (cdr l)))))))
               (v (if (let same? ((e e) (l l))
                        (or (null? e)
                            (and (eq? (car e) (car l)) (same? (cdr e) (cdr l)))))
                      x
                      (list->vector e))))
          (if id
              (values (list '%%rvm:shared%% id v) #t)
              (values v #f)))))
     ((and (string? x) (hashq-ref shared x))
      => (lambda (id)
           (hashq-set! written x #t)
           (values (list '%%rvm:shared%% id x) #t)))
     (else (values x #f))))
  (encode x))

;; CONT with (F CONSTANT) for the constant of the program it holds, if it
;; holds one.  Everything else in a continuation is an annotation of the
;; compiler (names, properties, the module of a top-level reference) that
;; the loader's passes read: it is written plainly, also when it happens
;; to be an object that a constant reaches too.
(define (map-constant f cont)
  (match cont
    (($ $kargs names vars ($ $continue k src ($ $const val)))
     (build-cont ($kargs names vars ($continue k src ($const (f val))))))
    (($ $kargs names vars ($ $continue k src ($ $primcall 'load-const/unlikely param args)))
     (build-cont ($kargs names vars
                   ($continue k src ($primcall 'load-const/unlikely (f param) args)))))
    (($ $kargs names vars ($ $branch kf kt src 'eq-constant? param args))
     (build-cont ($kargs names vars
                   ($branch kf kt src 'eq-constant? (f param) args))))
    (_ cont)))

;; The pairs, vectors and strings reached more than once from the
;; constants of CPS (a hashq table, object -> id).
(define (shared-constants cps)
  (define seen (make-hash-table))
  (define shared (make-hash-table))
  (define next 0)
  (define (visit x)
    ;; A syntax object's parts (wraps, marks, file names) are shared
    ;; among the syntax objects of a macro.
    (when (syntax? x)
      (visit (syntax-expression x))
      (visit (syntax-wrap x))
      (visit (syntax-module x))
      (visit (syntax-sourcev x)))
    (when (or (pair? x) (vector? x) (string? x))
      (cond
       ((hashq-ref seen x)
        (unless (hashq-ref shared x)
          (hashq-set! shared x next)
          (set! next (1+ next))))
       (else
        (hashq-set! seen x #t)
        (cond
         ((pair? x) (visit (car x)) (visit (cdr x)))
         ((vector? x)
          (let lp ((i 0))
            (when (< i (vector-length x))
              (visit (vector-ref x i))
              (lp (1+ i))))))))))
  (intmap-fold (lambda (k cont seed) (map-constant visit cont) #f) cps #f)
  shared)

;; KEEP-ARGUMENTS?: the functions keep their arguments until they return
;; (rvm/src/passes/liveness.rs), for the frames of an error to show.
(define* (emit-program cps #:optional (port (current-output-port)) keep-arguments?)
  (define shared (shared-constants cps))
  (define written (make-hash-table))
  (define none (make-hash-table))
  (display "(program\n" port)
  (when keep-arguments? (display "(keep-arguments)\n" port))
  (intmap-fold (lambda (k v _)
                 (let ((v (map-constant (lambda (x) (encode x shared written)) v)))
                   ;; What `encode' made, it leaves as it is.
                   (write (cons k (encode (unparse-cps v) none none)) port))
                 (newline port))
               cps #f)
  (emit-sources cps port)
  (display ")\n" port))

;; Source locations, which `unparse-cps' drops: one element
;; (sources "FILE" (LABEL LINE COLUMN) ... "FILE" ...), where a location
;; is in the file named last before it.  Debug tables are made of them
;; (rvm/src/code/debug.rs).
(define (emit-sources cps port)
  (define file #f)
  (display "(sources" port)
  (intmap-fold
   ;; (Not `_' for the unused seed: `match' would no longer read `_' as
   ;; its wildcard.)
   (lambda (k cont seed)
     (let ((src (match cont
                  (($ $kfun src) src)
                  (($ $kargs _ _ ($ $continue _ src)) src)
                  (($ $kargs _ _ ($ $branch _ _ src)) src)
                  (($ $kargs _ _ ($ $switch _ _ src)) src)
                  (($ $kargs _ _ ($ $prompt _ _ src)) src)
                  (($ $kargs _ _ ($ $throw src)) src)
                  (_ #f))))
       (call-with-values
           (lambda ()
             (match src
               (#(f line col) (values f line col))
               (((? pair?) . _)
                (values (assq-ref src 'filename) (assq-ref src 'line)
                        (assq-ref src 'column)))
               (_ (values #f #f #f))))
         (lambda (f line col)
           (when (and (exact-integer? line) (exact-integer? col))
             (let ((f (if (string? f) f "")))
               (unless (equal? f file)
                 (set! file f)
                 (write-char #\space port)
                 (write f port)))
             (write-char #\space port)
             (write (list k line col) port))))))
   cps #f)
  (display ")\n" port))


;;; -O3 seals a declarative module's private definitions: they leave the
;;; module, so `eval', `defined?' or `module-ref' can no longer find them
;;; by name.  rvm compiles programs at -O3 (Guile's `guile FILE' uses -O2),
;;; so a program that names one of these reflective operations is
;;; compiled without sealing, as Guile would run it.  (A program that only
;;; quotes a name keeps that definition: see letrectify.scm.)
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
