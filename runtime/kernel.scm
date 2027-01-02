;;; kernel.scm -- the parts of Guile's C runtime (libguile) that call
;;; Scheme procedures, written in Scheme.
;;;
;;; A Rust primitive never calls back into Scheme (docs/architecture.md,
;;; section 3), so whatever libguile does with scm_call_* lives here:
;;; module lookup (binders, duplicate handlers), loading, hooks, hash table
;;; iteration, printing of structs with printers, and the control
;;; operators.  This file is loaded into the root module before
;;; boot-9.scm, and is compiled with the (guile) module as its starting
;;; environment.  Names starting with %rvm- are the VM's own; the others
;;; are Guile's names for the C procedures they replace.

;;; ------------------------------------------------------------------
;;; Module system (libguile/modules.c).  Module records are defined in
;;; boot-9.scm; the field indices are libguile's (modules.h).

(define (%module-obarray m) (struct-ref m 0))
(define (%module-uses m) (struct-ref m 1))
(define (%module-binder m) (struct-ref m 2))
(define (%module-duplicates-handlers m) (struct-ref m 7))
(define (%module-import-obarray m) (struct-ref m 8))

(define (%root-module)
  ;; scm_the_root_module: #f until the module system has booted.
  (and (%module-system-booted?)
       (let ((v (hashq-ref (%get-pre-modules-obarray) 'the-root-module)))
         (and v (variable-bound? v) (variable-ref v)))))

(define (%resolve-duplicate-binding module sym iface1 var1 iface2 var2)
  (if (eq? var1 var2)
      var1
      (let* ((val (lambda (v) (if (variable-bound? v) (variable-ref v) #f)))
             (args (list module sym iface1 (val var1) iface2 (val var2)))
             (ivar (hashq-ref (%module-import-obarray module) sym #f))
             (handlers (or (%module-duplicates-handlers module)
                           ((variable-ref
                             (hashq-ref (%get-pre-modules-obarray)
                                        'default-duplicate-binding-procedures))))))
        (let lp ((hs handlers))
          (if (pair? hs)
              (or (apply (car hs)
                         (append args (list ivar (and ivar (val ivar)))))
                  (lp (cdr hs)))
              #f)))))

(define (%module-imported-variable module sym)
  (let ((imports (%module-import-obarray module)))
    (or (hashq-ref imports sym #f)
        (let lp ((uses (%module-uses module)) (found-var #f) (found-iface #f))
          (if (pair? uses)
              (let* ((iface (car uses))
                     (var (module-variable iface sym)))
                (cond
                 ((not var) (lp (cdr uses) found-var found-iface))
                 (found-var
                  (let ((r (%resolve-duplicate-binding module sym found-iface
                                                       found-var iface var)))
                    (lp (cdr uses) r (if (eq? r var) iface found-iface))))
                 (else (lp (cdr uses) var iface))))
              (and found-var
                   (begin
                     (hashq-set! imports sym found-var)
                     found-var)))))))

(define (module-variable module sym)
  (if (not module)
      (hashq-ref (%get-pre-modules-obarray) sym #f)
      (or (hashq-ref (%module-obarray module) sym #f)
          (%module-imported-variable module sym)
          (let ((binder (%module-binder module)))
            (and binder (binder module sym #f))))))

(define (module-local-variable module sym)
  (if (not module)
      (hashq-ref (%get-pre-modules-obarray) sym #f)
      (or (hashq-ref (%module-obarray module) sym #f)
          (let ((binder (%module-binder module)))
            (and binder
                 (not (%module-imported-variable module sym))
                 (binder module sym #f))))))

(define (module-import-interface module sym)
  (let ((var (module-variable module sym)))
    (and var
         (if (eq? (hashq-ref (%module-obarray module) sym #f) var)
             module
             (let lp ((uses (%module-uses module)))
               (and (pair? uses)
                    (if (eq? (module-variable (car uses) sym) var)
                        (car uses)
                        (lp (cdr uses)))))))))

(define (module-reverse-lookup module variable)
  (if (and module (not (module? module)))
      (scm-error 'wrong-type-arg "module-reverse-lookup"
                 "Wrong type argument in position ~A (expecting ~A): ~S"
                 (list 1 "module" module) (list module)))
  (if (not (variable? variable))
      (scm-error 'wrong-type-arg "module-reverse-lookup"
                 "Wrong type argument in position ~A (expecting ~A): ~S"
                 (list 2 "variable" variable) (list variable)))
  (let ((obarray (if module (%module-obarray module) (%get-pre-modules-obarray))))
    (or (%hash-reverse-lookup obarray variable)
        (and module
             (let lp ((uses (%module-uses module)))
               (and (pair? uses)
                    (or (module-reverse-lookup (car uses) variable)
                        (lp (cdr uses)))))))))

(define (module-transformer module)
  (if (not module)
      (let ((v (hashq-ref (%get-pre-modules-obarray) 'macroexpand #f)))
        (if v
            (variable-ref v)
            (error "no module, and `macroexpand' unbound")))
      (struct-ref module 4)))

;; scm_module_ensure_local_variable
(define (%module-ensure-local-variable module sym)
  (if (%module-system-booted?)
      ((variable-ref (hashq-ref (%get-pre-modules-obarray) 'module-make-local-var!))
       module sym)
      (let ((h (hashq-create-handle! (%get-pre-modules-obarray) sym #f)))
        (or (cdr h)
            (let ((var (make-undefined-variable)))
              (set-cdr! h var)
              var)))))

(define (%define-in-current-module! sym value)
  (let ((var (%module-ensure-local-variable (current-module) sym)))
    (variable-set! var value)
    var))
;; Guile's compiler turns calls to `define!' into its own primcall, so
;; kernel code calls the procedure above instead.
(define define! %define-in-current-module!)

(define (%unbound-variable name)
  (scm-error 'unbound-variable #f "Unbound variable: ~S" (list name) #f))

;; Targets of passes/toplevel.rs: one call per reference site, cached.
(define (%rvm-module-variable module name)
  (module-variable (or module (%root-module)) name))

(define (%rvm-lookup module name bound?)
  (let ((var (%rvm-module-variable module name)))

    (if (not (variable? var))
        (%unbound-variable name))
    (if (and bound? (not (variable-bound? var)))
        (%unbound-variable name))
    var))

(define (%rvm-toplevel-box module name bound?)
  (%rvm-lookup module name bound?))

(define (%rvm-resolve-module name public?)
  (if (not (%module-system-booted?))
      #f
      (let* ((resolve (variable-ref (hashq-ref (%get-pre-modules-obarray) 'resolve-module)))
             (mod (resolve name #:ensure #f)))
        (if (not mod)
            (scm-error 'misc-error #f "Module named ~s does not exist"
                       (list name) #f))
        (if public?
            (let ((iface (struct-ref mod 14)))
              (if (not iface)
                  (scm-error 'misc-error #f
                             "Module named ~s has no public interface"
                             (list name) #f))
              iface)
            mod))))

(define (%rvm-module-box module-name name public? bound?)
  (%rvm-lookup (%rvm-resolve-module module-name public?) name bound?))

(define (%rvm-define! module sym)
  (%name-variable! (%module-ensure-local-variable module sym) sym))

(define (interaction-environment) (current-module))


;;; ------------------------------------------------------------------
;;; Loading (libguile/load.c).

;; Files are compiled ahead by the exporter, which expands them in a
;; fixed module: "guile" (the root) or "guile-user".  Guile expands a
;; loaded file in the current module, so a file loaded from any other
;; module, unless it starts by naming its own module, is read and
;; evaluated form by form, as Guile's primitive-load does (M6).
;; So is a file without a compiled form, in a bundle, which has no
;; compiler, and in the compiler, which does not start another one.
(define %c-read read)
(define (%rvm-load-env path default)
  (let* ((m (current-module))
         (env (cond
               ((or (not m) (not (%module-system-booted?))) default)
               ((eq? m (%root-module)) "guile")
               ((equal? (module-name m) '(guile-user)) (%rvm-user-env m))
               ((%rvm-module-file? path) default)
               (else #f))))
    ;; (boot-9 loads files before it installs the reader.)
    (if (and env (not (eq? read %c-read))
             (%rvm-no-code? path env (eq? %vm-engine 'debug)))
        #f
        env)))

;; The exporter expands a file loaded from (guile-user) in a fresh user
;; module with the same imports: "guile-user ((srfi srfi-1) ...)".  What
;; a name cannot say (an interface with a selection or a renamer, a
;; macro defined in the module itself, or in a module that no file holds)
;; leaves the file to the evaluator.
(define (%rvm-user-env m)
  ;; What (guile-user) starts with: the imports of a fresh user module,
  ;; and the autoload of `compile' and `compile-file' that boot-9 gives
  ;; it (procedures: nothing an expansion depends on).
  (define fresh (module-uses (make-fresh-user-module)))
  (define (default? u)
    (or (and (eq? (module-kind u) 'autoload)
             (equal? (module-name u) '(system base compile)))
        (let lp ((f fresh))
          (and (pair? f)
               (or (and (equal? (module-name u) (module-name (car f)))
                        (eq? (module-kind u) (module-kind (car f))))
                   (lp (cdr f)))))))
  (define (named-interface u)
    (let* ((name (module-name u))
           (mod (resolve-module name #f #:ensure #f)))
      (and mod (eq? u (module-public-interface mod)) name)))
  ;; The exporter is another process: it finds a module by its file.
  ;; `(value-history)' of the REPL has none, nor has a module typed at the
  ;; prompt or defined in the program's own file.
  (define (in-load-path? u)
    (let* ((mod (resolve-module (module-name u) #f #:ensure #f))
           (file (and mod (module-filename mod))))
      (and (string? file) (not (absolute-file-name? file)) (%search-load-path file))))
  (define (any-binding? pred u)
    (hash-fold (lambda (sym var found) (or found (pred sym var))) #f (module-obarray u)))
  (define (macro-binding? sym var)
    (and (variable-bound? var) (macro? (variable-ref var))))
  ;; Variables with names of their own: the expansion of a file is the same
  ;; without them, and the names are looked up when the file runs.
  (define (only-new-variables? u)
    (and (null? (module-uses u))
         (not (any-binding? (lambda (sym var)
                              (or (macro-binding? sym var)
                                  (module-variable (%root-module) sym)))
                            u))))
  (let lp ((uses (module-uses m)) (names '()))
    (cond
     ((pair? uses)
      (let ((u (car uses)))
        (cond
         ((default? u) (lp (cdr uses) names))
         ((and (in-load-path? u) (named-interface u))
          => (lambda (name) (lp (cdr uses) (cons name names))))
         ((only-new-variables? u) (lp (cdr uses) names))
         (else #f))))
     ((any-binding? macro-binding? m) #f)
     ;; (The list, empty too, says that the file is loaded: the loader
     ;; may use any of its definitions.)
     (else (string-append "guile-user " (object->string (reverse names)))))))

;; (Kernel code cannot use `@': its module references go to the root.)
;; A file that did not compile (export.scm, `evaluated-text') gives Guile's
;; warning, with MESSAGE, once the form that ends at POSITION ran: the error
;; of a form that cannot run either is the program's, and enough.
(define* (%rvm-eval-file path #:optional position message)
  (define (ports name) (module-ref (resolve-interface '(ice-9 ports)) name))
  (define ftell (ports 'ftell))
  (define (warn)
    (let ((port ((ports 'current-warning-port))))
      (display (string-append ";;; WARNING: compilation of " path " failed:\n") port)
      (for-each (lambda (line) (display (string-append ";;; " line "\n") port))
                (string-split (string-trim-right message) #\newline))))
  ((ports 'call-with-input-file) path
    (lambda (port)
      (set-port-encoding! port (or (file-encoding port) "UTF-8"))
      (with-fluids (((%load-port-fluid) port))
        (let lp ((result (if #f #f)) (position (and %rvm-auto-compile? position)))
          (if (and position (>= (ftell port) position))
              (begin (warn) (lp result #f))
              (let ((x (read port)))
                (if (eof-object? x)
                    result
                    (lp (primitive-eval x) position)))))))))

;; The thunk of the file compiled.
;; With the debug engine, which Guile's command line picks for a REPL and
;; for `--debug', the program's own files compile to code that can be
;; changed and inspected while it runs ("live", export.scm).
(define %vm-engine 'regular)
(define (%compile-file path env)
  (let ((r (%rvm-compile-file path env (eq? %vm-engine 'debug))))
    (%file-compiled path)
    r))
;; What the batch debugger ((teramim batch)) does with a file whose code is
;; there and has not run yet, and with a frame at a breakpoint.
(define (%file-compiled path) #f)
(define (%at-stop frame) #f)
(define (%batch-debugger! compiled stop)
  (set! %file-compiled compiled)
  (set! %at-stop stop))
;; The files of the program that this process loaded for a REPL, as
;; ((PATH SECONDS NANOSECONDS) . MODULE), newest first, until the REPL
;; takes them to follow their changes ((teramim definitions)).
(define %live-files '())
(define (%note-live-file! path)
  (if (eq? %vm-engine 'debug)
      (let ((file (%rvm-live-file path)))
        (if file
            (set! %live-files (cons (cons file (current-module)) %live-files))))))
(define (%take-live-files!)
  (let ((files %live-files))
    (set! %live-files '())
    files))
;; What the tools that need code raise for a file that does not compile,
;; written as `(KEY . ARGS)' (load.rs, `or_compile_error').
(define (%rvm-raise-written s)
  (apply throw (read (open-input-string s))))

;; Whether `load' compiles the file (`tera --no-auto-compile' and
;; GUILE_AUTO_COMPILE=0 turn it off: the evaluator runs it, as in Guile).
;; Modules found on the load path are compiled either way.
(define %rvm-auto-compile? #t)
(define (%rvm-auto-compile! on?) (set! %rvm-auto-compile? on?))

(define (primitive-load path)
  (let ((hook (and (defined? '%load-hook) %load-hook)))
    (if hook (hook path)))
  (%note-live-file! path)
  ;; Guile's compiler resolves the names of a file that defines more
  ;; than one module in the wrong one (docs/guile-bugs.md, G20).
  (let ((env (and %rvm-auto-compile?
                  (%rvm-one-module-file? path)
                  (%rvm-load-env path "guile-user"))))
    (if env
        ((%compile-file path env))
        (%rvm-eval-file path))))

;; For `%pure?', what boot-9 does with a handler: the handler runs in the
;; call that installed it, on something unknown. Nobody else sees the fluid
;; and the prompt that lead there. (`raise-exception' itself, like an error
;; in a primitive, counts as no effect.)
(define (%stand-in-handlers!)
  (define (stand-in! name model)
    (%stand-in! (variable-ref (hashq-ref (%get-pre-modules-obarray) name)) model))
  (stand-in! 'with-exception-handler
             (lambda (handler thunk . options)
               (if (car handler) (handler (car handler)) (thunk))))
  (stand-in! 'with-throw-handler
             (lambda (key thunk handler)
               (if (car key) (apply handler (car key) (car key)))
               (thunk)))
  (stand-in! 'catch
             (lambda* (key thunk handler #:optional pre-unwind)
               (if (and pre-unwind (car key)) (apply pre-unwind (car key) (car key)))
               (if (car key) (apply handler (car key) (car key)) (thunk)))))

;; What the runtime changes or adds in Guile's own modules, each part a
;; registration of its own: `(%on-load NAME PROC)' calls PROC with the
;; module that file NAME defines, each time the file has been loaded.
(define %loaded-hooks '())
(define (%on-load name proc)
  (set! %loaded-hooks (acons name proc %loaded-hooks)))
(define (%file-module name)
  (map string->symbol (string-split name #\/)))
(define (%after-load name)
  (for-each (lambda (hook)
              (if (string=? (car hook) name)
                  ((cdr hook) (resolve-module (%file-module name)))))
            %loaded-hooks))
;; Runs THUNK once the module in file NAME is there: now, or when it
;; loads. For a module that has something to tell the compiler or the REPL,
;; which are large: a program that uses neither does not load them.
(define (%when-loaded name thunk)
  (if (resolve-module (%file-module name) #f #:ensure #f)
      (thunk)
      (%on-load name (lambda (module) (thunk)))))
;; Names the current module binds that Guile's compiler treats as its own
;; primitives (its add-interesting-primitive!).
(define (%compiler-primitives . names)
  (let ((module (current-module)))
    (%when-loaded "language/tree-il/primitives"
      (lambda ()
        (let ((add! (module-ref (resolve-module '(language tree-il primitives))
                                '%add-interesting-primitive!)))
          (for-each (lambda (name) (add! name module)) names))))))

;; Guile's compiler on rvm (M6), with the first use of its language: a
;; program that only imports (system base compile) never makes one.
(%on-load "language/tree-il/spec"
  (lambda (m) (resolve-interface '(rvm compile))))

;; What `%pure?' cannot see for itself: these write to nothing but objects
;; of their own.  (On a bad format string, `format' prints a report to the
;; error port before it raises: that is part of the error.)
(%on-load "ice-9/format"
  (lambda (m) (%stand-in! (module-ref m 'format) simple-format)))
(%on-load "srfi/srfi-1"
  (lambda (m)
    (%stand-in! (module-ref m 'delete-duplicates)
                (lambda* (l #:optional (= equal?)) (= (car l) (car l)) (last-pair l)))
    (%stand-in! (module-ref m 'remove)
                (lambda (pred l) (pred (list-ref l 0)) (last-pair l)))
    (%stand-in! (module-ref m 'append-reverse!)
                (lambda (l tail) (reverse! l) tail))))
;; These fill a vlist of their own. (`vhash-cons' on another's vlist writes
;; to the block they share.)
(%on-load "ice-9/vlist"
  (lambda (m)
    (%stand-in! (module-ref m 'list->vlist) (lambda (l) (vector l)))
    (%stand-in! (module-ref m 'vlist-reverse) (lambda (v) (vector v)))
    (%stand-in! (module-ref m 'vlist-map) (lambda (f v) (vector (f (struct-ref v 0)))))
    (%stand-in! (module-ref m 'alist->vhash)
                (lambda* (l #:optional (hash hash)) (hash (car l) (length l)) (vector l)))))

;; (system xref) reads who calls whom out of instructions: the ones that
;; name a variable, here from `%function-references', in Guile's form.
(%on-load "system/vm/disassembler"
  (lambda (m)
    (module-set! m 'fold-program-code
      (lambda (proc seed program . options)
        (let lp ((refs (%function-references (%procedure-function program)))
                 (seed seed))
          (if (null? refs)
              seed
              (let ((ref (car refs)))
                (lp (cdr refs)
                    (proc (cond
                           ((variable? ref)
                            (list 'toplevel-box #f ref #f #f #t))
                           ((= (vector-length ref) 2)
                            (list 'toplevel-box #f #f (vector-ref ref 0)
                                  (vector-ref ref 1) #t))
                           (else
                            (list 'module-box #f #f (vector-ref ref 2)
                                  (vector-ref ref 0) (vector-ref ref 1) #t)))
                          seed)))))))))

;; G4: Guile's compiler folds a literal message of `error' into the
;; format string, so the throw arguments differ from the evaluator's.
;; With a literal message the call is left alone, to boot-9's `error'.
(%on-load "language/tree-il/primitives"
  (lambda (m)
    (let* ((table (module-ref m '*primitive-expand-table*))
           (tree-il (resolve-interface '(language tree-il)))
           (const? (module-ref tree-il 'const?))
           (const-exp (module-ref tree-il 'const-exp))
           (make-const (module-ref tree-il 'make-const))
           (make-seq (module-ref tree-il 'make-seq))
           (make-call (module-ref tree-il 'make-call))
           (make-module-ref (module-ref tree-il 'make-module-ref))
           (expand (hashq-ref table 'error)))
      (hashq-set! table 'error
        (lambda (src . args)
          (cond
           ;; Not a tail call in a program at a REPL: the frame stays, to
           ;; look at and to restart.
           ((eq? %vm-engine 'debug)
            (make-seq src
                      (make-call src (make-module-ref src '(guile) 'error #f) args)
                      (make-const src #f)))
           ((and (pair? args) (const? (car args)) (string? (const-exp (car args))))
            #f)
           (else (apply expand src args))))))))

;; G13: Guile's `join-thread' returns when the thunk's values are stored,
;; which is before the thread has exited.  Wait for the exit.
(%on-load "ice-9/threads"
  (lambda (m)
    (let* ((v (module-local-variable m 'join-thread))
           (join (variable-ref v))
           (data (module-ref m 'thread-join-data))
           (results (module-ref m '%thread-results))
           (thread-exited? (module-ref m 'thread-exited?))
           (yield (module-ref m 'yield)))
      (variable-set!
       v (lambda (thread . rest)
           (call-with-values (lambda () (apply join thread rest))
             (lambda vals
               (if (results (car (data thread)))
                   (let lp ()
                     (if (not (thread-exited? thread))
                         (begin (yield) (lp)))))
               (apply values vals))))))))

(%on-load "srfi/srfi-1"
  (lambda (m)
    (if %autopar?
        (let ((v (module-local-variable m 'map)))
          (variable-set! v (%map/auto (variable-ref v)))
          (set! %srfi-1-fold (module-ref m 'fold))))))

(define* (primitive-load-path name #:optional (exception-on-not-found #t))
  (let ((path (%search-load-path name)))
    (cond
     (path
      (let ((hook (and (defined? '%load-hook) %load-hook)))
        (if hook (hook path)))
      (%note-live-file! path)
      (if (getenv "RVM_TRACE_LOAD")
          (begin (%write-error "[load] ") (%write-error path) (%write-error "\n")))
      (let* ((t0 (get-internal-real-time))
             (env (%rvm-load-env path "guile"))
             (th (if env (%compile-file path env) #f))
             (t1 (get-internal-real-time))
             (r (if env (th) (%rvm-eval-file path))))
        (%after-load name)
        (if (getenv "RVM_TRACE_LOAD")
            (begin (%write-error "[loadtime] ") (%write-error name) (%write-error " ")
                   (%write-error (number->string (- t1 t0))) (%write-error " ")
                   (%write-error (number->string (- (get-internal-real-time) t1))) (%write-error "\n")))
        r))
     ((procedure? exception-on-not-found) (exception-on-not-found))
     (exception-on-not-found
      (scm-error 'system-error "primitive-load-path"
                 "Unable to find file ~S in load path" (list name) #f))
     (else #f))))

(define (defined? sym . env)
  (let ((v (module-variable (if (pair? env) (car env) (current-module)) sym)))
    (and v (variable-bound? v))))

;; C extensions: the primitives of an init function are defined in the
;; current module, as scm_c_define does.
;; Extensions written in Scheme (registered below) come first.
(define %scheme-extensions (make-hash-table))
(define (%register-extension! init bindings)
  (hash-set! %scheme-extensions init bindings))
;; The bindings of init function INIT if this VM implements the
;; extension, else #f.
(define (%native-extension init)
  (or (hash-ref %scheme-extensions init)
      (catch #t (lambda () (%extension-bindings init)) (lambda args #f))))
(define (load-extension lib init)
  (for-each (lambda (p) (%define-in-current-module! (car p) (cdr p)))
            (or (%native-extension init)
                (%extension-bindings init))))


;;; ------------------------------------------------------------------
;;; Control (M2.2).  The VM's control primitives only move stack words and
;;; dynamic-stack entries; everything that calls Scheme (winders,
;;; unwinders, handlers) is here.

;; A resumed capture point runs on the reinstated stack: enter the
;; continuation's dynamic-stack entries again, each after its winder (a
;; winder that throws is inside the entries entered before it).
(define (%finish-resume r)
  (let* ((k (%resumed-continuation r)) (n (%cont-entries k)))
    (let lp ((i (%resumed-start r)))
      (if (< i n)
          (begin
            (let ((w (%cont-winder k i)))
              (if w
                  (begin
                    ((@@ primitive wind) #f #f)
                    (w)
                    ((@@ primitive unwind)))))
            (%cont-push! r i)
            (lp (+ i 1)))))
    (apply values (%resumed-values r))))

;; Pop dynamic-stack entries down to DEPTH, running unwinders, each in the
;; guard that `%dynstack-pop!' leaves in the place of its entry.
(define (%unwind-to-depth depth)
  (let lp ()
    (if (> (%dynstack-depth) depth)
        (let ((u (%dynstack-pop!)))
          (if u (u))
          (lp)))))

(define (%rvm-abort* tag args)
  (let ((idx (%prompt-index tag)))
    (if (not idx)
        (if (%fiber-outer-prompt? tag)
            ;; The prompt encloses the running fiber: leave the fiber
            ;; for good (its unwinders run) and abort there.
            (begin
              (%unwind-to-depth 0)
              (%fiber-leave tag args))
            (scm-error 'misc-error "abort-to-prompt" "Abort to unknown prompt"
                       '() #f)))
    (let ((k (if (%prompt-escape? idx) #f (%capture-delimited idx))))
      (if (%resumed? k)
          (%finish-resume k)
          (begin
            (%unwind-to-depth (+ idx 1))
            (apply %abort idx k args))))))

(define (%rvm-abort-to-prompt tag . args)
  (%rvm-abort* tag args))
;; Guile treats a call to abort-to-prompt* as the abort-to-prompt
;; primcall, which lowers to %rvm-abort-to-prompt: keep the name an alias.
(define abort-to-prompt* %rvm-abort*)
(define abort-to-prompt %rvm-abort-to-prompt)

(define (%rvm-call/cc f)
  (let ((k (%capture-full)))
    (if (%resumed? k)
        (%finish-resume k)
        (f k))))
(define call-with-current-continuation %rvm-call/cc)
(define call/cc %rvm-call/cc)

(define (%rvm-call-with-values producer consumer)
  ((@ (guile) call-with-values) producer
   (lambda args (apply consumer args))))
(define call-with-values %rvm-call-with-values)

;; Applying a continuation object.  Full continuations unwind to the
;; common dynamic-stack prefix first.
(define (%continuation-apply k . vals)
  (let ((common (%cont-common k)))
    (if common (%unwind-to-depth common))
    (%resume k (%make-resumed vals k (or common 0)))))

;; Calls THUNK in the place of FRAME, a frame of a stack that make-stack
;; copied: what THUNK returns goes to the frame's caller, and so on up to
;; the prompt with TAG, and then to the caller of `%call-in-frame'.  Can be
;; done any number of times, on any thread.
(define (%call-in-frame frame tag thunk)
  (let ((here (%capture-full)))
    (if (%resumed? here)
        ((%finish-resume here))
        (%continuation-apply
         (or (%frame-continuation (struct-ref frame 0) (struct-ref frame 1) tag here)
             (scm-error 'misc-error #f "the frame is not in an evaluation that can continue" '() #f))
         thunk))))

;; IN and OUT run inside an entry with no winders, a guard: an async that
;; is due waits until it is popped, or could throw between what IN did (a
;; mutex locked) and the entry that undoes it, or before OUT undid it.  In
;; a wait (`lock-mutex') asyncs run in guards too.  (peval.scm has the same
;; for calls it inlines.)
(define (dynamic-wind in thunk out)
  ((@@ primitive wind) #f #f)
  (in)
  ((@@ primitive unwind))
  ((@@ primitive wind) in out)
  (call-with-values thunk
    (lambda vals
      ((@@ primitive unwind))
      ((@@ primitive wind) #f #f)
      (out)
      ((@@ primitive unwind))
      (apply values vals))))

;; boot-9's own definition takes the name; `%after-boot' gives it back.
(define %dynamic-wind dynamic-wind)

;;; ------------------------------------------------------------------
;;; Exceptions before boot-9 (libguile/exceptions.c, throw.c).  boot-9
;;; takes %exception-handler, %exception-epoch and
;;; %init-exceptions! from the root module and defines throw,
;;; raise-exception and with-exception-handler.

(define %exception-handler (make-thread-local-fluid #f))
(define %exception-epoch (make-fluid 1))
(define (%init-exceptions! compound with-kind-and-args quit)
  (%set-exception-types! compound with-kind-and-args quit))
(define with-exception-handler #f)

;;; psyntax's empty wrap (libguile/syntax.c): one pair, compared with eq?.
(define syntax-empty-wrap (cons '() '()))

(define (%pre-boot-error what obj)
  (%write-error (string-append "Pre-boot " what ": "))
  (%write-error (%object->string obj))
  (%write-error "\n")
  (primitive-exit 1))

(define (raise-exception exn . _) (%pre-boot-error "error" exn))
(define (throw key . args) (%pre-boot-error "error" (cons key args)))

(define (scm-error key subr message args rest)
  (throw key subr message args rest))
(define (error . args)
  (scm-error 'misc-error #f "~A" (list args) #f))


;;; ------------------------------------------------------------------
;;; Hash table iteration (libguile/hashtab.c).

(define (hash-fold proc init table)
  (let lp ((hs (%hash-handles table)) (acc init))
    (if (pair? hs)
        (lp (cdr hs) (proc (car (car hs)) (cdr (car hs)) acc))
        acc)))
(define (hash-for-each proc table)
  (for-each (lambda (h) (proc (car h) (cdr h))) (%hash-handles table)))
(define (hash-for-each-handle proc table)
  (for-each proc (%hash-handles table)))
(define (hash-map->list proc table)
  (map (lambda (h) (proc (car h) (cdr h))) (%hash-handles table)))
(define (hash-count pred table)
  (let lp ((hs (%hash-handles table)) (n 0))
    (if (pair? hs)
        (lp (cdr hs) (if (pred (car (car hs)) (cdr (car hs))) (+ n 1) n))
        n)))

;; User-supplied hash and association procedures. A weak table has no
;; handles (weak-table.c): ASSOC sees a copy of its entries, and the entry
;; found is reached again by the identity of its key.
(define (%hashx-bucket hash table key)
  (let ((v (%hashx-buckets table)))
    (modulo (hash key (vector-length v)) (vector-length v))))
;; The table grew or shrank to SIZE buckets (or #f): only HASH can
;; place its handles (scm_i_rehash).
(define (%hashx-resize! hash table size)
  (when size
    (let ((old (%hashx-buckets table))
          (new (make-vector size '())))
      (let lp ((i 0))
        (when (< i (vector-length old))
          (for-each (lambda (h)
                      (let ((j (modulo (hash (car h) size) size)))
                        (vector-set! new j (cons h (vector-ref new j)))))
                    (vector-ref old i))
          (lp (+ i 1))))
      (%hashx-set-buckets! table new))))
(define (%hashx-weak-entry assoc table key)
  (and (%weak-table? table) (list (assoc key (%hash-handles table)))))
(define (hashx-get-handle hash assoc table key)
  (let ((v (%hashx-buckets table "scm_hash_fn_get_handle")))
    (assoc key (vector-ref v (%hashx-bucket hash table key)))))
(define (hashx-ref hash assoc table key . dflt)
  (let ((h (cond ((%hashx-weak-entry assoc table key) => car)
                 (else (hashx-get-handle hash assoc table key)))))
    (if h (cdr h) (if (pair? dflt) (car dflt) #f))))
(define (hashx-create-handle! hash assoc table key init)
  (let ((v (%hashx-buckets table "scm_hash_fn_create_handle_x")))
    (or (hashx-get-handle hash assoc table key)
        (let ((i (%hashx-bucket hash table key))
              (h (cons key init)))
          (vector-set! v i (cons h (vector-ref v i)))
          (%hashx-resize! hash table (%hashx-count! table 1))
          h))))
(define (hashx-set! hash assoc table key val)
  (cond ((%hashx-weak-entry assoc table key)
         => (lambda (e) (hashq-set! table (if (car e) (car (car e)) key) val)))
        (else (set-cdr! (hashx-create-handle! hash assoc table key val) val)))
  val)
(define (hashx-remove! hash assoc table key)
  (cond ((%hashx-weak-entry assoc table key)
         => (lambda (e) (if (car e) (hashq-remove! table (car (car e))))))
        (else
         (let* ((v (%hashx-buckets table "hashx-remove!"))
                (i (%hashx-bucket hash table key))
                (h (assoc key (vector-ref v i))))
           (when h
             (vector-set! v i (delq! h (vector-ref v i)))
             (%hashx-resize! hash table (%hashx-count! table -1)))
           h))))
;; `equal?' where two instances of a GOOPS class meet: only a method of the
;; generic can say if they are equal, and only Scheme can call it. The
;; primitives that compare with `equal?' then start over here, with the
;; primitive first. The entry or element is the first argument of the
;; comparison, as in libguile.
(define (%equal? x y)
  (cond ((eq? x y) #t)
        ((and (pair? x) (pair? y))
         (and (%equal? (car x) (car y)) (%equal? (cdr x) (cdr y))))
        (else
         (let ((parts (%equal-parts x y)))
           (cond ((boolean? parts) parts)
                 ((pair? parts)
                  (let lp ((ps parts))
                    (or (null? ps)
                        (and (%equal? (car (car ps)) (cdr (car ps))) (lp (cdr ps))))))
                 (else (parts x y)))))))
(define (%sloppy-assoc key alist)
  (let lp ((l alist))
    (and (pair? l)
         (if (and (pair? (car l)) (%equal? (car (car l)) key))
             (car l)
             (lp (cdr l))))))
;; A weak table compares only keys of the same hash (weak-table.c).
(define (%hash-assoc table)
  (if (%weak-table? table)
      (lambda (key alist)
        (let ((h (hash key most-positive-fixnum)))
          (let lp ((l alist))
            (and (pair? l)
                 (if (and (= (hash (car (car l)) most-positive-fixnum) h)
                          (%equal? (car (car l)) key))
                     (car l)
                     (lp (cdr l)))))))
      %sloppy-assoc))
(define (%delete! x lst once?)
  (let lp ((l lst) (prev #f) (head lst))
    (cond ((not (pair? l)) head)
          ((%equal? (car l) x)
           (if prev (set-cdr! prev (cdr l)))
           (let ((head (if prev head (cdr l))))
             (if once? head (lp (cdr l) prev head))))
          (else (lp (cdr l) l head)))))
(define %equal-by-generic
  (let ((n-ary (lambda args
                 (let lp ((x (car args)) (rest (cdr args)))
                   (cond ((null? (cdr rest)) (%equal? x (car rest)))
                         ((%equal? x (car rest)) (lp (car rest) (cdr rest)))
                         (else #f)))))
        (not-a-list (lambda (who type l)
                      (scm-error 'wrong-type-arg who
                                 "Wrong type argument in position ~A (expecting ~A): ~S"
                                 (list 2 type l) (list l)))))
    (list
     (cons equal? n-ary)
     (cons array-equal? n-ary)
     (cons member
           (lambda (x lst)
             (if (not (list? lst)) (not-a-list "member" "list" lst))
             (let lp ((l lst))
               (and (pair? l)
                    (if (%equal? (car l) x) l (lp (cdr l)))))))
     (cons assoc
           (lambda (key alist)
             (let lp ((l alist))
               (cond ((and (pair? l) (pair? (car l)))
                      (if (%equal? (car (car l)) key) (car l) (lp (cdr l))))
                     ((null? l) #f)
                     (else (not-a-list "assoc" "association list" alist))))))
     (cons sloppy-assoc %sloppy-assoc)
     (cons assoc-ref
           (lambda (alist key)
             (let ((h (%sloppy-assoc key alist))) (and h (cdr h)))))
     (cons assoc-set!
           (lambda (alist key val)
             (let ((h (%sloppy-assoc key alist)))
               (cond (h (set-cdr! h val) alist)
                     (else (acons key val alist))))))
     (cons assoc-remove!
           (lambda (alist key)
             (let ((h (%sloppy-assoc key alist))) (if h (delq1! h alist) alist))))
     (cons delete (lambda (x lst) (%delete! x (list-copy lst) #f)))
     (cons delete! (lambda (x lst) (%delete! x lst #f)))
     (cons delete1! (lambda (x lst) (%delete! x lst #t)))
     (cons hash-ref
           (lambda (table key . dflt)
             (apply hashx-ref hash (%hash-assoc table) table key dflt)))
     (cons hash-set!
           (lambda (table key val) (hashx-set! hash (%hash-assoc table) table key val)))
     (cons hash-remove!
           (lambda (table key) (hashx-remove! hash (%hash-assoc table) table key)))
     (cons hash-get-handle
           (lambda (table key) (hashx-get-handle hash %sloppy-assoc table key)))
     (cons hash-create-handle!
           (lambda (table key init)
             (hashx-create-handle! hash %sloppy-assoc table key init))))))
(%set-equal-by-generic!
 (case-lambda
   ((prim about x y)
    (if (eq? prim equal?)
        (%equal? x y)
        ((cdr (assq prim %equal-by-generic)) x y)))
   ((prim about . args)
    (apply (cdr (assq prim %equal-by-generic)) args))))


;;; ------------------------------------------------------------------
;;; Hooks (libguile/hooks.c), as records of a kernel vtable.

(define %hook-vtable
  (make-vtable
   "pwpw"
   (lambda (h port)
     (%put-string "#<hook " port)
     (%put-string (number->string (struct-ref h 0)) port)
     (%put-string " " port)
     (%put-string (number->string (object-address h) 16) port)
     (for-each (lambda (p)
                 (%put-string " " port)
                 (let ((name (procedure-name p)))
                   (if name (write name port) (%put-string "?" port))))
               (struct-ref h 1))
     (%put-string ">" port))))
(define* (make-hook #:optional (n-args 0))
  (if (not (and (exact-integer? n-args)))
      (scm-error 'wrong-type-arg #f "Wrong type (expecting ~A): ~S"
                 (list "exact integer" n-args) (list n-args)))
  (if (not (<= 0 n-args 16))
      (scm-error 'out-of-range #f "Value out of range ~S to< ~S: ~S"
                 (list 0 16 n-args) (list n-args)))
  (make-struct/no-tail %hook-vtable n-args '()))
(define (hook? x) (and (struct? x) (eq? (struct-vtable x) %hook-vtable)))
;; The procedures of hook H, for the primitive WHO.
(define (%hook-procedures h who)
  (if (hook? h)
      (struct-ref h 1)
      (scm-error 'wrong-type-arg who "Wrong type argument in position ~A (expecting ~A): ~S"
                 (list 1 "hook" h) (list h))))
(define (hook-empty? h) (null? (%hook-procedures h "hook-empty?")))
(define* (add-hook! h proc #:optional append?)
  (let* ((procs (%hook-procedures h "add-hook!"))
         (n (struct-ref h 0))
         (arity (and (procedure? proc) (procedure-minimum-arity proc))))
    (if (not (and arity
                  (<= (car arity) n)
                  (or (car (cddr arity)) (>= (+ (car arity) (cadr arity)) n))))
        (scm-error 'wrong-type-arg "add-hook!" "Wrong type argument in position ~A: ~S"
                   (list 2 proc) (list proc)))
    (let ((rest (delq! proc procs)))
      (struct-set! h 1 (if append? (append! rest (list proc)) (cons proc rest)))
      (if #f #f))))
(define (remove-hook! h proc)
  (struct-set! h 1 (delq! proc (%hook-procedures h "remove-hook!")))
  (if #f #f))
(define (reset-hook! h)
  (%hook-procedures h "reset-hook!")
  (struct-set! h 1 '())
  (if #f #f))
(define (hook->list h) (list-copy (%hook-procedures h "hook->list")))
(define (run-hook h . args)
  (let ((procs (%hook-procedures h "run-hook")))
    (if (not (= (length args) (struct-ref h 0)))
        (scm-error 'misc-error "run-hook" "Hook ~S requires ~A arguments"
                   (list h (struct-ref h 0)) #f))
    (let lp ((procs procs))
      (when (pair? procs)
        (apply (car procs) args)
        (lp (cdr procs))))))


;;; ------------------------------------------------------------------
;;; Procedures with setters and procedure properties (procprop.c).

(define %pws-vtable
  (make-struct/no-tail <applicable-struct-with-setter-vtable> 'pwpw))
(define (make-procedure-with-setter proc setter)
  (make-struct/no-tail %pws-vtable proc setter))
(define (procedure-with-setter? x)
  (and (struct? x) (%applicable-with-setter? x)))
;; The procedure in one with a setter (procs.c).
(define (procedure proc)
  (if (procedure-with-setter? proc)
      (struct-ref proc 0)
      (scm-error 'wrong-type-arg "procedure"
                 "Wrong type argument in position ~A: ~S"
                 (list 1 proc) (list proc))))
(define (setter proc)
  (if (and (struct? proc)
           (%applicable-with-setter? proc))
      (struct-ref proc 1)
      (let ((s (procedure-property proc 'setter)))
        (or s (scm-error 'wrong-type-arg "setter"
                         "Wrong type argument in position ~A: ~S"
                         (list 1 proc) (list proc))))))


;;; ------------------------------------------------------------------
;;; Printing (libguile/print.c).  The Rust printer prints everything but
;;; what may have a printer procedure: it returns those objects, with the
;;; text around them.

(define (%print parts port write?)
  (%put-string (car parts) port)
  (if (pair? (cdr parts))
      (let ((x (cadr parts)))
        (cond ((%printer-of x write?) => (lambda (p) (p x port)))
              (else (%print-simple-force x port write?)))
        (%print (cddr parts) port write?))))

;; Most objects print in the one primitive call.
(define* (write x #:optional (port (%rvm-current-output-port)))
  (let ((parts (%print-simple x port #t)))
    (if (pair? parts) (%print parts (%port-or-current port) #t)))
  (if #f #f))
(define* (display x #:optional (port (%rvm-current-output-port)))
  (let ((parts (%print-simple x port #f)))
    (if (pair? parts) (%print parts (%port-or-current port) #f)))
  (if #f #f))

(%add-generic-capable! write)
(%add-generic-capable! display)

(define (object->string x . printer)
  (let ((p (open-output-string)))
    (if (pair? printer) ((car printer) x p) (write x p))
    (get-output-string p)))

;; simple-format (print.c): ~A ~S ~% ~~.  DEST #t is the current output
;; port, #f means return a string.  As libguile: text is written as it
;; is reached, a directive with no argument left and arguments left
;; over are errors.
(define (simple-format dest msg . args)
  (define (fail text . fargs)
    (scm-error 'misc-error "simple-format" text fargs #f))
  (define (print port)
    (if (not (string? msg))
        (scm-error 'wrong-type-arg "simple-format"
                   "Wrong type argument in position ~A (expecting ~A): ~S"
                   (list 2 "string" msg) (list msg)))
    (let ((n (string-length msg)))
      (let lp ((i 0) (args args))
        (if (< i n)
            (let ((c (string-ref msg i)))
              (if (and (char=? c #\~) (< (+ i 1) n))
                  (let ((d (string-ref msg (+ i 1))))
                    (case d
                      ((#\A #\a #\S #\s)
                       (if (not (pair? args))
                           (fail "FORMAT: Missing argument for ~~~A" d))
                       (if (memv d '(#\A #\a))
                           (display (car args) port)
                           (write (car args) port))
                       (lp (+ i 2) (cdr args)))
                      ((#\%) (newline port) (lp (+ i 2) args))
                      ((#\~) (write-char #\~ port) (lp (+ i 2) args))
                      (else
                       (fail "FORMAT: Unsupported format option ~~~A - use (ice-9 format) instead" d))))
                  (begin (write-char c port) (lp (+ i 1) args))))
            (if (not (null? args))
                (fail "FORMAT: ~A superfluous arguments" (length args)))))))
  (cond ((not dest) (let ((port (open-output-string))) (print port) (get-output-string port)))
        ((eq? dest #t) (print (%rvm-current-output-port)))
        ((%rvm-output-port? dest) (print dest))
        (else (scm-error 'wrong-type-arg "simple-format"
                         "Wrong type argument in position ~A: ~S"
                         (list 1 dest) (list dest)))))

;; srfi-13 helpers boot-9 wraps (char-set predicates arrive with srfi-14).
(define (%char-pred pred)
  (if (char? pred) (lambda (c) (char=? c pred)) pred))
(define (string-any-c-code pred s . r)
  (let ((p (%char-pred pred)) (end (%opt-end s r)))
    (let lp ((i (%opt-start r)))
      (and (< i end) (or (p (string-ref s i)) (lp (+ i 1)))))))
(define (string-every-c-code pred s . r)
  (let ((p (%char-pred pred)) (end (%opt-end s r)))
    (let lp ((i (%opt-start r)) (last #t))
      (if (< i end)
          (let ((v (p (string-ref s i)))) (and v (lp (+ i 1) v)))
          last))))

;;; ------------------------------------------------------------------
;;; The procedural half of arrays (arrays.c, array-map.c); the data
;;; structure and the rest are primitives (rvm/src/runtime/arrays.rs).
(define (%array-bounds a)
  (map (lambda (d) (if (pair? d) d (list 0 (- d 1)))) (array-dimensions a)))

(define (make-shared-array oldra mapfunc . dims)
  (unless (procedure? mapfunc)
    (scm-error 'wrong-type-arg "make-shared-array"
               "Wrong type argument in position ~A: ~S" (list 2 mapfunc) (list mapfunc)))
  (let* ((shape (%array-shape dims))
         (rank (length shape))
         (span (%array-span oldra))
         (root (car span)) (old-base (cadr span))
         (old-min (caddr span)) (old-max (cadddr span)))
    (if (or-map (lambda (s) (< (cadr s) (car s))) shape)
        (let ((empty (make-generalized-vector (array-type oldra) 0)))
          (if (= rank 1)
              empty
              (%make-array-view empty 0 (map (lambda (s) (list (car s) (cadr s) 1)) shape))))
        (let* ((inds (list->vector (map car shape)))
               (incs (make-vector rank 0))
               (call (lambda () (%array-pos oldra (apply mapfunc (vector->list inds)))))
               (i (call))
               (base (+ i old-base))
               (new-min base)
               (new-max base))
          (let loop ((k (- rank 1)))
            (when (>= k 0)
              (let ((lb (car (list-ref shape k))) (ub (cadr (list-ref shape k))))
                (if (> ub lb)
                    (begin
                      (vector-set! inds k (+ 1 (vector-ref inds k)))
                      (let ((inc (- (call) i)))
                        (vector-set! incs k inc)
                        (set! i (+ i inc))
                        (if (> inc 0)
                            (set! new-max (+ new-max (* (- ub lb) inc)))
                            (set! new-min (+ new-min (* (- ub lb) inc))))))
                    (vector-set! incs k (+ (- new-max new-min) 1))))
              (loop (- k 1))))
          (when (or (> old-min new-min) (< old-max new-max))
            (scm-error 'misc-error "make-shared-array" "mapping out of range" '() #f))
          (if (and (= rank 1) (= base 0) (= (vector-ref incs 0) 1) (= (caar shape) 0)
                   (= (array-length root) (+ (cadar shape) 1)))
              root
              (%make-array-view root base
                                (map (lambda (s inc) (list (car s) (cadr s) inc))
                                     shape (vector->list incs))))))))

(define (%array-check-shapes who ra0 others)
  (let ((b0 (%array-bounds ra0)))
    (for-each
     (lambda (ra1)
       (let ((b1 (%array-bounds ra1)))
         (unless (and (= (length b0) (length b1))
                      (let lp ((a b0) (b b1))
                        (or (null? a)
                            (and (>= (caar a) (caar b)) (<= (cadar a) (cadar b))
                                 (lp (cdr a) (cdr b))))))
           (scm-error 'misc-error who "array shape mismatch: ~S" (list ra0) #f))))
     others)
    b0))

(define (%array-walk bounds proc)
  (let loop ((s bounds) (acc '()))
    (if (null? s)
        (proc (reverse acc))
        (let ((ub (cadar s)))
          (let lp ((i (caar s)))
            (when (<= i ub)
              (loop (cdr s) (cons i acc))
              (lp (+ i 1))))))))

(define (array-map-in-order! ra0 proc . lra)
  ;; (Guile's two names are one procedure: errors say array-map!.)
  (unless (procedure? proc)
    (scm-error 'wrong-type-arg "array-map!" "Wrong type argument in position ~A: ~S"
               (list 2 proc) (list proc)))
  (%array-walk (%array-check-shapes "array-map!" ra0 lra)
               (lambda (idx)
                 (apply array-set! ra0
                        (apply proc (map (lambda (a) (apply array-ref a idx)) lra))
                        idx)))
  *unspecified*)
;; `array-map!' leaves the order of the calls unspecified: the rest of a
;; long loop over a pure PROC runs in parallel, the stores follow in order.
(define (array-map! ra0 proc . lra)
  (let* ((bounds (and %autopar? (procedure? proc)
                      (%array-check-shapes "array-map!" ra0 lra)))
         (n (and bounds (apply * (map (lambda (b) (max 0 (+ 1 (- (cadr b) (car b))))) bounds))))
         (start (and n (%loop-clock proc n)))
         (index (lambda (i) (%array-index bounds i))))
    (if (exact-integer? start)
        (%loop/auto
         proc start n
         (lambda (i)
           (let ((idx (index i)))
             (apply proc (map (lambda (a) (apply array-ref a idx)) lra))))
         (lambda (i x) (apply array-set! ra0 x (index i))))
        (apply array-map-in-order! ra0 proc lra))
    *unspecified*))
(define (%array-index bounds i)
  ;; The index list of the I-th element in row-major order.
  (let loop ((bs (reverse bounds)) (i i) (idx '()))
    (if (null? bs)
        idx
        (let ((size (max 1 (+ 1 (- (cadar bs) (caar bs))))))
          (loop (cdr bs) (quotient i size) (cons (+ (caar bs) (remainder i size)) idx))))))

(define (array-for-each proc ra0 . lra)
  (unless (procedure? proc)
    (scm-error 'wrong-type-arg "array-for-each" "Wrong type argument in position ~A: ~S"
               (list 1 proc) (list proc)))
  (let ((all (cons ra0 lra)))
    (%array-walk (%array-check-shapes "array-for-each" ra0 lra)
                 (lambda (idx)
                   (apply proc (map (lambda (a) (apply array-ref a idx)) all)))))
  *unspecified*)

(define (array-index-map! ra proc)
  (unless (procedure? proc)
    (scm-error 'wrong-type-arg "array-index-map!" "Wrong type argument in position ~A: ~S"
               (list 2 proc) (list proc)))
  (%array-walk (%array-bounds ra)
               (lambda (idx) (apply array-set! ra (apply proc idx) idx)))
  *unspecified*)

(define (array-slice-for-each frame-rank op . args)
  (define (bad msg) (scm-error 'misc-error "array-slice-for-each" msg (cons frame-rank args) #f))
  (when (< frame-rank 0) (bad "bad frame rank ~S, ~S"))
  (let ((frame #f))
    (for-each
     (lambda (a)
       (let ((b (%array-bounds a)))
         (when (< (length b) frame-rank) (bad "frame too large for arguments: ~S, ~S"))
         (let ((f (list-head b frame-rank)))
           (if frame
               (unless (equal? f frame) (bad "mismatched frames: ~S, ~S"))
               (set! frame f)))))
     args)
    (when frame
      (%array-walk frame
                   (lambda (idx)
                     (apply op (map (lambda (a) (apply array-slice a idx)) args))))))
  *unspecified*)
(define array-slice-for-each-in-order array-slice-for-each)

;;; ------------------------------------------------------------------
;;; Run-time options (options.c).  SPECS: (name kind value) with kind
;;; boolean or value; the list form is libguile's.
;;; libguile conses its option tables, so lists come out in reverse
;;; table order; SPECS are written in table order.
(define* (%make-options-interface who specs #:optional (on-change #f))
  (define (current)
    (let lp ((s specs) (out '()))
      (if (null? s)
          out
          (let ((name (car (car s))) (kind (cadr (car s))) (val (caddr (car s))))
            (lp (cdr s)
                (if (eq? kind 'boolean)
                    (if val (cons name out) out)
                    (cons* name val out)))))))
  ;; As libguile: the whole list is checked before any option changes.
  (define (change! args)
    (let lp ((a args) (set '()))
      (if (pair? a)
          (let ((s (assq (car a) specs)))
            (cond
             ((not s) (scm-error 'misc-error who "Unknown option name: ~S" (list (car a)) #f))
             ((eq? (cadr s) 'boolean) (lp (cdr a) (cons (cons s #t) set)))
             (else (lp (cddr a) (cons (cons s (cadr a)) set)))))
          (begin
            (for-each (lambda (s) (if (eq? (cadr s) 'boolean) (set-car! (cddr s) #f))) specs)
            (for-each (lambda (p) (set-car! (cddr (car p)) (cdr p))) (reverse set))))))
  (lambda args
    (cond
     ((null? args) (current))
     ((or (null? (car args)) (pair? (car args)))
      (let ((old (current)))
        (change! (car args))
        (when on-change (on-change specs))
        old))
     (else (reverse (map (lambda (s) (list (car s) (caddr s) "")) specs))))))

(define debug-options-interface
  (%make-options-interface
   "debug-options-interface"
   (list (list 'backwards 'boolean #f) (list 'width 'value 79)
         (list 'depth 'value 20) (list 'backtrace 'boolean #t)
         (list 'stack 'value 838860) (list 'show-file-name 'value #t)
         (list 'warn-deprecated 'boolean #f))))
(define read-options-interface
  (%make-options-interface
   "read-options-interface"
   (list (list 'copy 'boolean #f) (list 'positions 'boolean #t)
         (list 'case-insensitive 'boolean #f) (list 'keywords 'value #f)
         (list 'r6rs-hex-escapes 'boolean #f) (list 'square-brackets 'boolean #t)
         (list 'hungry-eol-escapes 'boolean #f) (list 'curly-infix 'boolean #f)
         (list 'r7rs-symbols 'boolean #f) (list 'bytestrings 'boolean #f))
   ;; The printer writes escapes the way the reader takes them.
   (lambda (specs)
     (%set-printer-flag! 'r6rs-hex-escapes
                         (caddr (assq 'r6rs-hex-escapes specs))))))
(define print-options-interface
  (%make-options-interface
   "print-options-interface"
   (list (list 'highlight-prefix 'value "{") (list 'highlight-suffix 'value "}")
         (list 'quote-keywordish-symbols 'value 'reader)
         (list 'escape-newlines 'boolean #t) (list 'r7rs-symbols 'boolean #f)
         (list 'bytestrings 'boolean #f))
   (lambda (specs)
     (for-each (lambda (flag)
                 (%set-printer-flag! flag (caddr (assq flag specs))))
               '(r7rs-symbols bytestrings)))))

(define (get-print-state port) #f)
(define (port-with-print-state port . pstate) port)

;;; ------------------------------------------------------------------
;;; The expander's output records (expand.c).  psyntax builds tree-il-like
;;; structs with these vtables; the C expander itself is replaced by
;;; psyntax when boot-9 loads it.
(define %expanded-vtables
  (let ((vtvt (make-vtable (string-append standard-vtable-fields "pwuwpw") #f))
        (types
         '((void src) (const src exp) (primitive-ref src name)
           (lexical-ref src name gensym) (lexical-set src name gensym exp)
           (module-ref src mod name public?) (module-set src mod name public? exp)
           (toplevel-ref src mod name) (toplevel-set src mod name exp)
           (toplevel-define src mod name exp)
           (conditional src test consequent alternate) (call src proc args)
           (primcall src name args) (seq src head tail) (lambda src meta body)
           (lambda-case src req opt rest kw inits gensyms body alternate)
           (let src names gensyms vals body)
           (letrec src in-order? names gensyms vals body))))
    (let lp ((ts types) (n 0) (out '()))
      (if (null? ts)
          (list->vector (reverse out))
          (let* ((t (car ts))
                 (layout (apply string-append (make-list (length (cdr t)) "pw"))))
            (lp (cdr ts) (+ n 1)
                (cons (make-struct/no-tail vtvt (make-struct-layout layout) #f
                                           (car t) n (cdr t))
                      out)))))))

(define (macroexpand x . _)
  (scm-error 'misc-error "macroexpand" "No expander before psyntax is loaded" '() #f))
(define (macroexpanded? x) #f)

;;; eval (M6).  The memoizer (runtime/modules/rvm/memoize.scm, a port of
;;; memoize.c) and Guile's ice-9/eval.scm load into the root module on
;;; first use; loading eval.scm redefines `primitive-eval'.  Threads that
;;; come here at once load them once: a second load would replace what the
;;; first one's code compares by identity.
(define %eval-loaded? #f)
(define (%rvm-load-eval!)
  (let ((m (current-module)))
    (dynamic-wind
      (lambda ()
        (%lock %eval-lock)
        (set-current-module (%root-module)))
      (lambda ()
        (if (not %eval-loaded?)
            (begin
              (primitive-load-path "rvm/memoize")
              (primitive-load-path "ice-9/eval")
              (set! %eval-loaded? #t))))
      (lambda ()
        (set-current-module m)
        (%unlock %eval-lock)))))

(define (primitive-eval exp)
  (%rvm-load-eval!)
  (primitive-eval exp))

(define (eval exp env)
  (if (and (%module-system-booted?) (not (module? env)))
      (scm-error 'wrong-type-arg "eval"
                 "Wrong type argument in position ~A (expecting ~A): ~S"
                 (list 2 "module" env) (list env)))
  (let ((outer #f))
    (dynamic-wind
      (lambda ()
        (set! outer (current-module))
        (if (%module-system-booted?) (set-current-module env)))
      (lambda () (primitive-eval exp))
      (lambda ()
        (let ((inner (current-module)))
          (set-current-module outer)
          (set! env inner))))))

;; Until boot-9 defines the real one.
(define (print-exception port frame key args)
  (%write-error (%object->string (cons key args)))
  (%write-error "\n"))

;;; Fluids and other non-constant variables libguile defines.
(define %default-port-conversion-strategy (make-fluid 'substitute))
(define %default-port-encoding (make-fluid (%rvm-locale-encoding)))
(%set-default-port-encoding-fluid! %default-port-encoding)
(%set-default-port-conversion-strategy-fluid! %default-port-conversion-strategy)
(define %file-port-name-canonicalization (make-fluid #f))
;; fports.c: file port names follow this fluid (ports.rs, open-file).
(%set-port-name-canonicalization-fluid! %file-port-name-canonicalization)
(define %read-hash-procedures (make-fluid '()))
(define %stacks (make-thread-local-fluid #f))
(define current-reader (make-fluid #f))
(define after-gc-hook (make-hook))
(define source-whash (make-weak-key-hash-table))

;;; ------------------------------------------------------------------
;;; List and vector procedures that call procedures (list.c, sort.c).

(define (filter pred l)
  (let lp ((l l) (acc '()))
    (if (pair? l)
        (lp (cdr l) (if (pred (car l)) (cons (car l) acc) acc))
        (if (null? l)
            (reverse! acc)
            (scm-error 'wrong-type-arg "filter" "Wrong type argument in position ~A (expecting list): ~S"
                       (list 2 l) (list l))))))
(define (filter! pred l) (filter pred l))

(define (%merge-lists a b less)
  (let lp ((a a) (b b) (acc '()))
    (cond ((null? a) (%append-reverse! acc b))
          ((null? b) (%append-reverse! acc a))
          ((less (car b) (car a)) (lp a (cdr b) (cons (car b) acc)))
          (else (lp (cdr a) b (cons (car a) acc))))))
;; `%pure?' cannot see that the pairs relinked here are the merge's own.
(%stand-in! %merge-lists (lambda (a b less) (if (less (car b) (car a)) a b)))
(define (%append-reverse! rev tail)
  (if (pair? rev)
      (let ((next (cdr rev))) (set-cdr! rev tail) (%append-reverse! next rev))
      tail))
(define (%sort-own! v less)
  ;; Stable merge sort of a vector that only the caller has, with one more
  ;; vector: a half is sorted from either one into the other.
  (define (sort-into! to from lo hi)    ; both have the same items there
    (when (> (- hi lo) 1)
      (let ((mid (quotient (+ lo hi) 2)))
        (sort-into! from to lo mid)
        (sort-into! from to mid hi)
        (let merge ((a lo) (b mid) (i lo))
          (cond ((= a mid) (vector-move-left! from b hi to i))
                ((= b hi) (vector-move-left! from a mid to i))
                (else
                 (let ((x (vector-ref from a)) (y (vector-ref from b)))
                   (cond ((less y x) (vector-set! to i y) (merge a (+ b 1) (+ i 1)))
                         (else (vector-set! to i x) (merge (+ a 1) b (+ i 1)))))))))))
  (sort-into! v (vector-copy v) 0 (vector-length v))
  v)
;; `%pure?' cannot see that the vectors changed here are the sort's own.
(%stand-in! %sort-own! (lambda (v less) (less (vector-ref v 0) (vector-ref v 0)) v))
(define (%sort-list l less)
  (if (< (length l) 2)
      (list-copy l)
      (vector->list (%sort-own! (list->vector l) less))))
(define (sort seq less)
  (cond ((pair? seq) (%sort-list seq less))
        ((null? seq) seq)
        ((vector? seq) (%sort-own! (vector-copy seq) less))
        ((and (array? seq) (= 1 (array-rank seq)))
         (list->typed-array (array-type seq) (list (car (car (%array-bounds seq))))
                            (%sort-list (array->list seq) less)))
        (else (scm-error 'wrong-type-arg "sort" "Wrong type argument in position ~A: ~S"
                         (list 1 seq) (list seq)))))
(define (sort! seq less)
  (if (vector? seq)
      (begin
        (restricted-vector-sort! seq less 0 (vector-length seq))
        seq)
      (if (and (array? seq) (not (pair? seq)) (= 1 (array-rank seq)))
          (let ((l (%sort-list (array->list seq) less)))
            (let lp ((i (car (car (%array-bounds seq)))) (l l))
              (when (pair? l) (array-set! seq (car l) i) (lp (+ i 1) (cdr l))))
            seq)
          (sort seq less))))
;; (scm_stable_sort answers () for #nil, scm_sort the argument. Of arrays it
;; takes only vectors.)
(define (stable-sort seq less)
  (cond ((null? seq) '())
        ((pair? seq) (%sort-list seq less))
        (else (%sort-own! (vector-copy seq) less))))
(define stable-sort! sort!)
(define (sort-list l less) (%sort-list l less))
(define (sort-list! l less) (%sort-list l less))
(define (restricted-vector-sort! v less start end)
  ;; (A copy: `v' keeps its items if `less' leaves. The empty vector may be
  ;; a literal.)
  (when (< start end)
    (vector-move-left! (%sort-own! (vector-copy v start end) less) 0 (- end start) v start)))
(define (sorted? seq less)
  (let ((l (if (and (array? seq) (not (string? seq))) (array->list seq) seq)))
    (or (null? l)
        (let lp ((a (car l)) (r (cdr l)))
          (or (null? r)
              (and (not (less (car r) a)) (lp (car r) (cdr r))))))))
(define (merge a b less)
  (if (vector? a)
      (list->vector (%merge-lists (vector->list a) (vector->list b) less))
      ;; (As scm_merge: the rest of the longer list is shared.)
      (%merge-lists a b less)))
(define (merge! a b less) (merge a b less))

;;; ------------------------------------------------------------------
;;; SRFI-13 and SRFI-14 procedures that take predicates (srfi-13.c,
;;; srfi-14.c).  A "char predicate" is a char, a char-set or a procedure.

(define (%char-pred pred)
  (cond ((char? pred) (lambda (c) (char=? c pred)))
        ((char-set? pred) (lambda (c) (char-set-contains? pred c)))
        ((procedure? pred) pred)
        (else (scm-error 'wrong-type-arg #f "Wrong type argument: ~S"
                         (list pred) (list pred)))))
;; The part of a string that optional START and END name: the end, once
;; the whole range is checked, and the start.
(define (%opt-end s rest) (%string-range-end s rest))
(define (%opt-start rest) (if (pair? rest) (car rest) 0))

;; The primitive splits at a char or a char-set (strings.c, scm_string_split).
(define string-split
  (let ((split string-split))
    (lambda (s pred)
      (if (procedure? pred)
          (let lp ((end (string-length s)) (i (string-length s)) (parts '()))
            (cond ((zero? i) (cons (substring s 0 end) parts))
                  ((pred (string-ref s (- i 1)))
                   (lp (- i 1) (- i 1) (cons (substring s i end) parts)))
                  (else (lp end (- i 1) parts))))
          (split s pred)))))

;; The first (last) character of a range that is, or with WANT #f is
;; not, one PRED takes. The primitives take a char or a char-set.
(define (%index s pred start end want)
  (if (procedure? pred)
      (let lp ((i start))
        (and (< i end)
             (if (eq? (not (pred (string-ref s i))) (not want)) i (lp (+ i 1)))))
      (%string-index s pred start end want)))
(define (%index-right s pred start end want)
  (if (procedure? pred)
      (let lp ((i (- end 1)))
        (and (>= i start)
             (if (eq? (not (pred (string-ref s i))) (not want)) i (lp (- i 1)))))
      (%string-index-right s pred start end want)))
(define (string-index s pred . r)
  (%index s pred (%opt-start r) (%opt-end s r) #t))
(define (string-index-right s pred . r)
  (%index-right s pred (%opt-start r) (%opt-end s r) #t))
(define string-rindex string-index-right)
(define (string-skip s pred . r)
  (%index s pred (%opt-start r) (%opt-end s r) #f))
(define (string-skip-right s pred . r)
  (%index-right s pred (%opt-start r) (%opt-end s r) #f))
(define (string-count s pred . r)
  (let* ((end (%opt-end s r)) (p (%char-pred pred)))
    (let lp ((i (%opt-start r)) (n 0))
      (if (< i end) (lp (+ i 1) (if (p (string-ref s i)) (+ n 1) n)) n))))
(define (%string-select s pred r keep?)
  (let ((start (%opt-start r)) (end (%opt-end s r)))
    (if (procedure? pred)
        (let lp ((i start) (acc '()))
          (if (< i end)
              (let ((c (string-ref s i)))
                (lp (+ i 1) (if (eq? (not (pred c)) (not keep?)) (cons c acc) acc)))
              (reverse-list->string acc)))
        (%string-filter s pred start end keep?))))
(define (string-filter pred s . r)
  (if (string? pred) (%string-select pred s r #t) (%string-select s pred r #t)))
(define (string-delete pred s . r)
  (if (string? pred) (%string-select pred s r #f) (%string-select s pred r #f)))
(define (string-trim s . r)
  (let* ((pred (if (pair? r) (car r) char-set:whitespace))
         (r (if (pair? r) (cdr r) '()))
         (end (%opt-end s r))
         (i (or (%index s pred (%opt-start r) end #f) end)))
    (substring s i end)))
(define (string-trim-right s . r)
  (let* ((pred (if (pair? r) (car r) char-set:whitespace))
         (r (if (pair? r) (cdr r) '()))
         (start (%opt-start r))
         (j (%index-right s pred start (%opt-end s r) #f)))
    (if j (substring s start (+ j 1)) "")))
(define (string-trim-both s . r)
  (let* ((pred (if (pair? r) (car r) char-set:whitespace))
         (r (if (pair? r) (cdr r) '()))
         (start (%opt-start r)) (end (%opt-end s r))
         (i (%index s pred start end #f)))
    (if i
        (substring s i (+ 1 (%index-right s pred i end #f)))
        "")))
(define (string-tokenize s . r)
  (let* ((cs (if (pair? r) (car r) char-set:graphic))
         (r (if (pair? r) (cdr r) '()))
         (start (%opt-start r)) (end (%opt-end s r)))
    (if (procedure? cs)
        (let lp ((i (- end 1)) (tok-end #f) (acc '()))
          (cond
           ((< i start) (if tok-end (cons (substring s start tok-end) acc) acc))
           ((cs (string-ref s i)) (lp (- i 1) (or tok-end (+ i 1)) acc))
           (tok-end (lp (- i 1) #f (cons (substring s (+ i 1) tok-end) acc)))
           (else (lp (- i 1) #f acc))))
        (%string-tokenize s cs start end))))
;; Their rest lists hide their predicate from `%pure?'.
(let ((model (lambda* (s #:optional (pred #\a) . r) ((%char-pred pred) #\a))))
  (%stand-in! string-trim model)
  (%stand-in! string-trim-right model)
  (%stand-in! string-trim-both model)
  (%stand-in! string-tokenize model))
(define (string-for-each proc s . r)
  (if (and (pair? r) (string? (car r)))
      ;; R7RS multi-string form.
      (let ((n (apply min (string-length s) (map string-length r))))
        (let lp ((i 0))
          (when (< i n)
            (apply proc (string-ref s i) (map (lambda (x) (string-ref x i)) r))
            (lp (+ i 1)))))
      (let ((end (%opt-end s r)))
        (let lp ((i (%opt-start r)))
          (when (< i end) (proc (string-ref s i)) (lp (+ i 1)))))))
(define (string-for-each-index proc s . r)
  (let ((end (%opt-end s r)))
    (let lp ((i (%opt-start r)))
      (when (< i end) (proc i) (lp (+ i 1))))))
(define (string-map proc s . r)
  (if (and (pair? r) (string? (car r)))
      (let ((n (apply min (string-length s) (map string-length r))))
        (let lp ((i 0) (acc '()))
          (if (< i n)
              (lp (+ i 1) (cons (apply proc (string-ref s i)
                                       (map (lambda (x) (string-ref x i)) r))
                                acc))
              (reverse-list->string acc))))
      (let ((end (%opt-end s r)))
        (let lp ((i (%opt-start r)) (acc '()))
          (if (< i end)
              (lp (+ i 1) (cons (proc (string-ref s i)) acc))
              (reverse-list->string acc))))))
(define (string-map! proc s . r)
  (let ((end (%opt-end s r)))
    (let lp ((i (%opt-start r)))
      (when (< i end) (string-set! s i (proc (string-ref s i))) (lp (+ i 1))))))
(define (string-fold kons knil s . r)
  (let ((end (%opt-end s r)))
    (let lp ((i (%opt-start r)) (acc knil))
      (if (< i end) (lp (+ i 1) (kons (string-ref s i) acc)) acc))))
(define (string-fold-right kons knil s . r)
  (let ((start (%opt-start r)))
    (let lp ((i (- (%opt-end s r) 1)) (acc knil))
      (if (>= i start) (lp (- i 1) (kons (string-ref s i) acc)) acc))))
(define* (string-unfold p f g seed #:optional (base "") (make-final (lambda (x) "")))
  (let lp ((seed seed) (acc '()))
    (if (p seed)
        (string-append base (reverse-list->string acc) (make-final seed))
        (lp (g seed) (cons (f seed) acc)))))
(define* (string-unfold-right p f g seed #:optional (base "") (make-final (lambda (x) "")))
  (let lp ((seed seed) (acc '()))
    (if (p seed)
        (string-append (make-final seed) (list->string acc) base)
        (lp (g seed) (cons (f seed) acc)))))
(define (string-tabulate proc n)
  (let ((s (make-string n)))
    (do ((i 0 (+ i 1))) ((= i n) s)
      (string-set! s i (proc i)))))
(define (%string-compare s1 s2 lt eq gt ci? r)
  (let* ((start1 (if (pair? r) (car r) 0))
         (r (if (pair? r) (cdr r) r))
         (end1 (if (pair? r) (car r) (string-length s1)))
         (r (if (pair? r) (cdr r) r))
         (start2 (if (pair? r) (car r) 0))
         (r (if (pair? r) (cdr r) r))
         (end2 (if (pair? r) (car r) (string-length s2)))
         (norm (if ci? char-downcase (lambda (c) c))))
    (let lp ((i start1) (j start2))
      (cond ((and (= i end1) (= j end2)) (eq i))
            ((= i end1) (lt i))
            ((= j end2) (gt i))
            (else (let ((a (norm (string-ref s1 i))) (b (norm (string-ref s2 j))))
                    (cond ((char<? a b) (lt i))
                          ((char>? a b) (gt i))
                          (else (lp (+ i 1) (+ j 1))))))))))
(define (string-compare s1 s2 lt eq gt . r) (%string-compare s1 s2 lt eq gt #f r))
(define (string-compare-ci s1 s2 lt eq gt . r) (%string-compare s1 s2 lt eq gt #t r))

(define (char-set-fold kons knil cs)
  (let lp ((l (char-set->list cs)) (acc knil))
    (if (pair? l) (lp (cdr l) (kons (car l) acc)) acc)))
(define (char-set-for-each proc cs) (for-each proc (char-set->list cs)))
(define (char-set-map proc cs) (list->char-set (map proc (char-set->list cs))))
(define* (char-set-filter pred cs #:optional (base (char-set)))
  (list->char-set (filter pred (char-set->list cs)) base))
(define (char-set-filter! pred cs base)
  (list->char-set! (filter pred (char-set->list cs)) base))
(define (char-set-count pred cs)
  (let lp ((l (char-set->list cs)) (n 0))
    (if (pair? l) (lp (cdr l) (if (pred (car l)) (+ n 1) n)) n)))
(define (char-set-every pred cs)
  (let lp ((l (char-set->list cs)) (r #t))
    (if (pair? l) (let ((v (pred (car l)))) (and v (lp (cdr l) v))) r)))
(define (char-set-any pred cs)
  (let lp ((l (char-set->list cs)))
    (and (pair? l) (or (pred (car l)) (lp (cdr l))))))
(define* (char-set-unfold p f g seed #:optional (base (char-set)))
  (let lp ((seed seed) (acc '()))
    (if (p seed) (list->char-set acc base) (lp (g seed) (cons (f seed) acc)))))
(define (char-set-unfold! p f g seed base)
  (let lp ((seed seed) (acc '()))
    (if (p seed) (list->char-set! acc base) (lp (g seed) (cons (f seed) acc)))))
(define (->char-set x)
  (cond ((char-set? x) x)
        ((string? x) (string->char-set x))
        ((char? x) (char-set x))
        (else (scm-error 'wrong-type-arg "->char-set" "Wrong type argument: ~S"
                         (list x) (list x)))))
(define (char-set-diff+intersection cs . rest)
  (values (apply char-set-difference cs rest)
          (char-set-intersection cs (apply char-set-union rest))))
(define (char-set-diff+intersection! cs1 cs2 . rest)
  (char-set-diff+intersection cs1 (apply char-set-union cs2 rest)))

;;; ------------------------------------------------------------------
;;; Object properties, promises, fluids, asyncs (objprop.c, promises.c,
;;; fluids.c, async.c).

(define %object-properties (make-weak-key-hash-table))
(define (object-properties obj) (hashq-ref %object-properties obj '()))
(define (set-object-properties! obj alist) (hashq-set! %object-properties obj alist))
(define (object-property obj key) (assq-ref (object-properties obj) key))
(define (set-object-property! obj key val)
  (set-object-properties! obj (assq-set! (object-properties obj) key val))
  val)

(define %atomic (%extension-bindings "scm_init_atomic"))
(define %threads (%extension-bindings "scm_init_ice_9_threads"))
(define %box-cas! (assq-ref %atomic 'atomic-box-compare-and-swap!))
(define %make-box (assq-ref %atomic 'make-atomic-box))
(define %box-ref (assq-ref %atomic 'atomic-box-ref))
(define %box-set! (assq-ref %atomic 'atomic-box-set!))
(define %broadcast (assq-ref %threads 'broadcast-condition-variable))
(define %wait (assq-ref %threads 'wait-condition-variable))
(define %make-condition (assq-ref %threads 'make-condition-variable))
(define %unlock (assq-ref %threads 'unlock-mutex))
(define %mutex-level (assq-ref %threads 'mutex-level))
(define %make-mutex (assq-ref %threads 'make-mutex))
(define %lock (assq-ref %threads 'lock-mutex))
(define %lock-unless-circle (assq-ref %threads '%lock-unless-circle))
(define %eval-lock
  ((assq-ref %threads 'make-recursive-mutex)))

;; A promise holds one atomic box with its state, a pair:
;;   (#t . VALUE)          done
;;   (#f . THUNK)          not started
;;   (THREAD . THUNK)      THREAD is running THUNK
;; One word changes, so no thread sees half of a change.  As in
;; promises.c, one thread runs the thunk and the others wait for it; the
;; thread itself may force the promise again.
(define %promise-vtable
  (make-vtable "pw"
               (lambda (p port)
                 (%put-string "#<promise " port)
                 (write (cdr (%box-ref (struct-ref p 0))) port)
                 (%put-string ">" port))))
(set-struct-vtable-name! %promise-vtable 'promise)
(define (make-promise thunk)
  (if (not (thunk? thunk))
      (scm-error 'wrong-type-arg "make-promise" "Wrong type argument in position ~A: ~S"
                 (list 1 thunk) (list thunk)))
  (make-struct/no-tail %promise-vtable (%make-box (cons #f thunk))))
(define (promise? x) (and (struct? x) (eq? (struct-vtable x) %promise-vtable)))
;; Threads that wait for a promise wait here, whichever it is.
(define %promise-mutex (%make-mutex))
(define %promise-change (%make-condition))
(define %promise-waiters (%make-box 0))
(define (%promise-waiters-add! n)
  (let ((old (%box-ref %promise-waiters)))
    (if (not (eq? (%box-cas! %promise-waiters old (+ old n)) old))
        (%promise-waiters-add! n))))
(define (%promise-set! box state)
  (%box-set! box state)
  (if (not (eq? (%box-ref %promise-waiters) 0))
      (begin
        (%lock %promise-mutex)
        (%broadcast %promise-change)
        (%unlock %promise-mutex))))
(define (%promise-wait box state)
  (dynamic-wind
    (lambda () (%lock %promise-mutex) (%promise-waiters-add! 1))
    (lambda ()
      ;; (After the count: `%promise-set!' looks at it after the state.)
      (if (eq? (%box-ref box) state)
          (%wait %promise-change %promise-mutex)))
    (lambda () (%promise-waiters-add! -1) (%unlock %promise-mutex))))
(define (%promise-run box thunk)
  (let* ((v (thunk))
         (state (%box-ref box)))
    ;; The thunk may have forced the promise: the first value stays.
    (if (eq? (car state) #t)
        (cdr state)
        (begin (%promise-set! box (cons #t v)) v))))
(define (force p)
  (if (not (promise? p))
      (scm-error 'wrong-type-arg "force" "Wrong type argument in position ~A: ~S"
                 (list 1 p) (list p)))
  (let ((box (struct-ref p 0)))
    (let retry ()
      (let* ((state (%box-ref box))
             (owner (car state)))
        (cond
         ((eq? owner #t) (cdr state))
         ((eq? owner #f)
          (let ((running (cons (current-thread) (cdr state))))
            (if (eq? (%box-cas! box state running) state)
                (dynamic-wind
                  (lambda () #f)
                  (lambda () (%promise-run box (cdr state)))
                  ;; Left without a value: another thread may start it.
                  (lambda () (if (eq? (%box-ref box) running) (%promise-set! box state))))
                (retry))))
         ((eq? owner (current-thread)) (%promise-run box (cdr state)))
         (else (%promise-wait box state) (retry)))))))

(define (with-fluids* fluids values thunk)
  (if (null? fluids)
      (thunk)
      (with-fluid* (car fluids) (car values)
        (lambda () (with-fluids* (cdr fluids) (cdr values) thunk)))))
(define (with-fluid* fluid value thunk)
  (with-fluids ((fluid value)) (thunk)))
;; continuations.c: PROC returns exactly once.  No continuation is
;; invoked across the barrier, and an exception is reported on the error
;; port of the caller and becomes #f.
(define (with-continuation-barrier proc)
  (let ((port (current-error-port)))
    (%push-barrier!)
    (let ((result
           (catch #t proc
             (lambda (key . args)
               (if (eq? key 'quit) (primitive-exit (%rvm-quit-status args)))
               (print-exception (current-error-port) #f key args)
               #f)
             (lambda (key . args)
               (if (not (eq? key 'quit)) (print-exception port #f key args))))))
      (%dynstack-pop!)
      result)))
;; A C callback (procedure->pointer; `callback' in runtime/foreign.rs)
;; runs PROC here.  C frames cannot be unwound: a throw is caught and
;; handed back as (key . args), and the foreign call that C returns to
;; throws it; a continuation cannot be invoked across the barrier.
(define (%ffi-callback proc args)
  (%push-barrier!)
  (let ((result (catch #t
                  (lambda () (vector (apply proc args)))
                  (lambda key+args key+args))))
    (%dynstack-pop!)
    result))

;; Work after a collection, in the middle of any program: its errors are its
;; own.  An async waits for its end, or what the async throws would go too.
(define (%clean-up thunk)
  (call-with-blocked-asyncs
   (lambda () (catch #t thunk (lambda _ #f)))))

;; Ports that were collected open are closed, which flushes them
;; (finalize_port in ports.c).
(define (%close-dead-ports)
  (let ((p (%dead-port-pop!)))
    (when p
      (%clean-up (lambda () (close-port p)))
      (%close-dead-ports))))

;; `open-file' found no free descriptor.
(define (%rvm-open-collecting prim about . args)
  (gc)
  (%close-dead-ports)
  (apply %open-file args))

;; Asyncs (async.c; rvm/src/runtime/asyncs.rs).  The interpreter calls
;; `%rvm-run-asyncs' between two instructions of the interrupted
;; procedure; whatever it returns is dropped.  One async is taken at a
;; time, so that the others stay queued when one leaves non-locally.
;; An async that leaves non-locally never comes back here: on the way
;; out, the ones still queued are announced again for the next poll
;; (spec/Asyncs.tla, BodyEscape).  The compiler inlines the guard and
;; `%rvm-run-async', so a handler is called from the runner's own frame,
;; the one frame between it and the code it interrupted (Guile has one
;; too, and (statprof) cuts it).
;; libguile/exceptions.c, scm_report_out_of_memory.
(define (%rvm-out-of-memory)
  (throw 'out-of-memory #f "Out of memory" #f #f))
;; Out of a cancelled fork: to the prompt of `%run-stolen'. Not a throw,
;; which the fork's own code could catch.
(define %task-prompt (list 'task))
(define (%task-escape) (%rvm-abort-to-prompt %task-prompt))
(define (%rvm-run-async next)
  (cond ((procedure? next) (next))
        ((eq? next 'gc) (%close-dead-ports) (run-hook after-gc-hook))
        ;; The fork this thread runs was cancelled (rvm/src/runtime/tasks.rs):
        ;; its run ends here; nobody waits for its result.
        ((eq? next 'task-cancel) (if (%task-interrupt?) (%task-escape)))
        ;; Over the limit of call-with-heap-allocation-limit.
        ((eq? next 'out-of-memory) (%rvm-out-of-memory))
        (else
         (let ((handler (vector-ref %signal-handlers next)))
           (if (and (pair? handler) (procedure? (car handler)))
               ((car handler) next))))))
(define (%rvm-run-asyncs)
  (let ((next (%rvm-next-async)))
    (if next
        (let ((returned #f))
          (dynamic-wind
            noop
            (lambda () (%rvm-run-async next) (set! returned #t))
            (lambda () (if (not returned) (%rvm-block-asyncs! 0))))
          (%rvm-run-asyncs)))))
;; An async for the calling thread runs before the mark returns: Guile
;; runs it at the next tick, and its primitives tick where compiled code
;; here has no poll (threads.test, "asyncs are still working").
(define* (system-async-mark thunk #:optional (thread #nil))
  (if (eq? thread #nil)
      (begin (%system-async-mark thunk) (%rvm-run-asyncs))
      (begin (%system-async-mark thunk thread)
             (if (eq? thread (current-thread)) (%rvm-run-asyncs)))))
;; An interruptible primitive that stopped waiting for an async: run it,
;; then call the primitive again.
(define (%rvm-interrupted prim about . args)
  (%rvm-run-asyncs)
  (apply prim args))
;; The same for one that did a part of its work: REST is the call that does
;; the other half (asyncs.rs, `resume').
(define (%rvm-resume prim rest . args)
  (%rvm-run-asyncs)
  (apply (car rest) (cdr rest)))
(define (call-with-blocked-asyncs thunk)
  (dynamic-wind
    (lambda () (%rvm-block-asyncs! 1))
    thunk
    (lambda () (%rvm-block-asyncs! -1))))
(define (call-with-unblocked-asyncs thunk)
  (if (zero? (%rvm-block-asyncs! 0))
      (scm-error 'misc-error "call-with-unblocked-asyncs"
                 "asyncs already unblocked" '() #f))
  (%rvm-with-asyncs 1 thunk))
;; Undo DEPTH blocks around THUNK, and the guard of a `dynamic-wind' if it
;; is called in one: the entry with #t (Context::in_guard).
(define (%rvm-with-asyncs depth thunk)
  (dynamic-wind
    (lambda () (%rvm-block-asyncs! (- depth)))
    (lambda ()
      ((@@ primitive wind) #f #t)
      (call-with-values thunk
        (lambda vals
          ((@@ primitive unwind))
          (apply values vals))))
    (lambda () (%rvm-block-asyncs! depth))))
;; unistd sleeps end early when an async is pending, and run it.
(define (sleep n)
  (let ((left (%sleep n)))
    (%rvm-run-asyncs)
    left))
(define (usleep n)
  (let ((left (%usleep n)))
    (%rvm-run-asyncs)
    left))
(define (pause)
  (%pause)
  (%rvm-run-asyncs))
(define (noop . args) (if (pair? args) (car args) #f))
;;; Random numbers (random.c): the optional state defaults to the
;;; current value of *random-state*.
(define *random-state* (seed->random-state "URL:http://stat.fsu.edu/~geo/diehard.html"))
(define* (random n #:optional (state *random-state*)) (%random n state))
(define* (copy-random-state #:optional (state *random-state*)) (%copy-random-state state))
(define* (random:uniform #:optional (state *random-state*)) (%random:uniform state))
(define* (random:normal #:optional (state *random-state*)) (%random:normal state))
(define* (random:exp #:optional (state *random-state*)) (%random:exp state))
;; Vectors of normal deviates (random.c), over any rank-1 array.
(define (%random-vector-bounds who v)
  (if (and (array? v) (= 1 (array-rank v)))
      (let ((d (car (array-dimensions v))))
        (if (pair? d) d (list 0 (- d 1))))
      (scm-error 'wrong-type-arg who "Wrong type argument in position ~A (expecting ~A): ~S"
                 (list 1 "rank 1 array" v) (list v))))
;; Fill V with normal deviates, then scale it by (SCALE sum-of-squares).
(define (%random-vector! who v state scale)
  (let* ((b (%random-vector-bounds who v)) (lo (car b)) (hi (cadr b)))
    (let lp ((i lo) (sum 0.0))
      (if (<= i hi)
          (let ((x (%random:normal state)))
            (array-set! v x i)
            (lp (+ i 1) (+ sum (* x x))))
          (let ((c (scale sum (+ 1 (- hi lo)))))
            (if c
                (let lp ((i lo))
                  (when (<= i hi)
                    (array-set! v (* c (array-ref v i)) i)
                    (lp (+ i 1))))))))))
(define* (random:normal-vector! v #:optional (state *random-state*))
  (%random-vector! "random:normal-vector!" v state (lambda (sum n) #f)))
(define* (random:hollow-sphere! v #:optional (state *random-state*))
  (%random-vector! "random:hollow-sphere!" v state (lambda (sum n) (/ 1.0 (sqrt sum)))))
(define* (random:solid-sphere! v #:optional (state *random-state*))
  (%random-vector! "random:solid-sphere!" v state
                   (lambda (sum n) (/ (expt (%random:uniform state) (/ 1.0 n)) (sqrt sum)))))

;; A guardian is an applicable struct (an applicable smob in guardians.c).
(define %guardian-vtable
  (make-struct/no-tail
   <applicable-struct-vtable> 'pwpw
   (lambda (g port)
     (let ((n (%guardian-counts (struct-ref g 1))))
       (%put-string "#<guardian " port)
       (%put-string (number->string (object-address g) 16) port)
       (%put-string " (reachable: " port)
       (%put-string (number->string (car n)) port)
       (%put-string " unreachable: " port)
       (%put-string (number->string (cdr n)) port)
       (%put-string ")>" port)))))
(define (make-guardian)
  (let ((g (%make-guardian)))
    (make-struct/no-tail
     %guardian-vtable
     (case-lambda
       (() (%guardian-pop! g))
       ((obj) (%guardian-add! g obj))
       ((obj throw?) (%guardian-add! g obj)))
     g)))
(define (with-dynamic-state state proc)
  (%push-dynamic-state state)
  (call-with-values proc
    (lambda vals
      (%pop-dynamic-state)
      (apply values vals))))

;;; ------------------------------------------------------------------
;;; Odds and ends of posix.c, filesys.c, procprop.c, load.c, vectors.c,
;;; srfi-13.c, rdelim.c and rw.c.

(define %arity-overrides (make-weak-key-hash-table))
(define (set-procedure-minimum-arity! proc req opt rest)
  (hashq-set! %arity-overrides proc (list req opt rest))
  (if #f #f))
(define (procedure-minimum-arity proc)
  (or (hashq-ref %arity-overrides proc)
      (%procedure-minimum-arity proc)
      (and (struct? proc) (procedure? proc)
           (procedure-minimum-arity (struct-ref proc 0)))))
(define (thunk? obj)
  (and (procedure? obj)
       (let ((a (procedure-minimum-arity obj)))
         (and a (zero? (car a))))))
(define (inf) +inf.0)
(define (nan) +nan.0)

(define (%flags->mode flags)
  (let ((acc (logand flags 3)))
    (cond ((= acc 0) "r")
          ((not (zero? (logand flags O_APPEND))) (if (= acc 2) "a+" "a"))
          ((= acc 1) "w")
          (else "r+"))))
(define* (open path flags #:optional (mode #o666))
  (%rvm-fdopen (open-fdes path flags mode) (%flags->mode flags) path))
(define* (openat dir path flags #:optional (mode #o666))
  (%rvm-fdopen (open-fdes-at dir path flags mode) (%flags->mode flags) path))
(define (tmpfile)
  (let ((r (%mkstemp "/tmp/guile-XXXXXX")))
    (delete-file (cdr r))
    (%rvm-fdopen (car r) "w+" #f)))
(define (execl path . args) (%exec 'execl path #f args))
(define (execlp path . args) (%exec 'execlp path #t args))
(define (execle path env . args) (%exec 'execle path env args))
(define (close fd/port)
  (if (%rvm-port? fd/port) (close-port fd/port) (close-fdes fd/port)))
(define* (pipe #:optional (flags 0))
  (let ((fds (%pipe flags)))
    (cons (%rvm-fdopen (car fds) "r" #f) (%rvm-fdopen (cdr fds) "w" #f))))
(define* (mkstemp tmpl #:optional (mode "w+"))
  (let ((r (%mkstemp tmpl)))
    (%rvm-fdopen (car r) mode (cdr r))))
(define* (mkstemp! tmpl #:optional (mode "w+"))
  (let ((r (%mkstemp tmpl)))
    (string-copy! tmpl 0 (cdr r))
    (%rvm-fdopen (car r) mode (cdr r))))
;; fdes-finalizers.c: a descriptor with finalizers is closed after they
;; ran, each with errors ignored. PRIM is `close-port' or `close-fdes'.
(define (%rvm-close-finalizing prim about x)
  (let ((fd+procs (%fdes-finalizers-take! x)))
    (for-each (lambda (f) (%clean-up (lambda () (f (car fd+procs)))))
              (cdr fd+procs))
    (prim x)))
;; The Fibers library's own C extension (rvm/src/runtime/epoll.rs); its
;; `pipe2' is `pipe' with flags.
(%register-extension! "init_fibers_epoll"
  (cons (cons 'pipe2 pipe) (%extension-bindings "init_fibers_epoll")))

(define* (parse-path path #:optional (tail '()))
  (if path
      (let lp ((parts (reverse (string-split path #\:))) (acc tail))
        (if (null? parts) acc (lp (cdr parts) (cons (car parts) acc))))
      tail))
(define* (parse-path-with-ellipsis path base)
  (let lp ((l (parse-path path)) (acc '()) (seen? #f))
    (cond ((null? l) (if seen? (reverse acc) (append (reverse acc) base)))
          ((string=? (car l) "...") (lp (cdr l) (append (reverse base) acc) #t))
          (else (lp (cdr l) (cons (car l) acc) seen?)))))
;; As search_path in load.c: a file name that has an extension takes
;; none of EXTENSIONS.
(define (search-path path filename . rest)
  ;; (EXTENSIONS [REQUIRE-EXTS?]), or the extensions themselves (1.8).
  (define listed? (and (pair? rest) (or (null? (car rest)) (pair? (car rest)))))
  (define extensions (if listed? (car rest) rest))
  (define require-exts? (and listed? (pair? (cdr rest)) (cadr rest)))
  (define (file? f)
    (and (file-exists? f) (not (eq? 'directory (stat:type (stat f))))))
  (define (has-an-ext?)
    (let lp ((e extensions))
      (and (pair? e) (or (string-suffix? (car e) filename) (lp (cdr e))))))
  (define (has-extension?)
    (let lp ((i (- (string-length filename) 1)))
      (and (>= i 0)
           (let ((c (string-ref filename i)))
             (cond ((char=? c #\.) #t)
                   ((char=? c #\/) #f)
                   (else (lp (- i 1))))))))
  (if (not (list? path))
      (scm-error 'misc-error "%search-path" "path is not a proper list: ~a" (list path) #f))
  (if (not (list? extensions))
      (scm-error 'misc-error "%search-path" "bad extensions list: ~a" (list extensions) #f))
  (cond
   ((absolute-file-name? filename)
    (and (or (not require-exts?) (has-an-ext?)) (file? filename) filename))
   ((and (has-extension?) require-exts? (not (has-an-ext?))) #f)
   (else
    (let ((exts (if (or (has-extension?) (null? extensions)) '("") extensions)))
      (let lp ((dirs path))
        (and (pair? dirs)
             (let* ((dir (car dirs))
                    (base (if (or (string-null? dir) (string-suffix? "/" dir))
                              (string-append dir filename)
                              (string-append dir "/" filename))))
               (or (let try ((e exts))
                     (and (pair? e)
                          (let ((f (string-append base (car e))))
                            (if (file? f) f (try (cdr e))))))
                   (lp (cdr dirs))))))))))

;; (ice-9 rdelim) and (ice-9 rw) builtins.
(define (%init-rdelim-builtins)
  (define* (%read-delimited! delims str gobble #:optional (port (%rvm-current-input-port))
                             (start 0) (end (string-length str)))
    (%rvm-read-delimited! delims str gobble port start end))
  (define* (%read-line #:optional (port (%rvm-current-input-port)))
    (%rvm-read-line port))
  (define* (write-line obj #:optional (port (%rvm-current-output-port)))
    (display obj port)
    (newline port))
  (%define-in-current-module! '%read-delimited! %read-delimited!)
  (%define-in-current-module! '%read-line %read-line)
  (%define-in-current-module! 'write-line write-line))
(define (%init-rw-builtins)
  (define* (read-string!/partial str #:optional (port (%rvm-current-input-port))
                                 (start 0) (end (string-length str)))
    (%rvm-read-string!/partial str port start end))
  (define* (write-string/partial str #:optional (port (%rvm-current-output-port))
                                 (start 0) (end (string-length str)))
    (%rvm-put-substring port str start end)
    (- end start))
  (%define-in-current-module! 'read-string!/partial read-string!/partial)
  (%define-in-current-module! 'write-string/partial write-string/partial))

;; (system vm loader) (loader.c): what `compile' and `compile-file' make
;; is rvm's own form ((rvm compile)), not an ELF image of Guile's.
;; (`compile-file' leaves the name of its source out, so a file that is
;; loaded this way is not followed by `,reload'.)
(define (load-compiled file)
  ((%load-code-file "load-compiled" file)))
(%register-extension!
 "scm_init_loader"
 (list (cons 'load-thunk-from-file
             (lambda (file) (%load-code-file "load-thunk-from-file" file)))
       (cons 'load-thunk-from-memory
             (lambda (bv) (%load-code "load-thunk-from-memory" bv)))
       (cons 'find-mapped-elf-image (lambda (addr) #f))
       (cons 'all-mapped-elf-images (lambda () '()))))

;; (system vm program) (programs.c).  The code of a procedure is known
;; by its address (see `%function-address' below); (system vm debug)
;; answers questions about addresses.
(%register-extension!
 "scm_init_programs"
 (list (cons 'program? (lambda (x) (and (procedure? x) (not (struct? x)))))
       (cons 'program-code (lambda (x) (%procedure-address x)))
       (cons 'primitive-code? (lambda (addr) (>= addr %primitive-base)))
       (cons 'primitive-call-ip (lambda (x) (%procedure-address x)))
       (cons 'primitive-code-name
             (lambda (addr)
               (let ((prim (and (>= addr %primitive-base)
                                (%primitive-ref (- addr %primitive-base)))))
                 (and prim (procedure-name prim)))))
       ;; Free variables are not exposed: a closure may hold raw words.
       (cons 'program-num-free-variables (lambda (x) 0))
       (cons 'program-free-variable-ref
             (lambda (x i)
               (scm-error 'out-of-range "program-free-variable-ref"
                          "Argument ~A out of range: ~S" (list 2 i) (list i))))
       (cons 'program-free-variable-set!
             (lambda (x i v)
               (scm-error 'out-of-range "program-free-variable-set!"
                          "Argument ~A out of range: ~S" (list 2 i) (list i))))))

;; (language bytecode) (instructions.c, intrinsics.c, vm.c): the tables of
;; Guile 3.0.12, dumped from stock Guile.  Guile`s assembler and
;; disassembler load with them; rvm never runs Guile bytecode.
(define %guile-instruction-list (quote ((halt 0 ! X32) (instrument-entry 1 ! X32 N32) (instrument-loop 2 ! X32 N32) (call 3 ! X8_F24 X8_C24) (call-label 4 ! X8_F24 X8_C24 L32) (tail-call 5 ! X32) (tail-call-label 6 ! X32 L32) (return-values 7 ! X32) (receive 8 <- X8_F12_F12 X8_C24) (receive-values 9 ! X8_F24 B1_X7_C24) (assert-nargs-ee 10 ! X8_C24) (assert-nargs-ge 11 ! X8_C24) (assert-nargs-le 12 ! X8_C24) (assert-nargs-ee/locals 13 ! X8_C12_C12) (arguments<=? 14 ! X8_C24) (positional-arguments<=? 15 ! X8_C24 X8_C24) (bind-kwargs 16 ! X8_C24 C8_C24 X8_C24 N32) (bind-rest 17 <- X8_F24) (alloc-frame 18 ! X8_C24) (reset-frame 19 ! X8_C24) (mov 20 <- X8_S12_S12) (long-mov 21 <- X8_S24 X8_S24) (long-fmov 22 <- X8_F24 X8_F24) (push 23 ! X8_S24) (pop 24 <- X8_S24) (drop 25 ! X8_C24) (shuffle-down 26 ! X8_F12_F12) (expand-apply-argument 27 ! X32) (subr-call 28 ! X8_C24) (foreign-call 29 ! X8_C12_C12) (continuation-call 30 ! X8_C24) (compose-continuation 31 ! X8_C24) (capture-continuation 32 <- X8_S24) (abort 33 ! X32) (prompt 34 ! X8_S24 B1_X7_F24 X8_L24) (builtin-ref 35 <- X8_S12_C12) (throw 36 ! X8_S12_S12) (throw/value 37 ! X8_S24 N32) (throw/value+data 38 ! X8_S24 N32) (handle-interrupts 39 ! X32) (return-from-interrupt 40 ! X32) (call-thread 41 ! X32 C32) (call-thread-scm 42 ! X8_S24 C32) (call-thread-scm-scm 43 ! X8_S12_S12 C32) (call-scm-sz-u32 44 ! X8_S8_S8_S8 C32) (call-scm<-thread 45 <- X8_S24 C32) (call-s64<-scm 46 <- X8_S12_S12 C32) (call-scm<-u64 47 <- X8_S12_S12 C32) (call-scm<-s64 48 <- X8_S12_S12 C32) (call-scm<-scm 49 <- X8_S12_S12 C32) (call-f64<-scm 50 <- X8_S12_S12 C32) (call-u64<-scm 51 <- X8_S12_S12 C32) (call-scm<-scm-scm 52 <- X8_S8_S8_S8 C32) (call-scm<-scm-uimm 53 <- X8_S8_S8_C8 C32) (call-scm<-thread-scm 54 <- X8_S12_S12 C32) (call-scm<-scm-u64 55 <- X8_S8_S8_S8 C32) (make-short-immediate 56 <- X8_S8_I16) (make-long-immediate 57 <- X8_S24 I32) (make-long-long-immediate 58 <- X8_S24 A32 B32) (make-non-immediate 59 <- X8_S24 N32) (load-label 60 <- X8_S24 L32) (load-f64 61 <- X8_S24 AF32 BF32) (load-u64 62 <- X8_S24 AU32 BU32) (load-s64 63 <- X8_S24 AS32 BS32) (current-thread 64 <- X8_S24) (allocate-words 65 <- X8_S12_S12) (allocate-words/immediate 66 <- X8_S12_C12) (scm-ref 67 <- X8_S8_S8_S8) (scm-set! 68 ! X8_S8_S8_S8) (scm-ref/tag 69 <- X8_S8_S8_C8) (scm-set!/tag 70 ! X8_S8_C8_S8) (scm-ref/immediate 71 <- X8_S8_S8_C8) (scm-set!/immediate 72 ! X8_S8_C8_S8) (word-ref 73 <- X8_S8_S8_S8) (word-set! 74 ! X8_S8_S8_S8) (word-ref/immediate 75 <- X8_S8_S8_C8) (word-set!/immediate 76 ! X8_S8_C8_S8) (pointer-ref/immediate 77 <- X8_S8_S8_C8) (pointer-set!/immediate 78 ! X8_S8_C8_S8) (tail-pointer-ref/immediate 79 <- X8_S8_S8_C8) (atomic-scm-ref/immediate 80 <- X8_S8_S8_C8) (atomic-scm-set!/immediate 81 ! X8_S8_C8_S8) (atomic-scm-swap!/immediate 82 <- X8_S24 X8_S24 C8_S24) (atomic-scm-compare-and-swap!/immediate 83 <- X8_S24 X8_S24 C8_S24 X8_S24) (static-ref 84 <- X8_S24 R32) (static-set! 85 ! X8_S24 LO32) (static-patch! 86 ! X32 LO32 L32) (tag-char 87 <- X8_S12_S12) (untag-char 88 <- X8_S12_S12) (tag-fixnum 89 <- X8_S12_S12) (untag-fixnum 90 <- X8_S12_S12) (uadd 91 <- X8_S8_S8_S8) (usub 92 <- X8_S8_S8_S8) (umul 93 <- X8_S8_S8_S8) (uadd/immediate 94 <- X8_S8_S8_C8) (usub/immediate 95 <- X8_S8_S8_C8) (umul/immediate 96 <- X8_S8_S8_C8) (ulogand 97 <- X8_S8_S8_S8) (ulogior 98 <- X8_S8_S8_S8) (ulogsub 99 <- X8_S8_S8_S8) (ulogxor 100 <- X8_S8_S8_S8) (ursh 101 <- X8_S8_S8_S8) (srsh 102 <- X8_S8_S8_S8) (ulsh 103 <- X8_S8_S8_S8) (ursh/immediate 104 <- X8_S8_S8_C8) (srsh/immediate 105 <- X8_S8_S8_C8) (ulsh/immediate 106 <- X8_S8_S8_C8) (fadd 107 <- X8_S8_S8_S8) (fsub 108 <- X8_S8_S8_S8) (fmul 109 <- X8_S8_S8_S8) (fdiv 110 <- X8_S8_S8_S8) (u64=? 111 ! X8_S12_S12) (u64<? 112 ! X8_S12_S12) (s64<? 113 ! X8_S12_S12) (s64-imm=? 114 ! X8_S12_Z12) (u64-imm<? 115 ! X8_S12_C12) (imm-u64<? 116 ! X8_S12_C12) (s64-imm<? 117 ! X8_S12_Z12) (imm-s64<? 118 ! X8_S12_Z12) (f64=? 119 ! X8_S12_S12) (f64<? 120 ! X8_S12_S12) (=? 121 ! X8_S12_S12) (heap-numbers-equal? 122 ! X8_S12_S12) (<? 123 ! X8_S12_S12) (immediate-tag=? 124 ! X8_S24 C16_C16) (heap-tag=? 125 ! X8_S24 C16_C16) (eq? 126 ! X8_S12_S12) (j 127 ! X8_L24) (jl 128 ! X8_L24) (je 129 ! X8_L24) (jnl 130 ! X8_L24) (jne 131 ! X8_L24) (jge 132 ! X8_L24) (jnge 133 ! X8_L24) (u8-ref 134 <- X8_S8_S8_S8) (u16-ref 135 <- X8_S8_S8_S8) (u32-ref 136 <- X8_S8_S8_S8) (u64-ref 137 <- X8_S8_S8_S8) (u8-set! 138 ! X8_S8_S8_S8) (u16-set! 139 ! X8_S8_S8_S8) (u32-set! 140 ! X8_S8_S8_S8) (u64-set! 141 ! X8_S8_S8_S8) (s8-ref 142 <- X8_S8_S8_S8) (s16-ref 143 <- X8_S8_S8_S8) (s32-ref 144 <- X8_S8_S8_S8) (s64-ref 145 <- X8_S8_S8_S8) (s8-set! 146 ! X8_S8_S8_S8) (s16-set! 147 ! X8_S8_S8_S8) (s32-set! 148 ! X8_S8_S8_S8) (s64-set! 149 ! X8_S8_S8_S8) (f32-ref 150 <- X8_S8_S8_S8) (f64-ref 151 <- X8_S8_S8_S8) (f32-set! 152 ! X8_S8_S8_S8) (f64-set! 153 ! X8_S8_S8_S8) (bind-optionals 154 <- X8_F24) (call-f64<-f64 155 <- X8_S12_S12 C32) (call-f64<-f64-f64 156 <- X8_S8_S8_S8 C32) (allocate-pointerless-words 157 <- X8_S12_S12) (allocate-pointerless-words/immediate 158 <- X8_S12_C12) (s64->f64 159 <- X8_S12_S12) (call-scm-scm 160 ! X8_S12_S12 C32) (call-scm-scm-scm 161 ! X8_S8_S8_S8 C32) (call-scm-uimm-scm 162 ! X8_S8_C8_S8 C32) (jtable 163 ! X8_S24 V32_X8_L24) (make-immediate 164 <- X8_S8_ZI16) (eq-immediate? 165 ! X8_S8_ZI16) (call-scm<-scmn-scmn 166 <- X8_S24 N32 N32 C32) (unreachable 167 ! X32) (ulogand/immediate 168 <- X8_S8_S8_C8) (fneg 169 <- X8_S12_S12))))
(define %guile-intrinsic-list (quote ((utf8->string . 117) (string-utf8-length . 116) (string->utf8 . 115) (symbol->string . 114) (lookup-bound-private . 113) (lookup-bound-public . 112) (lookup-bound . 111) (lookup . 110) ($struct-set!/immediate . 109) ($struct-ref/immediate . 108) ($struct-set! . 107) ($struct-ref . 106) ($struct-vtable . 105) ($allocate-struct . 104) ($vector-set!/immediate . 103) ($vector-ref/immediate . 102) ($vector-set! . 101) ($vector-ref . 100) ($vector-length . 99) ($variable-set! . 98) ($variable-ref . 97) ($set-cdr! . 96) ($set-car! . 95) ($cdr . 94) ($car . 93) (s64->f64 . 92) (inexact . 91) (allocate-pointerless-words/freelist . 90) (allocate-pointerless-words . 89) (fatan2 . 88) (fatan . 87) (facos . 86) (fasin . 85) (ftan . 84) (fcos . 83) (fsin . 82) (fceiling . 81) (ffloor . 80) (atan2 . 79) (atan . 78) (acos . 77) (asin . 76) (tan . 75) (cos . 74) (sin . 73) (ceiling . 72) (floor . 71) (fsqrt . 70) (fabs . 69) (sqrt . 68) (abs . 67) (allocate-words/freelist . 66) (%handle-interrupt-code . 65) (unpack-values-object . 64) (push-prompt . 63) (current-module . 62) (allocate-words . 61) (get-callee-vcode . 60) (wrong-number-of-values . 59) (not-enough-values . 58) (no-values . 57) (wrong-num-args . 56) (throw/value+data . 55) (throw/value . 54) (throw . 53) (abort-to-prompt . 52) (expand-apply-argument . 51) (compose-continuation . 50) (capture-continuation . 49) (reinstate-continuation! . 48) (foreign-call . 47) (push-interrupt-frame . 46) (bind-kwargs . 45) (compute-kwargs-npositional . 44) (cons-rest . 43) (expand-stack . 42) (define! . 41) (module-variable . 40) (resolve-module . 39) (=? . 38) (<? . 37) (heap-numbers-equal? . 36) (rsh/immediate . 35) (lsh/immediate . 34) (rsh . 33) (lsh . 32) (pop-dynamic-state . 31) (push-dynamic-state . 30) (fluid-set! . 29) (fluid-ref . 28) (pop-fluid . 27) (push-fluid . 26) (unwind . 25) (wind . 24) (logsub . 23) (s64->scm . 22) (u64->scm . 21) (scm->s64 . 20) (scm->u64/truncate . 19) (scm->u64 . 18) (scm->f64 . 17) (class-of . 16) (symbol->keyword . 15) (string->symbol . 14) (string->number . 13) (string-set! . 12) (logxor . 11) (logior . 10) (logand . 9) (mod . 8) (rem . 7) (quo . 6) (div . 5) (mul . 4) (sub/immediate . 3) (sub . 2) (add/immediate . 1) (add . 0))))
(define %guile-builtins (quote #(apply values abort-to-prompt call-with-values call-with-current-continuation)))
(%register-extension!
 "scm_init_instructions"
 (list (cons 'instruction-list (lambda () %guile-instruction-list))))
(%register-extension!
 "scm_init_intrinsics"
 (list (cons 'intrinsic-list (lambda () %guile-intrinsic-list))))
(%register-extension!
 "scm_init_vm_builtins"
 (list (cons 'builtin-name->index
             (lambda (name)
               (let lp ((i 0))
                 (cond ((= i (vector-length %guile-builtins)) #f)
                       ((eq? (vector-ref %guile-builtins i) name) i)
                       (else (lp (+ i 1)))))))
       (cons 'builtin-index->name
             (lambda (i)
               (and (exact-integer? i) (<= 0 i) (< i (vector-length %guile-builtins))
                    (vector-ref %guile-builtins i))))))

;; (system vm vm) (vm.c): no hooks, one engine, no trace levels.
;; VM hooks (vm.c).  A thread's hooks are four lists of procedures:
;; apply, return, next, abort.  While its trace level is positive the
;; debug engine (rvm/src/interp/run.rs) stops before an instruction that
;; has hooks to run and calls `%rvm-run-hooks' with the events (bits 1
;; apply, 2 return, 4 next, 8 abort, 16 a breakpoint); hooks run with the level at 0, and
;; it is put back when this returns.  A hook gets the live frame, which
;; is valid until the hook returns.  Next and
;; abort hooks run once per CPS label, not per instruction: that is
;; where the collector knows the frame.
(define %vm-hooks (make-thread-local-fluid #f))
(define (%vm-hook-lists)
  (or (fluid-ref %vm-hooks)
      (let ((v (make-vector 4 '()))) (fluid-set! %vm-hooks v) v)))
(define (%vm-change-hook! who i f add?)
  (if (not (procedure? f))
      (scm-error 'wrong-type-arg who "Wrong type argument in position ~A: ~S"
                 (list 1 f) (list f)))
  (let ((v (%vm-hook-lists)))
    (vector-set! v i (let ((rest (delq f (vector-ref v i))))
                       (if add? (cons f rest) rest)))
    (%vm-set-hooks! (+ (if (null? (vector-ref v 0)) 0 1)
                       (if (null? (vector-ref v 1)) 0 2)
                       (if (null? (vector-ref v 2)) 0 4)
                       (if (null? (vector-ref v 3)) 0 8)))))
(define (%rvm-run-hooks events)
  (if (not (eq? events 0))
      (let* ((k (%vm-hook-frame))
             (frame (%frame k k))
             (v (%vm-hook-lists)))
        (define (run bit i)
          (if (logtest events bit)
              (for-each (lambda (f) (f frame)) (vector-ref v i))))
        (run 8 3) (run 1 0) (run 4 2) (run 2 1)
        (if (logtest events 16) (%at-stop frame))))
  (%rvm-run-asyncs))
(%register-extension!
 "scm_init_vm"
 (list (cons 'call-with-vm (lambda (proc . args) (apply proc args)))
       ;; THUNK runs with LIMIT more words of stack; running out calls
       ;; HANDLER where it happened, with the previous limit back in
       ;; place for its extent, behind a continuation barrier (vm.c calls
       ;; it from C).  A handler that returns must return a new limit;
       ;; the overflow is then raised as an error all the same.
       (cons 'call-with-stack-overflow-handler
             (lambda (limit thunk handler)
               (define (check who x)
                 (unless (exact-integer? x)
                   (scm-error 'wrong-type-arg who
                              "Wrong type argument in position ~A: ~S"
                              (list 1 x) (list x)))
                 (unless (and (> x 0) (< x (ash 1 62)))
                   (scm-error 'out-of-range who
                              "Value out of range: ~S" (list x) (list x))))
               (check "call-with-stack-overflow-handler" limit)
               ;; The handler is in place before the limit is: with a
               ;; small limit, the call of THUNK is what overflows.
               (let ((old #f))
                 (with-throw-handler 'stack-overflow
                   (lambda ()
                     (dynamic-wind
                       (lambda () (set! old (%rvm-limit-stack! limit)))
                       thunk
                       (lambda () (%rvm-restore-stack-limit! old))))
                   (lambda args
                     (let ((mine #f))
                       (dynamic-wind
                         (lambda () (set! mine (%rvm-restore-stack-limit! old)))
                         (lambda ()
                           (%push-barrier!)
                           (let ((more (handler)))
                             (%dynstack-pop!)
                             (check "call-with-stack-overflow-handler" more)))
                         (lambda () (%rvm-restore-stack-limit! mine)))))))))
       ;; THUNK runs while the calling thread may allocate LIMIT more
       ;; bytes of heap (gc-malloc.c); going over raises `out-of-memory'
       ;; at the thread's next poll (an async), or as THUNK returns.
       ;; Counted in the blocks the thread takes, as Guile counts its
       ;; free lists.
       (cons 'call-with-heap-allocation-limit
             (lambda (limit thunk)
               (unless (and (exact-integer? limit) (>= limit 0))
                 (scm-error 'out-of-range "call-with-heap-allocation-limit"
                            "Value out of range: ~S" (list limit) (list limit)))
               (let* ((saved #f)
                      (over? #f)
                      (value (dynamic-wind
                               (lambda ()
                                 (set! saved (%rvm-push-allocation-limit! limit)))
                               thunk
                               (lambda ()
                                 (set! over? (%rvm-pop-allocation-limit! saved))))))
                 (if over?
                     (%rvm-out-of-memory)
                     value))))
       (cons 'vm-trace-level %vm-trace-level)
       (cons 'set-vm-trace-level! %vm-set-trace-level!)
       (cons 'vm-engine (lambda () %vm-engine))
       (cons 'set-vm-engine! (lambda (e) (set! %vm-engine e)))
       (cons 'set-default-vm-engine! (lambda (e) (set! %vm-engine e)))
       (cons 'vm-add-apply-hook! (lambda (f) (%vm-change-hook! "vm-add-apply-hook!" 0 f #t)))
       (cons 'vm-add-return-hook! (lambda (f) (%vm-change-hook! "vm-add-return-hook!" 1 f #t)))
       (cons 'vm-add-next-hook! (lambda (f) (%vm-change-hook! "vm-add-next-hook!" 2 f #t)))
       (cons 'vm-add-abort-hook! (lambda (f) (%vm-change-hook! "vm-add-abort-hook!" 3 f #t)))
       (cons 'vm-remove-apply-hook! (lambda (f) (%vm-change-hook! "vm-remove-apply-hook!" 0 f #f)))
       (cons 'vm-remove-return-hook! (lambda (f) (%vm-change-hook! "vm-remove-return-hook!" 1 f #f)))
       (cons 'vm-remove-next-hook! (lambda (f) (%vm-change-hook! "vm-remove-next-hook!" 2 f #f)))
       (cons 'vm-remove-abort-hook! (lambda (f) (%vm-change-hook! "vm-remove-abort-hook!" 3 f #f)))))

;; sigaction (scmsigs.c).  A Scheme handler runs as an async of the
;; thread that installed it (or of THREAD); the vector keeps
;; (handler . flags) for each signal that has one.
(define %signal-handlers (make-vector 65 #f))
(define* (sigaction signum #:optional (handler #nil) (flags 0)
                    (thread (current-thread)))
  (if (not (and (exact-integer? signum) (< 0 signum 65)))
      (scm-error 'out-of-range "sigaction" "Argument ~A out of range: ~S"
                 (list 1 signum) (list signum)))
  (if (not (or (eq? handler #nil) (not handler) (procedure? handler)
               (and (exact-integer? handler)
                    (or (= handler SIG_DFL) (= handler SIG_IGN)))))
      (scm-error 'out-of-range "sigaction" "Argument ~A out of range: ~S"
                 (list 2 handler) (list handler)))
  (let* ((old (if (eq? handler #nil)
                  (%sigaction signum)
                  (%sigaction signum (if (procedure? handler) #t handler)
                              flags thread)))
         (old-handler (vector-ref %signal-handlers signum)))
    (if (not (eq? handler #nil))
        (begin
          (vector-set! %signal-handlers signum
                       (and (procedure? handler) (cons handler flags)))
          ;; A signal that arrived under the old handler is the old
          ;; handler's, not the new one's (docs/guile-bugs.md, G41).
          (if (and (%take-signal! signum) old-handler)
              (system-async-mark (lambda () ((car old-handler) signum))))))
    (cons (if (eq? (car old) #t) (car old-handler) (car old))
          (cdr old))))
(define (restore-signals)
  (let lp ((i 1))
    (if (< i 65)
        (begin
          (if (vector-ref %signal-handlers i)
              (sigaction i #f))
          (lp (+ i 1))))))

;; Stacks and frames (stacks.c, frames.c).  A stack is a continuation,
;; that is a copy of the stack words, its id, the headers of all the frames
;; there (a vector) and which of them are the stack's, from and to.  A
;; frame is that continuation, the index of the header its callee wrote
;; (the return address there says where the frame stopped) and what
;; `%frame-data' says of it: #(kind function pc fp nlocals)
;; (rvm/src/interp/frames.rs).  Frames of both tiers look the same.
(define %frame-vtable (make-vtable "pwpw"))
(define %stack-vtable (make-vtable "pwpwpwpwpw"))
(struct-set! %frame-vtable vtable-index-printer
             (lambda (f port)
               (display "#<frame " port)
               (display (number->string (frame-address f) 16) port)
               (display " " port)
               (display (frame-procedure-name f) port)
               (display ">" port)))
(define (frame? x) (and (struct? x) (eq? (struct-vtable x) %frame-vtable)))
(define (stack? x) (and (struct? x) (eq? (struct-vtable x) %stack-vtable)))
(define (%frame k h)
  (and (%frame-data k h) (make-struct/no-tail %frame-vtable k h)))
(define (%check-stack who s)
  (if (not (stack? s))
      (scm-error 'wrong-type-arg who
                 "Wrong type argument in position ~A (expecting ~A): ~S"
                 (list 1 "stack" s) (list s))))
(define (%frame-field who f i)
  (if (not (frame? f))
      (scm-error 'wrong-type-arg who
                 "Wrong type argument in position ~A (expecting ~A): ~S"
                 (list 1 "frame" f) (list f)))
  (vector-ref (%frame-data (struct-ref f 0) (struct-ref f 1)) i))
(define (%frame-primitive? f) (eq? (%frame-field "frame-procedure-name" f 0) 'primitive))
;; Code addresses, as the debug tools know them: a function's code
;; starts at its id times 2^24, and its instructions count from there;
;; a primitive is one address above every function.
(define %primitive-base (ash 1 56))
(define (%function-address id pc) (+ (* id 16777216) pc))
(define (%procedure-address proc)
  (let ((id (%procedure-function proc)))
    (cond (id (%function-address id 0))
          ((%primitive-index proc) => (lambda (i) (+ %primitive-base i)))
          (else 0))))
;; Where a frame is in its code.  A frame stopped at its entry poll has
;; its arguments bound and has run nothing else: for the debug tools it
;; is at the start of its procedure (where Guile's apply hook runs, and
;; where coverage and the profiler count a call); `%frame-code-address'
;; is where it really is, for the lookups of bindings and arities.
(define (%frame-code-address f)
  (let ((fn (%frame-field "frame-instruction-pointer" f 1)))
    (if (%frame-primitive? f)
        (%procedure-address fn)
        (%function-address fn (or (%frame-field "frame-instruction-pointer" f 2) 0)))))
;; What FRAME runs: a function id, or a primitive.
(define (%frame-function f) (%frame-field "frame-function" f 1))
;; The procedure that FRAME is a call of, or #f when nothing kept it.
(define (%frame-procedure f)
  (cond ((%frame-primitive? f) (%frame-function f))
        ((memv 0 (%frame-live-slots (struct-ref f 0) (struct-ref f 1)))
         (let ((p (%frame-local (struct-ref f 0) (struct-ref f 1) 0)))
           (and (eqv? (%procedure-function p) (%frame-function f)) p)))
        (else #f)))
(define (frame-instruction-pointer f)
  (if (eq? (%frame-field "frame-instruction-pointer" f 0) 'entry)
      (%function-address (%frame-field "frame-instruction-pointer" f 1) 0)
      (%frame-code-address f)))
(define (frame-address f) (%frame-field "frame-address" f 3))
(define (frame-stack-pointer f)
  (+ (%frame-field "frame-stack-pointer" f 3) (%frame-field "frame-stack-pointer" f 4)))
(define (frame-previous f)
  (%frame (struct-ref f 0) (%frame-field "frame-previous" f 3)))
(define (frame-dynamic-link f)
  (let ((p (frame-previous f))) (if p (frame-address p) 0)))
(define (frame-return-address f)
  (let ((p (frame-previous f))) (if p (frame-instruction-pointer p) 0)))
(define (frame-procedure-name f)
  (let ((fn (%frame-field "frame-procedure-name" f 1)))
    (if (%frame-primitive? f)
        (and (procedure? fn) (procedure-name fn))
        (%function-name fn))))
(define (frame-arguments f)
  (cdr ((module-ref (resolve-interface '(system vm frame)) 'frame-call-representation) f)))
;; (ADDRESS FILE LINE . COLUMN), or #f.
(define (frame-source f)
  (if (%frame-primitive? f)
      #f
      ((module-ref (resolve-module '(system vm program)) 'source-for-addr)
       (frame-instruction-pointer f))))
(define (%frame-num-locals f) (%frame-field "frame-num-locals" f 4))
(define (%frame-local-ref f i representation)
  (if (not (and (exact-integer? i) (<= 0 i) (< i (%frame-num-locals f))))
      (scm-error 'out-of-range "frame-local-ref" "Argument ~A out of range: ~S"
                 (list 2 i) (list i)))
  ;; A slot the stack map does not list holds nothing known: `_'.
  (if (memv i (%frame-live-slots (struct-ref f 0) (struct-ref f 1)))
      (%frame-local (struct-ref f 0) (struct-ref f 1) i)
      '_))
(%register-extension!
 "scm_init_frames_builtins"
 (list (cons 'frame-num-locals %frame-num-locals)
       (cons 'frame-local-ref %frame-local-ref)
       (cons 'frame-local-set!
             (lambda (f i v r)
               (scm-error 'misc-error "frame-local-set!"
                          "a frame is a copy of the stack: its locals cannot be set" '() #f)))
       ;; The values a frame is returning, for a return hook.
       (cons 'frame-return-values
             (lambda (f)
               (if (eq? (%frame-field "frame-return-values" f 0) 'return)
                   (map (lambda (i) (%frame-local (struct-ref f 0) (struct-ref f 1) i))
                        (iota (%frame-num-locals f)))
                   '())))))

;; (make-stack OBJ INNER-CUT OUTER-CUT ...): the frames of the calling
;; stack (OBJ is #t), of a continuation or from a frame outward, narrowed
;; by each pair of cuts (stacks.c, narrow_stack): an integer cuts that
;; many frames, a procedure up to its frame, a prompt tag up to the
;; frame that installed the prompt.
(define (make-stack obj . args)
  (let* ((k (cond ((eq? obj #t) (%capture-full))
                  ((frame? obj) (struct-ref obj 0))
                  ((%continuation? obj) obj)
                  (else (scm-error 'wrong-type-arg "make-stack"
                                   "Wrong type argument in position ~A: ~S"
                                   (list 1 obj) (list obj)))))
         (hs (%stack-frames k))
         (n (vector-length hs)))
    ;; The frames from FROM to TO (not included) are the stack.  Each is
    ;; made when it is looked at: a stack overflow leaves millions.
    (define (frame i) (%stack-frame k hs i))
    ;; The first of the frames that OK? takes, or TO.
    (define (index ok? from to)
      (let lp ((i from))
        (if (or (>= i to) (ok? i)) i (lp (+ i 1)))))
    (define (prompt-frame tag from to)
      (let ((fp (or (%stack-prompt-fp k tag)
                    (scm-error 'misc-error "make-stack"
                               "Prompt tag not found while narrowing stack" (list tag) #f))))
        (index (lambda (i) (eqv? (frame-address (frame i)) fp)) from to)))
    ;; A cut that names code: a procedure, or a pair of addresses
    ;; (`program-address-range').
    (define (code-cut? cut)
      (or (procedure? cut)
          (and (pair? cut) (exact-integer? (car cut)) (exact-integer? (cdr cut)))))
    (define (in-code? f cut)
      (cond ((pair? cut)
             (let ((ip (frame-instruction-pointer f)))
               (and (<= (car cut) ip) (< ip (cdr cut)))))
            ((%frame-primitive? f) (eq? (%frame-function f) cut))
            (else (eqv? (%frame-function f) (%procedure-function cut)))))
    (define (cut-inner from to cut)
      (cond ((code-cut? cut)
             (min to (+ 1 (index (lambda (i) (in-code? (frame i) cut)) from to))))
            ((exact-integer? cut) (min to (+ from (max cut 0))))
            (else (prompt-frame cut from to))))
    (define (cut-outer from to cut)
      (cond ((code-cut? cut)
             ;; Keep the frames inside the outermost frame of that code.
             (let lp ((i (- to 1)))
               (if (or (< i from) (in-code? (frame i) cut)) (max i from) (lp (- i 1)))))
            ((exact-integer? cut) (max from (- to (max cut 0))))
            (else (prompt-frame cut from to))))
    (let lp ((from (if (frame? obj)
                       (index (lambda (i) (eqv? (vector-ref hs i) (struct-ref obj 1))) 0 n)
                       0))
             (to n)
             (args args))
      (cond ((>= from to) #f)
            ((null? args) (make-struct/no-tail %stack-vtable k (stack-id obj) hs from to))
            (else
             (let ((from (cut-inner from to (car args)))
                   (more (cdr args)))
               (if (null? more)
                   (lp from to '())
                   (lp from (cut-outer from to (car more)) (cdr more)))))))))
(define (%stack-frame k headers i) (%frame k (vector-ref headers i)))
(define (stack-id s)
  (cond ((eq? s #t)
         ;; (ID . PROMPT-TAG), as `%start-stack' binds it.
         (let ((stacks (fluid-ref %stacks)))
           (if (pair? stacks) (car stacks) #f)))
        ((or (%continuation? s) (frame? s)) #f)
        (else (%check-stack "stack-id" s) (struct-ref s 1))))
(define (stack-length s) (%check-stack "stack-length" s) (- (struct-ref s 4) (struct-ref s 3)))
(define (stack-ref s i)
  (%check-stack "stack-ref" s)
  (if (not (and (exact-integer? i) (<= 0 i) (< i (stack-length s))))
      (scm-error 'out-of-range "stack-ref" "Argument ~A out of range: ~S"
                 (list 2 i) (list i)))
  (%stack-frame (struct-ref s 0) (struct-ref s 2) (+ i (struct-ref s 3))))

;; backtrace.c: the frames are printed by (system repl debug).
(define* (display-backtrace stack port #:optional first depth highlights)
  (%check-stack "display-backtrace" stack)
  (let* ((first (or first 0))
         (depth (or depth (cadr (memq 'depth (debug-options)))))
         (end (min (stack-length stack) (+ first depth))))
    ((module-ref (resolve-module '(system repl debug)) 'print-frames)
     (list->vector (let lp ((i first))
                     (if (< i end) (cons (stack-ref stack i) (lp (+ i 1))) '())))
     port)))
;; backtrace.c: the message of an error, as `thread-handler` and the REPL print it.
(define (display-error frame port subr message args rest)
  (if subr
      (begin (display "In procedure " port) (display subr port) (display ": " port)))
  (if message (apply simple-format port message (or args '())))
  (newline port)
  (force-output port))
(define* (backtrace #:optional highlights)
  (let ((port (%rvm-current-output-port))
        (stack (make-stack #t 1)))
    (if stack
        (begin
          (display "Backtrace:\n" port)
          (display-backtrace stack port #f #f highlights)
          (newline port)))))
(define (display-application frame . rest)
  (let ((port (if (pair? rest) (car rest) (%rvm-current-output-port))))
    (if (frame? frame)
        (begin
          (display "[" port)
          (write (cons (frame-procedure-name frame) (frame-arguments frame)) port)
          (display "]" port)
          #t)
        #f)))

;; GOOPS builtins (goops.c).  The primitives are in rvm/src/runtime/goops.rs;
;; class-of falls back to Scheme for classes made on demand.
;; A vtable that is given a name has a class from then on, or from when
;; GOOPS loads (struct.c, set-struct-vtable-name!; goops.c,
;; create_struct_classes).
(define %named-vtables (make-weak-key-hash-table))
(hashq-set! %named-vtables <standard-vtable> #t)
(hashq-set! %named-vtables <applicable-struct-vtable> #t)
(hashq-set! %named-vtables <applicable-struct-with-setter-vtable> #t)
(define %vtable-named! #f)
(define set-struct-vtable-name!
  (let ((set-name! set-struct-vtable-name!))
    (lambda (vtable name)
      (set-name! vtable name)
      (hashq-set! %named-vtables vtable #t)
      (if %vtable-named! (%vtable-named! vtable)))))
(%register-extension!
 "scm_init_goops_builtins"
 (let ()
   (define goops-module #f)
   (define port-classes (make-hash-table))
   (define smob-classes (make-hash-table))
   (define (lookup name) (module-ref goops-module name))
   (define (standard-class meta name supers)
     ((lookup 'make-standard-class) meta name supers '()))
   (define (class-for-vtable vt)
     (let* ((name (struct-vtable-name vt))
            (name (if (symbol? name) (symbol-append '< name '>) '<>))
            (flags (struct-ref/unboxed vt 1))
            (class
             (cond
              ((logtest flags 32)
               (standard-class (lookup '<applicable-struct-with-setter-class>) name
                               (list (lookup '<applicable-struct-with-setter>))))
              ((logtest flags 8)
               (standard-class (lookup '<applicable-struct-class>) name
                               (list (lookup '<applicable-struct>))))
              (else (standard-class (lookup '<class>) name (list (lookup '<top>)))))))
       (%set-vtable-class! vt class)
       class))
   (define (port-class name dir)
     (let ((v (or (hash-ref port-classes name)
                  (let* ((meta (lookup '<class>))
                         (sym (lambda (suffix) (string->symbol (string-append "<" name suffix))))
                         (base (standard-class meta (sym "-port>") (list (lookup '<port>))))
                         (v (vector
                             (standard-class meta (sym "-input-port>")
                                             (list base (lookup '<input-port>)))
                             (standard-class meta (sym "-output-port>")
                                             (list base (lookup '<output-port>)))
                             (standard-class meta (sym "-input-output-port>")
                                             (list base (lookup '<input-output-port>))))))
                    (hash-set! port-classes name v)
                    v))))
       (vector-ref v dir)))
   (define (class-of-slow x)
     (let ((key (%rvm-class-key x)))
       (cond
        ((not key) (lookup '<unknown>))
        ((eq? (car key) 'struct)
         (let ((vt (cadr key)))
           (if (logtest (struct-ref/unboxed vt 1) 512)
               ((lookup 'class-of-obsolete-indirect-instance) x)
               (class-for-vtable vt))))
        ((eq? (car key) 'port) (port-class (cadr key) (caddr key)))
        (else
         (let ((name (cadr key)))
           (or (hash-ref smob-classes name)
               (let ((c (standard-class (lookup '<class>)
                                        (string->symbol (string-append "<" name ">"))
                                        (list (lookup '<top>)))))
                 (hash-set! smob-classes name c)
                 c)))))))
   (define (%goops-early-init)
     (set! goops-module (current-module))
     (%set-class-of-slow! (lambda (prim about x) (class-of-slow x)))
     (%goops-set-classes! (map lookup (%goops-class-names)))
     ;; goops.c creates these eagerly; goops.scm finds them by name.
     (for-each
      (lambda (e)
        (hash-set! smob-classes (car e)
                   (standard-class (lookup '<class>) (cadr e)
                                   (list (lookup (if (null? (cddr e)) '<top> (caddr e)))))))
      '(("promise" <promise>) ("thread" <thread>) ("mutex" <mutex>)
        ("condition-variable" <condition-variable>) ("regexp" <regexp>)
        ("hook" <hook>) ("random-state" <random-state>)
        ("directory-stream" <directory>) ("char-set" <character-set>)
        ("guardian" <guardian> <applicable>) ("macro" <macro>) ("stack" <stack>)
        ;; A record type in Guile's (ice-9 futures).
        ("future" <<future>>)))
     ;; Types that are smobs in libguile and structs of a kernel vtable here.
     (let ((kernel `((,%promise-vtable . "promise") (,%hook-vtable . "hook")
                     (,%stack-vtable . "stack") (,%guardian-vtable . "guardian"))))
       (for-each (lambda (e) (%set-vtable-class! (car e) (hash-ref smob-classes (cdr e))))
                 kernel)
       (%set-vtable-class! %frame-vtable (lookup '<frame>)))
     ;; goops.scm looks <module> up before it is fully loaded.
     (class-for-vtable (struct-vtable (current-module)))
     ;; One class per port type and direction (goops.c, create_port_classes).
     (for-each (lambda (type) (port-class type 0))
               '("file" "string" "void" "r6rs-bytevector-input-port"
                 "r6rs-bytevector-output-port" "r6rs-transcoded-port" "custom-port")))
   ;; The classes of the vtables named so far need the whole of GOOPS
   ;; (an applicable struct class has slots to allocate).
   (define (%goops-loaded)
     (let ((made (list (struct-vtable (current-module)) %promise-vtable %hook-vtable
                       %stack-vtable %frame-vtable %guardian-vtable)))
       (hash-for-each (lambda (vt _) (or (memq vt made) (class-for-vtable vt)))
                      %named-vtables))
     (set! %vtable-named! class-for-vtable))
   (define (trampoline subr g)
     (if (memq (procedure-name subr) '(write display))
         (lambda* (prim about obj #:optional (port (%rvm-current-output-port))) (g obj port))
         (lambda (prim about . args) (apply g args))))
   (define (set-primitive-generic! subr generic)
     (unless (struct? generic)
       (scm-error 'wrong-type-arg "set-primitive-generic!"
                  "Wrong type argument in position ~A: ~S" (list 2 generic) (list generic)))
     (%set-primitive-generic! subr generic (trampoline subr generic))
     (cond ((eq? subr write) (%set-print-generic! #t generic))
           ((eq? subr display) (%set-print-generic! #f generic))
           ;; The primitive of a two-valued division answers a pair.
           ((assq subr (list (cons floor/ %floor/) (cons ceiling/ %ceiling/) (cons truncate/ %truncate/)
                             (cons round/ %round/) (cons centered/ %centered/)))
            => (lambda (division)
                 (let ((answer (lambda (x y) (call-with-values (lambda () (generic x y)) cons)))
                       (prim (cdr division)))
                   (%set-primitive-generic! prim answer (trampoline prim answer)))))))
   (define (enable-primitive-generic! . subrs)
     (for-each (lambda (subr)
                 (unless ((lookup 'generic-capability?) subr)
                   (scm-error 'wrong-type-arg "enable-primitive-generic!"
                              "Wrong type argument: ~S" (list subr) (list subr)))
                 (set-primitive-generic!
                  subr ((lookup 'make) (lookup '<generic>) #:name (procedure-name subr))))
               subrs))
   (define (primitive-generic-generic subr)
     (or (%primitive-generic-ref subr)
         (begin (enable-primitive-generic! subr) (%primitive-generic-ref subr))))
   (define (generic-function-name gf)
     (procedure-property gf 'name))
   (append (%extension-bindings "scm_init_goops_builtins")
           (list (cons 'set-primitive-generic! set-primitive-generic!)
                 (cons 'enable-primitive-generic! enable-primitive-generic!)
                 (cons 'primitive-generic-generic primitive-generic-generic)
                 (cons '%goops-early-init %goops-early-init)
                 (cons '%goops-loaded %goops-loaded)
                 (cons 'generic-function-name generic-function-name)))))

;; dynl.c: the old dynamic-linking API, forwarded to (system foreign-library).
(define (%foreign-library-ref name)
  (module-ref (resolve-interface '(system foreign-library)) name))
(define* (dynamic-link #:optional filename)
  ((%foreign-library-ref 'load-foreign-library) filename))
(define (dynamic-object? obj) ((%foreign-library-ref 'foreign-library?) obj))
;; Libraries stay loaded, as in Guile 3.
(define (dynamic-unlink obj) (if #f #f))
(define (dynamic-pointer name obj)
  ((%foreign-library-ref 'foreign-library-pointer) obj name))
(define (dynamic-func name obj) (dynamic-pointer name obj))
(define (dynamic-call name obj)
  (let ((bindings (and (string? name) (%native-extension name))))
    (if bindings
        (for-each (lambda (p) (%define-in-current-module! (car p) (cdr p))) bindings)
        (((module-ref (resolve-interface '(system foreign)) 'pointer->procedure)
          (module-ref (resolve-interface '(system foreign)) 'void)
          (dynamic-pointer name obj) '()))))
  *unspecified*)

;; The FFI (foreign.c); the primitives are in rvm/src/runtime/foreign.rs.
(%register-extension!
 "scm_init_foreign"
 (let* ((bindings (%extension-bindings "scm_init_foreign"))
        (prim (lambda (n) (cdr (assq n bindings))))
        (%pointer->bytevector (prim '%pointer->bytevector))
        (%ffi-valid-type? (prim '%ffi-valid-type?))
        (%ffi-call (prim '%ffi-call))
        (%string->pointer (prim '%string->pointer))
        (make-pointer (prim 'make-pointer)))
   ;; A bytevector over a pointer's memory keeps the pointer alive.
   (define owners (make-weak-key-hash-table))
   (define (pointer->bytevector p len . rest)
     (let ((bv (apply %pointer->bytevector p len rest)))
       (hashq-set! owners bv p)
       bv))
   (define* (string->pointer string #:optional encoding)
     (%string->pointer string (or encoding #f)
                       (fluid-ref %default-port-conversion-strategy)))
   (define* (pointer->procedure return-type func-ptr arg-types #:key return-errno?)
     (unless (%ffi-valid-type? return-type #t)
       (scm-error 'wrong-type-arg "pointer->procedure"
                  "Wrong type argument in position ~A: ~S" (list 1 return-type) (list return-type)))
     (unless ((prim 'pointer?) func-ptr)
       (scm-error 'wrong-type-arg "pointer->procedure"
                  "Wrong type argument in position ~A (expecting pointer): ~S"
                  (list 2 func-ptr) (list func-ptr)))
     (for-each (lambda (t)
                 (unless (%ffi-valid-type? t #f)
                   (scm-error 'wrong-type-arg "pointer->procedure"
                              "Wrong type argument in position ~A: ~S" (list 3 t) (list t))))
               arg-types)
     (let ((call (if return-errno?
                     (lambda (args)
                       (let ((r (%ffi-call func-ptr return-type arg-types #t args)))
                         (values (car r) (cdr r))))
                     (lambda (args)
                       (%ffi-call func-ptr return-type arg-types #f args)))))
       ;; A procedure of the C function's arity, as libguile's stubs,
       ;; whose arguments have no names.  (Each clause names its own:
       ;; a `letrec' procedure joining the others hits G39.)
       (define (unnamed proc)
         (set-procedure-property! proc 'arglist
                                  (list (length arg-types) 0 '() #f #f))
         proc)
       (case (length arg-types)
         ((0) (unnamed (lambda () (call '()))))
         ((1) (unnamed (lambda (a) (call (list a)))))
         ((2) (unnamed (lambda (a b) (call (list a b)))))
         ((3) (unnamed (lambda (a b c) (call (list a b c)))))
         ((4) (unnamed (lambda (a b c d) (call (list a b c d)))))
         ((5) (unnamed (lambda (a b c d e) (call (list a b c d e)))))
         ((6) (unnamed (lambda (a b c d e f) (call (list a b c d e f)))))
         ((7) (unnamed (lambda (a b c d e f g) (call (list a b c d e f g)))))
         ((8) (unnamed (lambda (a b c d e f g h) (call (list a b c d e f g h)))))
         (else
          (let ((n (length arg-types)))
            (letrec ((proc (lambda args
                             (unless (= (length args) n)
                               (scm-error 'wrong-number-of-args #f
                                          "Wrong number of arguments to ~A" (list proc) #f))
                             (call args))))
              (unnamed proc)))))))
   (append bindings
           (list (cons '%null-pointer (make-pointer 0))
                 (cons 'pointer->bytevector pointer->bytevector)
                 (cons 'pointer->procedure pointer->procedure)
                 (cons 'string->pointer string->pointer)))))

(%register-extension!
 "scm_init_srfi_60"
 (let ()
   (define (log2-binary-factors n)
     (if (zero? n) -1 (- (integer-length (logand n (- n))) 1)))
   (define (copy-bit index n bit)
     (if bit (logior n (ash 1 index)) (logand n (lognot (ash 1 index)))))
   (define (rotate-bit-field n count start end)
     (let* ((width (- end start)))
       (if (<= width 0)
           n
           (let* ((count (modulo count width))
                  (mask (ash (- (ash 1 width) 1) start))
                  (field (ash (logand n mask) (- start)))
                  (rot (logand (- (ash 1 width) 1)
                               (logior (ash field count) (ash field (- count width))))))
             (logior (logand n (lognot mask)) (ash rot start))))))
   (define (reverse-bit-field n start end)
     (let lp ((i start) (j (- end 1)) (n n))
       (if (>= i j)
           n
           (let ((bi (logbit? i n)) (bj (logbit? j n)))
             (lp (+ i 1) (- j 1) (copy-bit j (copy-bit i n bj) bi))))))
   (define* (integer->list n #:optional (len (integer-length n)))
     (let lp ((i 0) (acc '()))
       (if (>= i len) acc (lp (+ i 1) (cons (logbit? i n) acc)))))
   (define (list->integer l)
     (let lp ((l l) (n 0))
       (if (null? l) n (lp (cdr l) (+ (* 2 n) (if (car l) 1 0))))))
   (define (booleans->integer . l) (list->integer l))
   (list (cons 'log2-binary-factors log2-binary-factors)
         (cons 'booleans->integer booleans->integer)
         (cons 'copy-bit copy-bit)
         (cons 'rotate-bit-field rotate-bit-field)
         (cons 'reverse-bit-field reverse-bit-field)
         (cons 'integer->list integer->list)
         (cons 'list->integer list->integer))))

;;; ------------------------------------------------------------------
;;; Ports whose stream is Scheme procedures (runtime/ports.rs, K_SCHEME),
;;; and the output of any port that an async kept a primitive from writing.
;;; Primitives cannot call Scheme: one that needs the stream redirects
;;; to a procedure here, which does the I/O and runs the primitive again.
;;;
;;; A port's procedures: #(type-name read write seek close truncate
;;; input-waiting? random-access? sizes close-on-gc?).  `read' and `write' take
;;; (port bytevector start count) and return a byte count, as the
;;; procedures `port-read' and `port-write' return for any port.
(define %rvm-bv-length
  (cdr (assq 'bytevector-length (%extension-bindings "scm_init_bytevectors"))))
(define %rvm-bv-u8-ref
  (cdr (assq 'bytevector-u8-ref (%extension-bindings "scm_init_bytevectors"))))
(define %rvm-bv-u8-set!
  (cdr (assq 'bytevector-u8-set! (%extension-bindings "scm_init_bytevectors"))))
(define %rvm-input-port?
  (cdr (assq 'input-port? (%extension-bindings "scm_init_ice_9_ports"))))
(define %rvm-output-port?
  (cdr (assq 'output-port? (%extension-bindings "scm_init_ice_9_ports"))))

;; `read' and `write' answer #f when the port is not ready: wait for its
;; descriptor (ports.c, scm_i_read_bytes and scm_i_write_bytes).
(define %rvm-port-wait
  (cdr (assq 'port-poll (%extension-bindings "scm_init_ice_9_ports"))))
;; ports.c, scm_flush.
;; Calls the write procedure for PENDING, output taken from the buffer
;; (ports.rs, `take_pending'), where scm_c_write_bytes would have.
(define (%rvm-port-write-out! port pending)
  (if pending
      (let ((write (or (%rvm-port-method port 2) %rvm-stream-write))
            (bv (car pending)))
        (for-each
         (lambda (segment)
           (let lp ((start (car segment)) (count (cdr segment)))
             (if (> count 0)
                 (let ((n (write port bv start count)))
                   (if n
                       (lp (+ start n) (- count n))
                       (begin (%rvm-port-wait port "w") (lp start count)))))))
         (cdr pending)))))
(define (%rvm-port-flush! port)
  (%rvm-port-write-out! port (%rvm-port-pending port)))
;; ports.c, scm_fill_input.
(define (%rvm-port-fill! port need grow?)
  (let ((procs (%rvm-port-procs port)))
    (if (vector-ref procs 7) (%rvm-port-flush! port))
    (let ((read (vector-ref procs 1)))
      (let lp ()
        (let ((t (%rvm-port-fill-target port need grow?)))
          (if t
              (begin
                (let ((n (read port (car t) (cadr t) (cddr t))))
                  (if n
                      (%rvm-port-filled! port n)
                      (%rvm-port-wait port "r")))
                (lp))))))))
;; ports.c, scm_end_input.
(define (%rvm-port-end-input! port)
  (let ((unread (car (%rvm-port-buffered port))))
    (%rvm-port-drop-input! port)
    (if (> unread 0)
        ((vector-ref (%rvm-port-procs port) 3) port (- unread) 1))))

;; The slow paths of the port primitives: called with the primitive, its
;; REQUEST (port need . grow?) and its arguments (ports.rs, `redirect').
(define (%rvm-port-fill-retry prim request . args)
  (%rvm-port-fill! (car request) (cadr request) (cddr request))
  (apply prim args))
(define (%rvm-port-flush-retry prim request . args)
  (%rvm-port-write-out! (car request) (cdr request))
  (apply prim args))
(define (%rvm-port-end-input-retry prim request . args)
  (%rvm-port-end-input! (car request))
  (apply prim args))
(define (%rvm-port-drain port pending result)
  (%rvm-port-write-out! port pending)
  result)
(define (%rvm-flush-scheme-ports prim request)
  (for-each %rvm-port-flush! (%rvm-scheme-ports-pending)))
(define (%rvm-port-for-each prim request proc)
  (for-each proc (%rvm-open-ports)))
;; ports.c, close_port.
(define (%rvm-port-close-slow prim request port)
  (let ((procs (%rvm-port-procs port)))
    (if (vector-ref procs 2) (%rvm-port-flush! port))
    (%rvm-port-mark-closed! port)
    (let ((close (vector-ref procs 4)))
      (if close (close port)))
    #t))
;; ports.c, scm_seek; `ftell' asks with the port alone.
(define* (%rvm-port-seek-slow prim request port #:optional (offset 0) (whence 1))
  (let* ((procs (%rvm-port-procs port))
         (seek (vector-ref procs 3)))
    (cond
     ((and seek (eqv? whence 1) (eqv? offset 0))
      (let ((buffered (%rvm-port-buffered port)))
        (+ (- (seek port 0 1) (car buffered)) (cdr buffered))))
     ((and seek (vector-ref procs 7))
      (%rvm-port-end-input! port)
      (%rvm-port-flush! port)
      (let ((rv (seek port offset whence)))
        (%rvm-port-sought! port rv)
        rv))
     (else
      (scm-error 'misc-error "seek" "port is not seekable" (list port) #f)))))
;; filesys.c, scm_truncate_file.
(define* (%rvm-port-truncate-slow prim request port #:optional length)
  (let ((truncate (vector-ref (%rvm-port-procs port) 5))
        (length (or length (%rvm-port-seek-slow prim request port))))
    (if (not truncate)
        (scm-error 'misc-error "truncate-file" "port is not truncatable" '() #f))
    (%rvm-port-end-input! port)
    (%rvm-port-flush! port)
    (truncate port length)
    (if #f #f)))
(define (%rvm-port-input-waiting prim request . args)
  (let* ((port (car request))
         (waiting? (vector-ref (%rvm-port-procs port) 6)))
    (or (not waiting?) (waiting? port))))

;; custom-ports.c, the "scm_init_custom_ports" extension of (ice-9
;; custom-ports).  Since Guile 3.0.10, soft ports and R6RS custom binary
;; ports are custom ports made in Scheme.  DATA is the module's
;; <custom-port-data> record; its fields are the port's methods: print
;; read write read-wait-fd write-wait-fd seek close
;; get-natural-buffer-sizes random-access? input-waiting? truncate.
(define (%make-custom-port input? output? data encoding conversion close-on-gc?)
  (define (method i) (struct-ref data i))
  (let ((port (%rvm-make-scheme-port
               (cond ((and input? output?) "r+") (input? "r") (else "w"))
               (vector "custom-port" (and input? (method 1)) (and output? (method 2))
                       (method 5) (method 6) (method 10) (method 9) #f #f
                       close-on-gc? (method 0) (method 3) (method 4) data)
               encoding conversion)))
    (call-with-values
        (lambda () ((method 7) port %rvm-default-buffer-size %rvm-default-buffer-size))
      (lambda (read-size write-size)
        (%rvm-port-init! port ((method 8) port) read-size write-size)))
    port))
(define %rvm-default-buffer-size 1024)
(define (%custom-port-data port)
  (let ((procs (and (%rvm-port? port) (%rvm-port-procs port))))
    (if (and (vector? procs) (equal? (vector-ref procs 0) "custom-port"))
        (vector-ref procs 13)
        (scm-error 'wrong-type-arg "%custom-port-data"
                   "Wrong type argument in position ~A (expecting ~A): ~S"
                   (list 1 "custom port" port) (list port)))))
(%register-extension!
 "scm_init_custom_ports"
 (list (cons '%make-custom-port %make-custom-port)
       (cons '%custom-port-data %custom-port-data)))

;; The print, read-wait-fd and write-wait-fd methods of a Scheme port.
(define (%rvm-port-method port i)
  (let ((procs (%rvm-port-procs port)))
    (and (vector? procs) (vector-ref procs i))))
(define (%rvm-port-wait-fd port i)
  (let ((method (%rvm-port-method port i)))
    (and method (method port))))
(define (%rvm-port-read-wait-fd prim request port)
  (%rvm-port-wait-fd port 11))
(define (%rvm-port-write-wait-fd prim request port)
  (%rvm-port-wait-fd port 12))
(define* (%rvm-port-poll prim request port events #:optional (timeout -1))
  (prim port events timeout
        (%rvm-port-wait-fd port (if (string-index events #\r) 11 12))))

(%register-extension!
 "scm_init_r6rs_ports"
 (let* ((ext (%extension-bindings "scm_init_r6rs_ports"))
        (open-bv-out (cdr (assq '%open-bytevector-output-port ext)))
        (extract! (cdr (assq '%bytevector-output-port-extract! ext)))
        (get-bytevector-n! (cdr (assq 'get-bytevector-n! ext)))
        (put-bytevector (cdr (assq 'put-bytevector ext))))
 (append
  (list
   (cons 'open-bytevector-output-port
         (lambda* (#:optional transcoder)
           (let ((port (open-bv-out)))
             (values port
                     (lambda () (extract! port))))))
   (cons '%make-transcoded-port
         (lambda (binary-port)
           (if (not (%rvm-port? binary-port))
               (scm-error 'wrong-type-arg "%make-transcoded-port"
                          "Wrong type argument in position ~A: ~S"
                          (list 1 binary-port) (list binary-port)))
           (%rvm-make-scheme-port
            (cond ((not (%rvm-output-port? binary-port)) "r")
                  ((%rvm-input-port? binary-port) "r+")
                  (else "w"))
            (vector "r6rs-transcoded-port"
                    (lambda (port dst start count)
                      (let ((n (get-bytevector-n! binary-port dst start count)))
                        (if (eof-object? n) 0 n)))
                    (lambda (port src start count)
                      (put-bytevector binary-port src start count)
                      count)
                    #f
                    (lambda (port) (close-port binary-port))
                    #f #f #f #f #t #f #f #f)
            #t #f))))
  ext)))

;;; ------------------------------------------------------------------
;;; Running the program (libguile's continuation barrier in scm_shell):
;;; an uncaught throw is printed before the stack unwinds, the unwind
;;; runs dynamic-wind exit thunks, then the process exits.  `quit'
;;; exits with its status after unwinding.

(define (%rvm-quit-status args)
  (cond ((null? args) 0)
        ((eq? (car args) #f) 1)
        ((exact-integer? (car args)) (car args))
        (else 0)))

(define (%rvm-run-program thunk)
  ;; As `guile FILE' runs it: through `load', with relative port names.
  ;; Ports with Scheme procedures are flushed here; the rest when the
  ;; process exits (ports.rs, flush_all).
  (define (flush) (catch #t (lambda () (%rvm-flush-scheme-ports #f #f)) (lambda _ #f)))
  (catch #t
    (lambda ()
      (with-fluids ((%file-port-name-canonicalization 'relative)) (thunk))
      (flush))
    (lambda (key . args)
      (flush)
      (primitive-exit (if (eq? key 'quit) (%rvm-quit-status args) 1)))
    (lambda (key . args)
      (if (not (eq? key 'quit))
          (%rvm-print-error (current-error-port) key args)))))

;; What an error nobody caught prints: Teramim's error report
;; (runtime/lib/teramim/errors.scm), with the source, the likely cause and
;; the calls that led there.  Called where the error was raised (a
;; pre-unwind handler).  The frames from here to `raise-exception' are
;; the raise itself: cut.
(define (%rvm-print-error port key args)
  (let ((stack (catch #t
                 (lambda () (make-stack #t raise-exception))
                 (lambda _ #f))))
    (%rvm-end-stress)
    (%rvm-report-error port key args stack '())))

;; The report of the error KEY ARGS raised where STACK (or #f) was made.
;; TYPED is the source of the code typed at the REPL: an alist from file
;; name to text.  Returns what `report-error' does, or #f.
(define (%rvm-report-error port key args stack typed)
  ;; The report is a program too: if it fails, the error is printed
  ;; as Guile prints it, after a line that names the report's own error.
  (catch #t
    (lambda ()
      ((module-ref (resolve-interface '(teramim errors)) 'report-error)
       port key args stack typed))
    (lambda (key2 . args2)
      (display "(the error report failed: " port)
      (display key2 port) (display " " port)
      (catch #t (lambda () (write args2 port)) (lambda _ #f))
      (display ")\n" port)
      (print-exception port (and stack (stack-ref stack 0)) key args)
      #f)))

;;; ------------------------------------------------------------------
;;; A comparison instruction met values that are no numbers, and one of
;;; `<', `>', `<=' and `>=' has methods (runtime/goops.rs, order_generic).
;;; Guile's compiled code asks `<' alone, also for the other three.

(define %order-primitives (vector < <=))
(%set-order-by-generic!
 (lambda (strict? x y)
   (define (ask subr x y)
     (let ((generic (%primitive-generic-ref subr)))
       (and generic
            ((module-ref (resolve-interface '(oop goops)) 'compute-applicable-methods) generic (list x y))
            (lambda () (generic x y)))))
   (define (ask-not subr x y)
     (let ((answer (ask subr x y)))
       (and answer (lambda () (not (answer))))))
   (let ((answer (if strict?
                     (or (ask < x y) (ask > y x))
                     (or (ask <= x y) (ask >= y x) (ask-not < y x) (ask-not > x y)))))
     ;; Without a method the primitive raises.
     (if answer
         (answer)
         ((vector-ref %order-primitives (if strict? 0 1)) x y)))))

;;; ------------------------------------------------------------------
;;; Two-valued integer division (libguile/numbers.c).

(define (floor/ x y) (let ((p (%floor/ x y))) (values (car p) (cdr p))))
(define (ceiling/ x y) (let ((p (%ceiling/ x y))) (values (car p) (cdr p))))
(define (truncate/ x y) (let ((p (%truncate/ x y))) (values (car p) (cdr p))))
(define (round/ x y) (let ((p (%round/ x y))) (values (car p) (cdr p))))
(define (euclidean/ x y) (let ((p (%euclidean/ x y))) (values (car p) (cdr p))))
(define (centered/ x y) (let ((p (%centered/ x y))) (values (car p) (cdr p))))
(%add-generic-capable! floor/)
(%add-generic-capable! ceiling/)
(%add-generic-capable! truncate/)
(%add-generic-capable! round/)
(%add-generic-capable! centered/)
(define (exact-integer-sqrt k)
  (let ((p (%exact-integer-sqrt k))) (values (car p) (cdr p))))

;;; ------------------------------------------------------------------
;;; scm_init_i18n (runtime/i18n.rs): the number readers return two values.

(%register-extension!
 "scm_init_i18n"
 (let* ((ext (%extension-bindings "scm_init_i18n"))
        (->int (cdr (assq '%locale-string->integer ext)))
        (->inexact (cdr (assq '%locale-string->inexact ext))))
   (append
    (list
     (cons 'locale-string->integer
           (lambda (str . rest)
             (let ((r (apply ->int str rest)))
               (values (car r) (cdr r)))))
     (cons 'locale-string->inexact
           (lambda (str . rest)
             (let ((r (apply ->inexact str rest)))
               (values (car r) (cdr r))))))
    ext)))

;;; ------------------------------------------------------------------
;;; scm_init_foreign_object (foreign-object.c): the finalizers of
;;; (system foreign-object).  A guardian for each finalizer keeps its
;;; dead objects until the hook after a collection calls it on them.

(define %finalizers (make-hash-table))
(define (%run-finalizers)
  (hash-for-each
   (lambda (finalize guardian)
     (let lp ((obj (guardian)))
       (when obj
         (%clean-up (lambda () (finalize obj)))
         (lp (guardian)))))
   %finalizers))
(define (%add-finalizer! obj finalize)
  (when (= 0 (hash-count (lambda _ #t) %finalizers))
    (add-hook! after-gc-hook %run-finalizers))
  ((or (hashq-ref %finalizers finalize)
       (hashq-set! %finalizers finalize (make-guardian)))
   obj))
(%register-extension! "scm_init_foreign_object"
                      (list (cons '%add-finalizer! %add-finalizer!)))

;;; ------------------------------------------------------------------
;;; eval-string of the root module (strports.c), and primitive-read.

(define* (eval-string string #:optional (module (current-module)))
  (unless (module? module)
    (scm-error 'wrong-type-arg "eval-string"
               "Wrong type argument in position ~A (expecting ~A): ~S"
               (list 2 "module" module) (list module)))
  (let ((port (open-input-string string)))
    (save-module-excursion
     (lambda ()
       (set-current-module module)
       (let lp ((value (if #f #f)))
         (let ((form (read port)))
           (if (eof-object? form)
               value
               (lp (primitive-eval form)))))))))
(define* (primitive-read #:optional (port (%rvm-current-input-port)))
  (read port))

;;; ------------------------------------------------------------------
;;; Forks (docs/architecture.md 10.5, rvm/src/runtime/tasks.rs): what the
;;; futures of (ice-9 futures) are, and the chunks of the loops below.
;;;
;;; A fork is latent: making one costs an object and a push. Whoever needs
;;; it runs it on the spot, unless a worker stole it after a heartbeat
;;; promoted it.

(define %workers-started? #f)
(define (%fork thunk)
  (unless %workers-started?
    (%task-start!)
    (set! %workers-started? #t))
  (%task-fork thunk))

;; What THUNK does, as a thunk: that returns the values or rethrows (as
;; Guile).
(define (%outcome thunk)
  (catch #t
    (lambda ()
      (call-with-values thunk
        (lambda results
          (lambda () (apply values results)))))
    (lambda args
      (lambda () (apply throw args)))))

(define (%run-stolen g)
  ;; As on a thread of its own: no prompt outside is in reach
  ;; (`%push-task!'), and an async may throw only inside %outcome's catch
  ;; (`%task-arm!'). A cancel ends the run at the prompt; only a run that
  ;; is cancelled too can ask for the result.
  (%push-task!)
  (let* ((thunk (%task-thunk g))
         (r (call-with-prompt %task-prompt
              (lambda () (%outcome (lambda () (%task-arm!) (thunk))))
              (lambda (k) %task-escape))))
    (%dynstack-pop!)
    (%task-finish! g r)))

(define (%worker-loop)
  ;; The asyncs of a worker that runs no fork, such as `out-of-memory'
  ;; after a collection of its own: what they throw is dropped, as there is
  ;; nobody to get it.  From the first time on they wait outside this catch
  ;; and the one in `%run-stolen'.
  (define (run-asyncs unblock)
    (catch #t
      (lambda () (%task-arm!) (unblock) (%rvm-run-asyncs))
      (lambda _ #f)))
  ;; A thread starts with asyncs blocked; a worker takes them, so that
  ;; cancelling the fork it runs interrupts it (`%task-cancel!').
  (run-asyncs (lambda () (%rvm-block-asyncs! -1)))
  (let loop ()
    (let ((g (%task-steal)))
      (if g (%run-stolen g) (%task-idle)))
    (run-asyncs noop)
    (loop)))
(%task-set-worker! %worker-loop)

;; What the thunk of FORK returns; only its maker joins it, once. (`touch'
;; keeps the result in the future for others, which publishes all of it.)
(define (%join fork)
  (let ((c (%task-claim! fork)))
    (cond ((eq? c #t)
           ((%task-result fork)))
          (c
           (let ((r (if (procedure? c)
                        (c)
                        (with-dynamic-state c (%task-thunk fork)))))
             (%task-done! fork #f)
             r))
          (else
           ;; Stolen and running. Not `touch''s help with another fork
           ;; meanwhile: that can be a later chunk of this loop, or of one
           ;; that waits for this thread, and such a chunk may never end.
           (%task-wait fork)
           (%join fork)))))

;;; ------------------------------------------------------------------
;;; Loops that finish in parallel when they are long and their procedure
;;; is pure (docs/architecture.md 10.6).
;;;
;;; A loop starts in order, on its own thread, and reads the time now and
;;; then (`%loop-clock', `%loop-late'). Once it is late and what is left
;;; is long, `%parallel-chunks' runs the rest, if the procedure is pure:
;;; the elements are divided into chunks, and the chunks run as a tree of
;;; forks.
;;;
;;; Same answers as the loop in order:
;;; - a chunk that raises stops the chunks after it (they never start, or
;;;   the worker running one is interrupted by an async, and nobody waits
;;;   for it). The results before it count, and the loop goes on in order
;;;   from there: the procedure is pure, so all that shows is the error,
;;;   raised where and how the loop in order raises it;
;;; - forks see the dynamic state of the loop (the scheduler's rule);
;;; - each chunk builds its result in its own heap, and the loop's thread
;;;   puts them together after the joins, so no task stores into an
;;;   object that another one owns.
;;;
;;; `vector-map!' and `array-map!' store a chunk's results after the calls
;;; of all chunks (the procedure's order of application is unspecified for
;;; both, as for `vector-map'; a pure procedure that reads the target
;;; itself sees it unchanged).

(define %autopar? (not (getenv "RVM_NO_AUTOPAR")))

;; How long N more elements take, if DONE of them took US microseconds;
;; #f if that is not worth dividing.  F is what the loop calls.
(define (%long-rest f us done n)
  (let ((left (quotient (* us n) done)))
    (and (>= left 300) (%loop-long! f) (> n 1) left)))

;; The results of chunks LO..HI-1, in order, up to the first one that
;; raises; the last pair is then the arguments of its throw, after a mark.
;; Nothing here or in a run stores into an object older than what it
;; stores: a heartbeat gives the task a new heap, and an object that one
;; of an older heap refers to is published, with all it refers to.
(define %raised (list 'raised))
(define (%run-chunks run lo hi)
  (if (= (- hi lo) 1)
      (catch #t
        (lambda () (list (run lo)))
        (lambda args (cons %raised args)))
      (let* ((mid (ash (+ lo hi) -1))
             (right (%fork (lambda () (%run-chunks run mid hi))))
             (left (catch #t
                     (lambda ()
                       (%task-beat!)
                       (%run-chunks run lo mid))
                     (lambda args
                       (%task-cancel! right)
                       (apply throw args)))))
        (if (memq %raised left)
            (begin
              (%task-cancel! right)
              left)
            (append left (%join right))))))

;; How many chunks for N elements that take LEFT microseconds, 40 or more
;; for each, and at most 8 for a thread, slack for uneven elements. Then
;; where chunk K starts.
(define (%chunk-count left n)
  (max 2 (min n (quotient left 40) (* 8 (+ 1 (%task-workers))))))
(define (%chunk-start n count)
  (lambda (k) (quotient (* k n) count)))

;; What is left of a loop, N elements that take LEFT microseconds, in
;; parallel: cut into COUNT chunks, chunk K from element (AT K) on. The
;; list of ((MAKE-RUN AT COUNT) K), in order, up to the first chunk that
;; raises. A run has no effects.
(define (%parallel-chunks left n make-run)
  (let* ((count (%chunk-count left n))
         (run (make-run (%chunk-start n count) count))
         (done (%run-chunks run 0 count))
         (raised (memq %raised done)))
    (if (not raised)
        done
        (let ((done (list-head done (- (length done) (length raised)))))
          ;; A chunk that finishes now has nothing wrong with it: what
          ;; stopped it came from outside (an async: a signal handler).
          (when (catch #t (lambda () (run (length done)) #t) (lambda args #f))
            (apply throw (cdr raised)))
          done))))

;; (RUN K) in a list; what it raised instead, in a vector.
(define (%attempt run k)
  (catch #t
    (lambda () (list (run k)))
    (lambda args (list->vector args))))

;; As `%parallel-chunks', for a loop that takes the results one by one, each
;; as soon as it is there: a later chunk that takes for ever does not keep an
;; earlier one from raising an error, or from ending the loop. What
;; (PROC NEXT) returns: see `in-chunks' of (teramim parallel).
(define (%in-chunks left n make-run proc)
  (let* ((count (%chunk-count left n))
         (run (make-run (%chunk-start n count) count))
         (at 0)
         ;; The forks not joined yet: the last one made is the next chunk.
         (forks (let fork ((k (- count 1)) (forks '()))
                  (if (= k 0)
                      forks
                      (fork (- k 1) (cons (%fork (lambda () (%attempt run k)))
                                          forks))))))
    (define (stop!)
      (when forks (for-each %task-cancel! forks))
      (set! forks #f))
    (define (next k)
      (cond ((or (not forks) (not (= k at)) (= k count)) #f)
            (else
             (%task-beat!)
             (let ((result (if (= k 0)
                               (%attempt run 0)
                               (let ((fork (car forks)))
                                 (set! forks (cdr forks))
                                 (%join fork)))))
               (cond ((pair? result)
                      (set! at (+ k 1))
                      result)
                     (else
                      (stop!)
                      ;; (As in `%parallel-chunks': an async stopped it.)
                      (when (pair? (%attempt run k))
                        (apply throw (vector->list result)))
                      #f))))))
    (dynamic-wind
      (lambda () #f)
      (lambda () (proc next))
      stop!)))

;; Whether F is pure, in a fraction of the LEFT microseconds that a loop
;; still takes: a step of the proof takes two or three.
(define (%pure-for? f left data)
  (apply %pure? f (max 100 (quotient left 10)) data))
;; (DATA: what F's arguments are elements of, a list or vector each.)
(define (%pure-chunks f data left n make-run)
  (if (%pure-for? f left data)
      (%parallel-chunks left n make-run)
      '()))

;; The same for a loop that has to do something with each result in order,
;; which `map' has not: 'in-order if it is not worth it, #f if it is too
;; early to tell. An element that takes less than %WORTH-NS nanoseconds is
;; done before its result is handed from one core to another.
(define %worth-ns 60)
(define (%loop-left start done count f . data)
  (let ((us (%loop-late start)))
    (and us
         (let* ((n (and (>= (* us 1000) (* done %worth-ns)) (count)))
                (left (and n (%long-rest f us done n))))
           (if (and left (%pure-for? f left data)) left 'in-order)))))

;;; `map'

;; The elements of REV, last first, before those of TAIL. (A list built
;; from the front costs a stack frame an element; this costs a pair, which
;; is less for a long one. Nothing is relinked: F may return twice.)
(define (%onto rev tail)
  (if (pair? rev)
      (%onto (cdr rev) (cons (car rev) tail))
      tail))

;; The pairs of L from which the chunks start, then its end.
(define (%marks l at count)
  (let ((v (make-vector (+ count 1) l)))
    (let next ((k 1) (l l))
      (if (<= k count)
          (let ((l (list-tail l (- (at k) (at (- k 1))))))
            (vector-set! v k l)
            (next (+ k 1) l))))
    v))

;; `map' over lists of one length, for one list and for two. It looks at
;; the time after 1, 4, 16... elements. A chunk is the list of its results
;; and that list's last pair.
(define-syntax-rule (%define-timed-map map/timed (l more ...))
  (define (map/timed f start l more ...)
    ;; F's results from L up to END, last first.
    (define (results end acc l more ...)
      (if (eq? l end)
          acc
          (results end (cons (f (car l) (car more) ...) acc) (cdr l) (cdr more) ...)))
    (define (in-parallel left n l more ...)
      (let* ((marks #f)
             (chunks (%pure-chunks
                      f (list l more ...) left n
                      (lambda (at count)
                        (let ((l (%marks l at count)) (more (%marks more at count)) ...)
                          (set! marks (list l more ...))
                          (lambda (k)
                            (let* ((rev (results (vector-ref l (+ k 1)) '()
                                                 (vector-ref l k) (vector-ref more k) ...))
                                   (last (list (car rev))))
                              (cons (%onto (cdr rev) last) last)))))))
             (rest (if (null? chunks)
                       (list l more ...)
                       (%map1 (lambda (v) (vector-ref v (length chunks))) marks))))
        (let link ((chunks chunks))
          (cond ((null? chunks)
                 (%onto (apply results '() '() rest) '()))
                (else
                 (set-cdr! (cdar chunks) (link (cdr chunks)))
                 (caar chunks))))))
    (let loop ((done 0) (look 1) (acc '()) (l l) (more more) ...)
      (cond ((not (pair? l)) (%onto acc '()))
            ((and (= done look) (%loop-late start))
             => (lambda (us)
                  (let* ((n (length l)) (left (%long-rest f us done n)))
                    (if left
                        (%onto acc (in-parallel left n l more ...))
                        (loop done (* 4 look) acc l more ...)))))
            (else
             (loop (+ done 1) (if (= done look) (* 4 look) look)
                   (cons (f (car l) (car more) ...) acc)
                   (cdr l) (cdr more) ...))))))

(define (%map1 f l)
  (if (pair? l)
      (cons (f (car l)) (%map1 f (cdr l)))
      '()))

(%define-timed-map %map/timed (l))
(%define-timed-map %map2/timed (l m))

;; SEQ, a `map', that does so with one list or two of one length.
(define (%map/auto seq)
  (define map
    (case-lambda
      ((f l)
       (let ((start (%list-clock f l)))
         (cond ((eq? start #t)
                (let map1 ((l l))
                  (if (pair? l)
                      (cons (f (car l)) (map1 (cdr l)))
                      '())))
               (start (%map/timed f start l))
               (else (seq f l)))))
      ((f l1 l2)
       (let ((start (%list-clock f l1)))
         (if (and (exact-integer? start) (list? l2) (= (length l1) (length l2)))
             (%map2/timed f start l1 l2)
             (seq f l1 l2))))
      ((f l1 . rest)
       (apply seq f l1 rest))))
  (%stand-in! map seq))

;;; `fold'

;; SRFI 1's, once it is loaded.
(define %srfi-1-fold #f)

;; What (FOLD F ACC L) is compiled to when F, a `lambda', has an early part
;; that does not look at the accumulator ((rvm split-fold)):
;; (F x acc) = (LATE x (EARLY x) acc).
(define (%fold/auto fold f early late acc l)
  (let ((start (and (eq? fold %srfi-1-fold) (%list-clock f l))))
    (if (exact-integer? start)
        (%fold/timed start f early late acc l)
        (fold f acc l))))
(%stand-in! %fold/auto (lambda (fold f early late acc l) (fold f acc l)))

(define (%fold/timed start f early late acc l)
  (define (in-order acc l)
    (if (pair? l) (in-order (f (car l) acc) (cdr l)) acc))
  (define (in-parallel left n acc l)
    (let* ((marks #f)
           (end (%in-chunks
                 left n
                 (lambda (at count)
                   (set! marks (%marks l at count))
                   (lambda (k)
                     (let ((end (vector-ref marks (+ k 1))))
                       (let loop ((l (vector-ref marks k)) (rev '()))
                         (if (eq? l end)
                             (%onto rev '())
                             (loop (cdr l) (cons (early (car l)) rev)))))))
                 (lambda (next)
                   (let chunk ((k 0) (l l) (acc acc))
                     (let ((result (next k)))
                       (if result
                           (let loop ((l l) (earlies (car result)) (acc acc))
                             (if (pair? earlies)
                                 (loop (cdr l) (cdr earlies) (late (car l) (car earlies) acc))
                                 (chunk (+ k 1) l acc)))
                           (cons l acc))))))))
      (in-order (cdr end) (car end))))
  (let loop ((done 0) (look 1) (acc acc) (l l))
    (cond ((not (pair? l)) acc)
          ((= done look)
           (let ((left (%loop-left start done (lambda () (length l)) f l)))
             (cond ((not left)
                    (loop done (* 4 look) acc l))
                   ((eq? left 'in-order) (in-order acc l))
                   (else (in-parallel left (length l) acc l)))))
          (else
           (loop (+ done 1) look (f (car l) acc) (cdr l))))))

;;; Loops over an index

;; (PUT i (ELT i)) for i below N, in order, where ELT calls F and does
;; nothing else; a long loop over a pure F calls ELT in parallel. START is
;; what `%loop-clock' answered, DATA what `%pure?' may know of F's arguments.
(define (%loop/auto f start n elt put . data)
  (define (in-order i)
    (when (< i n)
      (put i (elt i))
      (in-order (+ i 1))))
  (define (chunks from left)
    (%pure-chunks
     f data left (- n from)
     (lambda (at count)
       (lambda (k)
         ;; The results, last first. (Not stored into a vector made
         ;; before them: see `%run-chunks'.)
         (let ((end (+ from (at (+ k 1)))))
           (let loop ((i (+ from (at k))) (out '()))
             (if (< i end)
                 (loop (+ i 1) (cons (elt i) out))
                 (cons end out))))))))
  (define (store chunks i)
    (if (null? chunks)
        (in-order i)
        (let ((end (caar chunks)))
          (let loop ((j (- end 1)) (out (cdar chunks)))
            (when (pair? out)
              (put j (car out))
              (loop (- j 1) (cdr out))))
          (store (cdr chunks) end))))
  (let loop ((i 0) (look 1))
    (when (< i n)
      (let* ((us (and (= i look) (%loop-late start)))
             (left (and us (%long-rest f us i (- n i)))))
        (if left
            (store (chunks i left) i)
            (begin
              (put i (elt i))
              (loop (+ i 1) (if (= i look) (* 4 look) look))))))))

;;; Vectors

;; Index I's element of one loop over the vectors VS: (F x ...), or
;; (F i x ...) with INDEX?.
(define (%vector-element f vs index?)
  (cond ((and (null? (cdr vs)) (not index?))
         (let ((v (car vs))) (lambda (i) (f (vector-ref v i)))))
        ((null? (cdr vs))
         (let ((v (car vs))) (lambda (i) (f i (vector-ref v i)))))
        (else
         (lambda (i)
           (let ((xs (map (lambda (v) (vector-ref v i)) vs)))
             (if index? (apply f i xs) (apply f xs)))))))

;; A wrapper of the sequential loop SEQ over vectors, in order. SAME?:
;; the vectors must have one length (R6RS), and SEQ reports it; otherwise
;; the shortest decides. INDEX?: F gets the index first (SRFI 43). DONE:
;; what to do with the results: 'vector (return them), 'store (into the
;; first vector), 'none (for-each).
(define (%vector-loop/auto seq same? index? done)
  (define (run f start vs)
    (let* ((n (apply min (map vector-length vs)))
           (out (case done
                  ((vector) (make-vector n))
                  ((store) (car vs))
                  (else #f))))
      (apply %loop/auto f start n (%vector-element f vs index?)
             (if out
                 (lambda (i x) (vector-set! out i x))
                 (lambda (i x) #f))
             (if index? (cons #f vs) vs))
      (if (eq? done 'vector) out *unspecified*)))
  (define loop
    (case-lambda
      ((f v)
       (let ((start (and (vector? v) (%loop-clock f (vector-length v)))))
         (if (exact-integer? start)
             (run f start (list v))
             (seq f v))))
      ((f . vs)
       (let ((start (and (pair? vs)
                         (and-map vector? vs)
                         (or (not same?)
                             (apply = (map vector-length vs)))
                         (%loop-clock f (vector-length (car vs))))))
         (if (exact-integer? start)
             (run f start vs)
             (apply seq f vs))))))
  ;; A loop over a pure procedure is pure in its turn, except the one that
  ;; stores: the vectors and tasks a run makes are its own.
  (if (eq? done 'store)
      loop
      (%stand-in! loop (lambda (f . vs) (apply f 0 vs) (make-vector 0)))))

;; The modules that define such loops: once file NAME is loaded, each name
;; in LOOPS is wrapped, with the rest of its entry for `%vector-loop/auto'.
(define (%auto-parallel name . loops)
  (if %autopar?
      (%on-load name
        (lambda (m)
          (for-each
           (lambda (l)
             (let ((v (module-local-variable m (car l))))
               (if (and v (variable-bound? v))
                   (variable-set! v (apply %vector-loop/auto (variable-ref v) (cdr l))))))
           loops)))))
;; (Vectors of unequal lengths go to the sequential loop, which raises
;; (R6RS) or does what Guile does.)
(%auto-parallel "rnrs/base" '(vector-map #t #f vector) '(vector-for-each #t #f none))
(%auto-parallel "scheme/base" '(vector-map #t #f vector) '(vector-for-each #t #f none))
(%auto-parallel "srfi/srfi-43" '(vector-map #f #t vector) '(vector-map! #f #t store) '(vector-for-each #f #t none))

;; `import' looks its interfaces up each time it runs, by matching the
;; import set as syntax.  Most are the plain name of a module.
(define (%resolve-r6rs-interface/plain general)
  (lambda (import-set)
    (if (and (list? import-set)
             (pair? import-set)
             (and-map symbol? import-set)
             (not (memq (car import-set) '(library only except prefix rename)))
             ;; (srfi :1) stands for (srfi srfi-1).
             (or (not (eq? (car import-set) 'srfi))
                 (and (pair? (cdr import-set))
                      (string-prefix? "srfi-" (symbol->string (cadr import-set))))))
        (resolve-interface import-set #:version '())
        (general import-set))))

;; Each module has a lock while it is loaded, which the thread that loads it
;; holds.  boot-9 has one lock for all, and holds it while the body of a module
;; runs, which hangs when the body waits for a thread that loads another one.
;; `call-with-module-autoload-lock' is that lock, and here only for the tables
;; of modules: no program's code runs under it.
;;
;; Threads that load modules which import each other would wait for each other.
;; The last of them does not wait: it goes on with the module as far as it is
;; loaded, as one thread does that loads both, and waits for the rest of it once
;; its own module is there.  So only the bodies of such modules see half a one.

;; File -> mutex, for as long as somebody has it or waits for it.  The name of
;; a file is as in `autoloads-in-progress': a pair, directory and name.
(define %module-locks (make-weak-value-hash-table))
(define (%module-file name)
  (let lp ((name (map symbol->string name)) (directory ""))
    (if (pair? (cdr name))
        (lp (cdr name) (string-append directory (car name) "/"))
        (cons directory (car name)))))
;; The files that the thread loads, innermost first.
(define %loads (make-thread-local-fluid '()))
;; How many threads load a module.
(define %loaders 0)
(define (%count-loader! by)
  (if (null? (fluid-ref %loads)) (set! %loaders (+ %loaders by))))
;; (FILE . LOCK): FILE went on without waiting for LOCK, and is not whole until
;; that is free.
(define %skipped-locks '())
(define (%lock-or-skip lock)
  (or (%lock-unless-circle lock)
      (call-with-module-autoload-lock
       (lambda ()
         (for-each (lambda (file)
                     (let ((skipped (cons file lock)))
                       (if (not (member skipped %skipped-locks))
                           (set! %skipped-locks (cons skipped %skipped-locks)))))
                   (fluid-ref %loads))
         #f))))
(define (%wait-for-skipped file)
  (for-each
   (lambda (skipped)
     (let ((lock (cdr skipped)))
       (if (and (equal? (car skipped) file) (%lock-or-skip lock))
           (begin
             ;; (More than once: this thread is who loads that module.)
             (if (eq? (%mutex-level lock) 1)
                 (call-with-module-autoload-lock
                  (lambda ()
                    (set! %skipped-locks
                          (let lp ((l %skipped-locks))
                            (cond ((null? l) '())
                                  ((eq? (cdar l) lock) (lp (cdr l)))
                                  (else (cons (car l) (lp (cdr l))))))))))
             (%unlock lock)))))
   %skipped-locks))
;; Calls THUNK when no other thread loads FILE, but one that waits for this.
(define (%with-module-lock file thunk)
  (let ((lock (call-with-module-autoload-lock
               (lambda ()
                 (or (hash-ref %module-locks file)
                     (let ((new (%make-mutex 'recursive)))
                       (hash-set! %module-locks file new)
                       new)))))
        (locked? #f))
    (let ((result (%dynamic-wind
                   (lambda () (set! locked? (%lock-or-skip lock)))
                   thunk
                   (lambda () (if locked? (%unlock lock))))))
      (%wait-for-skipped file)
      result)))

(define (%load-module-file file)
  (let ((loaded? #f))
    (%dynamic-wind
     (lambda ()
       (call-with-module-autoload-lock
        (lambda ()
          (%count-loader! 1)
          (autoload-in-progress! (car file) (cdr file)))))
     (lambda ()
       (with-fluids ((current-reader #f) (%loads (cons file (fluid-ref %loads))))
         (save-module-excursion
          (lambda ()
            (let ((tag (make-prompt-tag)))
              (set-current-module (make-fresh-user-module))
              (call-with-prompt tag
                (lambda ()
                  (primitive-load-path (string-append (car file) (cdr file))
                                       (lambda () (abort-to-prompt tag)))
                  (set! loaded? #t))
                (lambda (k) #f)))))))
     (lambda ()
       (call-with-module-autoload-lock
        (lambda ()
          (%count-loader! -1)
          (set-autoloaded! (car file) (cdr file) loaded?)))))
    loaded?))

(define* (%try-module-autoload name #:optional version)
  (let ((file (%module-file name)))
    (resolve-module (list-head name (- (length name) 1)) #f)
    (%with-module-lock file
      (lambda ()
        (and (not (call-with-module-autoload-lock
                   (lambda () (autoload-done-or-in-progress? (car file) (cdr file)))))
             (%load-module-file file))))))

;; A module that is loaded needs no lock: tables can be read while another
;; thread writes them.  Code looks one up when it uses a name for the first
;; time, also in a guard of `dynamic-wind', where a wait lets asyncs in.
(define (%resolve-module/loaded general)
  (define root (general '() #f))
  (define (loaded name)
    (let ((module (nested-ref-module root name)))
      (and module (module-public-interface module) module)))
  (define (others-load?)
    (not (eq? %loaders (if (null? (fluid-ref %loads)) 0 1))))
  ;; (Compared, not taken apart: `autoload-in-progress!' takes anything. A
  ;; module with a number in its name has no file.)
  (define (wait-until-whole name)
    (if (and (pair? name) (and-map symbol? name))
        (let ((file (%module-file name)))
          (if (member file autoloads-in-progress)
              (%with-module-lock file (lambda () #f))
              (%wait-for-skipped file)))))
  ;; After the module was found: who finds one that is being loaded also finds
  ;; that somebody loads it.  And who finds that nobody does any more also finds
  ;; what they skipped.
  (define (whole name)
    (if (or (others-load?) (pair? %skipped-locks))
        (wait-until-whole name)))
  (define* (resolve-module name #:optional (autoload #t) (version #f) #:key (ensure #t))
    (let ((module (loaded name)))
      (cond
       ((and module (not version))
        (whole name)
        module)
       ((or module (not autoload))
        ;; (It has its version when it is whole.)
        (if version (whole name))
        (let ((module (general name #f version #:ensure ensure)))
          (whole name)
          module))
       (else
        (try-load-module name version)
        (general name #f #f #:ensure ensure)))))
  resolve-module)

;; The absolute name of the file that the syntax X is in, or #f.  A file found
;; on the load path has its name there as its source: boot-9 takes that name as
;; one below the current directory (docs/guile-bugs.md, G70).  The source of
;; what was typed at a prompt has a name too, `<prompt>', and no file.
(define (%syntax-file x)
  (let ((file (assq-ref (or (syntax-source x) '()) 'filename)))
    (and (string? file)
         (false-if-exception
          (canonicalize-path (or (%search-load-path file) file))))))

(define (%current-filename-macro)
  (make-syntax-transformer 'current-filename 'macro %syntax-file))

;; `load' looks beside the file it is written in.  boot-9 takes any name of a
;; source for a file; without one it looks in the current directory.
(define (%load-macro general)
  (make-syntax-transformer
   'load 'macro
   (make-variable-transformer
    (lambda (x) (general (if (%syntax-file x) x (%without-source x)))))))

(define (%without-source x)
  (define internal (resolve-module '(system syntax internal)))
  (define (part name) ((module-ref internal name) x))
  ((module-ref internal 'make-syntax)
   (part 'syntax-expression) (part 'syntax-wrap) (part 'syntax-module) #f))

;; An interface that loads its module when somebody asks for one of BINDINGS is
;; asked for every name that is looked up.  boot-9 catches whatever is thrown
;; meanwhile, also what an async throws: only the names it offers go there.
;; (`%pure?' reads BINDINGS out of the closure: effects.rs, `declines'.)
(define (%make-autoload-interface/asked general)
  (define (make-autoload-interface module name bindings)
    (let* ((interface (general module name bindings))
           (load (module-binder interface)))
      ;; (boot-9 takes anything as BINDINGS, and then each lookup warns.)
      (if (list? bindings)
          (set-module-binder! interface
            (lambda (module name define?)
              (and (memq name bindings) (load module name define?)))))
      interface))
  make-autoload-interface)

;; Once boot-9 has run.  (Not `set!': `map' would then count as a variable
;; that changes, and nothing that calls it as constant.)
(define (%after-boot)
  (set-procedure-property! %dynamic-wind 'documentation (procedure-documentation dynamic-wind))
  (variable-set! (module-variable the-root-module 'dynamic-wind) %dynamic-wind)
  (let ((resolve (module-variable the-root-module 'resolve-r6rs-interface)))
    (variable-set! resolve (%resolve-r6rs-interface/plain (variable-ref resolve))))
  ;; `%pure?' looks modules up without running Scheme.
  (%set-module-root! (resolve-module '() #f))
  ;; It gives a module without a name one, once: for `%pure?' that is no
  ;; effect, or no code that prints an object (it may hold a module) would be
  ;; pure.
  (%stand-in! module-name (lambda (m) '()))
  (%stand-in-handlers!)
  (variable-set! (module-variable the-root-module 'resolve-module)
                 (%resolve-module/loaded resolve-module))
  (variable-set! (module-variable the-root-module 'try-module-autoload) %try-module-autoload)
  (let* ((autoload (module-variable the-root-module 'make-autoload-interface))
         (user (resolve-module '(guile-user) #f))
         (make (%make-autoload-interface/asked (variable-ref autoload))))
    (variable-set! autoload make)
    ;; boot-9 has made this one already.
    (set-module-uses! user
      (map (lambda (used)
             (if (eq? (module-kind used) 'autoload)
                 (make user '(system base compile) '(compile compile-file))
                 used))
           (module-uses user))))
  (variable-set! (module-variable the-root-module 'current-filename) (%current-filename-macro))
  (let ((load (module-variable the-root-module 'load)))
    (variable-set! load (%load-macro (macro-transformer (variable-ref load)))))
  (if %autopar?
      (variable-set! (module-variable the-root-module 'map) (%map/auto map))))
