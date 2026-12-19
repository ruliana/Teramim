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
      (let ((mod ((variable-ref (hashq-ref (%get-pre-modules-obarray) 'resolve-module))
                  name #:ensure #f)))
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
  (%module-ensure-local-variable module sym))

(define (interaction-environment) (current-module))


;;; ------------------------------------------------------------------
;;; Loading (libguile/load.c).

;; Files are compiled ahead by the exporter, which expands them in a
;; fixed module: "guile" (the root) or "guile-user".  Guile expands a
;; loaded file in the current module, so a file loaded from any other
;; module, unless it starts by naming its own module, is read and
;; evaluated form by form, as Guile's primitive-load does (M6).
;; So is a file that an exporter up the process chain is compiling
;; (modules that import each other): its compiled form does not exist yet.
(define %c-read read)
(define (%rvm-load-env path default)
  (let ((m (current-module)))
    (cond
     ((or (not m) (not (%module-system-booted?))) default)
     ;; (boot-9 loads files before it installs the reader.)
     ((and (not (eq? read %c-read)) (%rvm-export-cycle? path)) #f)
     ((eq? m (%root-module)) "guile")
     ((equal? (module-name m) '(guile-user)) (%rvm-user-env m))
     ((%rvm-module-file? path) default)
     (else #f))))

;; The exporter expands a file loaded from (guile-user) in a fresh user
;; module with the same imports: "guile-user ((srfi srfi-1) ...)".  What
;; a name cannot say (an interface with a selection or a renamer, a
;; macro defined in the module itself) leaves the file to the evaluator.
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
  (define (local-macro?)
    (hash-fold (lambda (sym var found)
                 (or found (and (variable-bound? var) (macro? (variable-ref var)))))
               #f (module-obarray m)))
  (let lp ((uses (module-uses m)) (names '()))
    (cond
     ((pair? uses)
      (if (default? (car uses))
          (lp (cdr uses) names)
          (let ((name (named-interface (car uses))))
            (and name (lp (cdr uses) (cons name names))))))
     ((local-macro?) #f)
     ;; (The list, empty too, says that the file is loaded: the loader
     ;; may use any of its definitions.)
     (else (string-append "guile-user " (object->string (reverse names)))))))

;; (Kernel code cannot use `@': its module references go to the root.)
(define (%rvm-eval-file path)
  ((module-ref (resolve-interface '(ice-9 ports)) 'call-with-input-file) path
    (lambda (port)
      (set-port-encoding! port (or (file-encoding port) "UTF-8"))
      (let lp ((result (if #f #f)))
        (let ((x (read port)))
          (if (eof-object? x)
              result
              (lp (primitive-eval x))))))))

;; The thunk of the file compiled.  A read or syntax error in the file
;; comes back from the compiler written, as `(KEY . ARGS)' (export.scm),
;; and is raised here, in the program that loads the file.
(define (%compile-file path env)
  (let ((r (%rvm-compile-file path env)))
    (if (string? r) (%rvm-raise-written r) r)))
(define (%rvm-raise-written s)
  (apply throw (read (open-input-string s))))
;; A read or syntax error in the program itself (main.rs): reported as an
;; error the program raised.
(define (%rvm-report-compile-error s)
  (%rvm-run-program (lambda () (%rvm-raise-written s))))

;; Whether `load' compiles the file (`tera --no-auto-compile' and
;; GUILE_AUTO_COMPILE=0 turn it off: the evaluator runs it, as in Guile).
;; Modules found on the load path are compiled either way.
(define %rvm-auto-compile? #t)
(define (%rvm-auto-compile! on?) (set! %rvm-auto-compile? on?))

(define (primitive-load path)
  (let ((hook (and (defined? '%load-hook) %load-hook)))
    (if hook (hook path)))
  ;; Guile's compiler resolves the names of a file that defines more
  ;; than one module in the wrong one (docs/guile-bugs.md, G20).
  (let ((env (and %rvm-auto-compile?
                  (%rvm-one-module-file? path)
                  (%rvm-load-env path "guile-user"))))
    (if env
        ((%compile-file path env))
        (%rvm-eval-file path))))

;; Automatic parallelism (docs/architecture.md 10.6): once a module that
;; defines the one-vector `vector-map' is loaded, its binding is wrapped
;; so that pure procedures run as latent forks ((rvm parallel)); so are
;; `vector-for-each' and srfi-43's `vector-map', `vector-map!' and
;; `vector-for-each'.
(define (%after-load name)
  ;; Guile's compiler and REPL on rvm (M6): compiling to a value goes
  ;; through rvm's backend.
  (cond ((string=? name "system/base/compile") (resolve-interface '(rvm compile)))
        ((string=? name "system/repl/common") (resolve-interface '(rvm repl)))
        ((string=? name "ice-9/eval-string") (resolve-interface '(rvm eval-string))))
  ;; G4: Guile's compiler folds a literal message of `error' into the
  ;; format string, so the throw arguments differ from the evaluator's.
  ;; With a literal message the call is left alone, to boot-9's `error'.
  (if (string=? name "language/tree-il/primitives")
      (let* ((table (module-ref (resolve-module '(language tree-il primitives))
                                '*primitive-expand-table*))
             (tree-il (resolve-interface '(language tree-il)))
             (const? (module-ref tree-il 'const?))
             (const-exp (module-ref tree-il 'const-exp))
             (expand (hashq-ref table 'error)))
        (hashq-set! table 'error
                    (lambda (src . args)
                      (if (and (pair? args) (const? (car args)) (string? (const-exp (car args))))
                          #f
                          (apply expand src args))))))
  ;; G13: Guile's `join-thread' returns when the thunk's values are
  ;; stored, which is before the thread has exited.  Wait for the exit.
  (if (string=? name "ice-9/threads")
      (let* ((m (resolve-module '(ice-9 threads)))
             (v (module-local-variable m 'join-thread))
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
                 (apply values vals)))))))
  (let ((wraps (cond ((or (string=? name "rnrs/base") (string=? name "scheme/base"))
                      '((vector-map . vector-map/auto)
                        (vector-for-each . vector-for-each/auto)))
                     ((string=? name "srfi/srfi-43")
                      '((vector-map . srfi-43-vector-map/auto)
                        (vector-map! . srfi-43-vector-map!/auto)
                        (vector-for-each . srfi-43-vector-for-each/auto)))
                     (else '()))))
    (if (and (pair? wraps) (not (getenv "RVM_NO_AUTOPAR")))
        (let ((m (resolve-module (map string->symbol (string-split name #\/))))
              (par (resolve-interface '(rvm parallel))))
          (for-each
           (lambda (w)
             (let ((v (module-local-variable m (car w))))
               (if (and v (variable-bound? v))
                   (variable-set! v ((module-ref par (cdr w)) (variable-ref v))))))
           wraps)))))

(define* (primitive-load-path name #:optional (exception-on-not-found #t))
  (let ((path (%search-load-path name)))
    (cond
     (path
      (let ((hook (and (defined? '%load-hook) %load-hook)))
        (if hook (hook path)))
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
              (if w (w)))
            (%cont-push! r i)
            (lp (+ i 1)))))
    (apply values (%resumed-values r))))

;; Pop dynamic-stack entries down to DEPTH, running unwinders.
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

(define (dynamic-wind in thunk out)
  (in)
  ((@@ primitive wind) in out)
  (call-with-values thunk
    (lambda vals
      ((@@ primitive unwind))
      (out)
      (apply values vals))))


;;; ------------------------------------------------------------------
;;; Exceptions before boot-9 (libguile/exceptions.c, throw.c).  boot-9
;;; takes %exception-handler, %active-exception-handlers and
;;; %init-exceptions! from the root module and defines throw,
;;; raise-exception and with-exception-handler.

(define %exception-handler (make-thread-local-fluid #f))
(define %active-exception-handlers (make-thread-local-fluid #f))
(define (%init-exceptions! compound with-kind-and-args quit)
  (%set-exception-types! compound with-kind-and-args quit))
(define with-exception-handler #f)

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
(define (setter proc)
  (if (and (struct? proc)
           (%applicable-with-setter? proc))
      (struct-ref proc 1)
      (let ((s (procedure-property proc 'setter)))
        (or s (scm-error 'wrong-type-arg "setter"
                         "Wrong type argument in position ~A: ~S"
                         (list 1 proc) (list proc))))))


;;; ------------------------------------------------------------------
;;; Printing (libguile/print.c).  The Rust printer prints everything that
;;; contains no struct with a printer procedure; this handles the rest.

(define (%struct-printer x)
  (and (struct? x)
       (let ((vt (struct-vtable x)))
         (and (struct-vtable? vt)
              (let ((p (struct-ref vt 3)))
                (and (procedure? p) p))))))

(define %goops-print-generics (vector #f #f))
(define (%goops-instance? x)
  (and (struct? x) (logtest (struct-ref/unboxed (struct-vtable x) 1) 512)))

(define (%print x port write?)
  (cond
   ((%print-simple x port write?) #t)
   ((and (%goops-instance? x) (vector-ref %goops-print-generics (if write? 0 1)))
    => (lambda (g) (g x port)))
   ((%struct-printer x) => (lambda (p) (p x port)))
   ((pair? x)
    (%put-string "(" port)
    (%print (car x) port write?)
    (let lp ((x (cdr x)))
      (cond
       ((null? x) (%put-string ")" port))
       ((pair? x)
        (%put-string " " port)
        (%print (car x) port write?)
        (lp (cdr x)))
       (else
        (%put-string " . " port)
        (%print x port write?)
        (%put-string ")" port)))))
   ((vector? x)
    (%put-string "#(" port)
    (let lp ((i 0))
      (when (< i (vector-length x))
        (if (> i 0) (%put-string " " port))
        (%print (vector-ref x i) port write?)
        (lp (+ i 1))))
    (%put-string ")" port))
   (else (%print-simple-force x port write?))))

(define* (write x #:optional (port (%rvm-current-output-port)))
  (%print x (%port-or-current port) #t)
  (if #f #f))
(define* (display x #:optional (port (%rvm-current-output-port)))
  (%print x (%port-or-current port) #f)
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
  (let ((port (cond ((eq? dest #t) (%rvm-current-output-port))
                    ((not dest) (open-output-string))
                    ((%rvm-output-port? dest) dest)
                    (else (scm-error 'wrong-type-arg "simple-format"
                                     "Wrong type argument in position ~A: ~S"
                                     (list 1 dest) (list dest))))))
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
                (fail "FORMAT: ~A superfluous arguments" (length args))))))
    (if (not dest) (get-output-string port) (if #f #f))))

;; srfi-13 helpers boot-9 wraps (char-set predicates arrive with srfi-14).
(define (%char-pred pred)
  (if (char? pred) (lambda (c) (char=? c pred)) pred))
(define* (string-any-c-code pred s #:optional (start 0) (end (string-length s)))
  (let ((p (%char-pred pred)))
    (let lp ((i start))
      (and (< i end) (or (p (string-ref s i)) (lp (+ i 1)))))))
(define* (string-every-c-code pred s #:optional (start 0) (end (string-length s)))
  (let ((p (%char-pred pred)))
    (let lp ((i start) (r #t))
      (if (< i end)
          (let ((v (p (string-ref s i)))) (and v (lp (+ i 1) v)))
          r))))

(define (vector-move-left! v1 start1 end1 v2 start2)
  (let lp ((i start1) (j start2))
    (when (< i end1)
      (vector-set! v2 j (vector-ref v1 i))
      (lp (+ i 1) (+ j 1)))))
(define (vector-move-right! v1 start1 end1 v2 start2)
  (let lp ((i (- end1 1)) (j (+ start2 (- end1 start1 1))))
    (when (>= i start1)
      (vector-set! v2 j (vector-ref v1 i))
      (lp (- i 1) (- j 1)))))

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
;; `array-map!' leaves the order of the calls unspecified: a pure PROC
;; runs in parallel ((rvm parallel)), the stores follow in order. If a
;; call raises, the loop in order runs again (PROC is pure) to store the
;; elements before it and raise.
(define %array-autopar 'unknown)
(define (array-map! ra0 proc . lra)
  (if (eq? %array-autopar 'unknown)
      (set! %array-autopar (not (getenv "RVM_NO_AUTOPAR"))))
  (let* ((bounds (and %array-autopar (procedure? proc) (> (%task-workers) 0) (%pure? proc)
                      (%array-check-shapes "array-map!" ra0 lra)))
         (n (and bounds (apply * (map (lambda (b) (max 0 (+ 1 (- (cadr b) (car b))))) bounds)))))
    (if (and n (> n 1)
             (catch #t
               (lambda ()
                 (let ((out ((module-ref (resolve-interface '(rvm parallel)) 'parallel-build)
                             (lambda (i)
                               (let ((idx (%array-index bounds i)))
                                 (apply proc (map (lambda (a) (apply array-ref a idx)) lra))))
                             n))
                       (k 0))
                   (%array-walk bounds
                                (lambda (idx)
                                  (apply array-set! ra0 (vector-ref out k) idx)
                                  (set! k (+ k 1))))
                   #t))
               (lambda args #f)))
        *unspecified*
        (apply array-map-in-order! ra0 proc lra))))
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
         (list 'r7rs-symbols 'boolean #f))
   ;; The printer writes escapes the way the reader takes them.
   (lambda (specs)
     (%set-print-r6rs-escapes! (caddr (assq 'r6rs-hex-escapes specs))))))
(define print-options-interface
  (%make-options-interface
   "print-options-interface"
   (list (list 'highlight-prefix 'value "{") (list 'highlight-suffix 'value "}")
         (list 'quote-keywordish-symbols 'value 'reader)
         (list 'escape-newlines 'boolean #t) (list 'r7rs-symbols 'boolean #f))
   (lambda (specs)
     (%set-print-r7rs-symbols! (caddr (assq 'r7rs-symbols specs))))))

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
;;; first use; loading eval.scm redefines `primitive-eval'.
(define (%rvm-load-eval!)
  (let ((m (current-module)))
    (dynamic-wind
      (lambda () (set-current-module (%root-module)))
      (lambda ()
        (primitive-load-path "rvm/memoize")
        (primitive-load-path "ice-9/eval"))
      (lambda () (set-current-module m)))))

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
        (reverse! acc))))
(define (filter! pred l) (filter pred l))

(define (%merge-lists a b less)
  (let lp ((a a) (b b) (acc '()))
    (cond ((null? a) (%append-reverse! acc b))
          ((null? b) (%append-reverse! acc a))
          ((less (car b) (car a)) (lp a (cdr b) (cons (car b) acc)))
          (else (lp (cdr a) b (cons (car a) acc))))))
(define (%append-reverse! rev tail)
  (if (pair? rev)
      (let ((next (cdr rev))) (set-cdr! rev tail) (%append-reverse! next rev))
      tail))
(define (%sort-list l less)
  ;; Stable bottom-up merge sort.
  (let ((n (length l)))
    (if (< n 2)
        (list-copy l)
        (let split ((l l) (n n))
          (if (= n 1)
              (list (car l))
              (let* ((h (quotient n 2)))
                (%merge-lists (split l h) (split (list-tail l h) (- n h)) less)))))))
(define (%check-less less who)
  (if (not (procedure? less))
      (scm-error 'wrong-type-arg who "Wrong type argument in position ~A: ~S"
                 (list 2 less) (list less))))
(define (sort seq less)
  (%check-less less "sort")
  (cond ((pair? seq) (%sort-list seq less))
        ((null? seq) seq)
        ((vector? seq) (list->vector (%sort-list (vector->list seq) less)))
        ((and (array? seq) (= 1 (array-rank seq)))
         (list->typed-array (array-type seq) (list (car (car (%array-bounds seq))))
                            (%sort-list (array->list seq) less)))
        (else (scm-error 'wrong-type-arg "sort" "Wrong type argument in position ~A: ~S"
                         (list 1 seq) (list seq)))))
(define (sort! seq less)
  (if (vector? seq)
      (let ((l (%sort-list (vector->list seq) less)))
        (let lp ((i 0) (l l))
          (when (pair? l) (vector-set! seq i (car l)) (lp (+ i 1) (cdr l))))
        seq)
      (if (and (array? seq) (not (pair? seq)) (= 1 (array-rank seq)))
          (let ((l (%sort-list (array->list seq) less)))
            (let lp ((i (car (car (%array-bounds seq)))) (l l))
              (when (pair? l) (array-set! seq (car l) i) (lp (+ i 1) (cdr l))))
            seq)
          (sort seq less))))
;; (scm_stable_sort answers () for #nil, scm_sort the argument.)
(define (stable-sort seq less) (if (null? seq) '() (sort seq less)))
(define stable-sort! sort!)
(define (sort-list l less) (sort l less))
(define (sort-list! l less) (sort l less))
(define (restricted-vector-sort! v less start end)
  (let ((l (%sort-list (let lp ((i (- end 1)) (acc '()))
                         (if (< i start) acc (lp (- i 1) (cons (vector-ref v i) acc))))
                       less)))
    (let lp ((i start) (l l))
      (when (pair? l) (vector-set! v i (car l)) (lp (+ i 1) (cdr l))))))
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
(define (%opt-end s rest) (if (and (pair? rest) (pair? (cdr rest))) (cadr rest) (string-length s)))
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

(define (string-index s pred . r)
  (let ((p (%char-pred pred)) (end (%opt-end s r)))
    (let lp ((i (%opt-start r)))
      (and (< i end) (if (p (string-ref s i)) i (lp (+ i 1)))))))
(define (string-index-right s pred . r)
  (let ((p (%char-pred pred)) (start (%opt-start r)))
    (let lp ((i (- (%opt-end s r) 1)))
      (and (>= i start) (if (p (string-ref s i)) i (lp (- i 1)))))))
(define string-rindex string-index-right)
(define (string-skip s pred . r)
  (let ((p (%char-pred pred)))
    (apply string-index s (lambda (c) (not (p c))) r)))
(define (string-skip-right s pred . r)
  (let ((p (%char-pred pred)))
    (apply string-index-right s (lambda (c) (not (p c))) r)))
(define (string-count s pred . r)
  (let ((p (%char-pred pred)) (end (%opt-end s r)))
    (let lp ((i (%opt-start r)) (n 0))
      (if (< i end) (lp (+ i 1) (if (p (string-ref s i)) (+ n 1) n)) n))))
(define (%string-select s pred r keep?)
  (let ((p (%char-pred pred)) (end (%opt-end s r)))
    (let lp ((i (%opt-start r)) (acc '()))
      (if (< i end)
          (let ((c (string-ref s i)))
            (lp (+ i 1) (if (eq? (not (p c)) (not keep?)) (cons c acc) acc)))
          (reverse-list->string acc)))))
(define (string-filter pred s . r)
  (if (string? pred) (%string-select pred s r #t) (%string-select s pred r #t)))
(define (string-delete pred s . r)
  (if (string? pred) (%string-select pred s r #f) (%string-select s pred r #f)))
(define (string-trim s . r)
  (let* ((pred (if (pair? r) (car r) char-set:whitespace))
         (r (if (pair? r) (cdr r) '()))
         (end (%opt-end s r))
         (i (or (string-skip s pred (%opt-start r) end) end)))
    (substring s i end)))
(define (string-trim-right s . r)
  (let* ((pred (if (pair? r) (car r) char-set:whitespace))
         (r (if (pair? r) (cdr r) '()))
         (start (%opt-start r))
         (j (string-skip-right s pred start (%opt-end s r))))
    (if j (substring s start (+ j 1)) "")))
(define (string-trim-both s . r)
  (let* ((pred (if (pair? r) (car r) char-set:whitespace))
         (r (if (pair? r) (cdr r) '()))
         (start (%opt-start r)) (end (%opt-end s r))
         (i (string-skip s pred start end)))
    (if i
        (substring s i (+ 1 (string-skip-right s pred i end)))
        "")))
(define (string-tokenize s . r)
  (let* ((cs (if (pair? r) (car r) char-set:graphic))
         (r (if (pair? r) (cdr r) '()))
         (p (%char-pred cs))
         (start (%opt-start r)) (end (%opt-end s r)))
    (let lp ((i (- end 1)) (tok-end #f) (acc '()))
      (cond
       ((< i start) (if tok-end (cons (substring s start tok-end) acc) acc))
       ((p (string-ref s i)) (lp (- i 1) (or tok-end (+ i 1)) acc))
       (tok-end (lp (- i 1) #f (cons (substring s (+ i 1) tok-end) acc)))
       (else (lp (- i 1) #f acc))))))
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
  (let lp ((i (- n 1)) (acc '()))
    (if (< i 0) (list->string acc) (lp (- i 1) (cons (proc i) acc)))))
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

(define %promise-vtable
  (make-vtable "pwpw"
               (lambda (p port)
                 (%put-string "#<promise " port)
                 (write (struct-ref p 1) port)
                 (%put-string ">" port))))
(set-struct-vtable-name! %promise-vtable 'promise)
(define (make-promise thunk)
  (if (not (thunk? thunk))
      (scm-error 'wrong-type-arg "make-promise" "Wrong type argument in position ~A: ~S"
                 (list 1 thunk) (list thunk)))
  (make-struct/no-tail %promise-vtable #f thunk))
(define (promise? x) (and (struct? x) (eq? (struct-vtable x) %promise-vtable)))
(define (force p)
  (if (not (promise? p))
      (scm-error 'wrong-type-arg "force" "Wrong type argument in position ~A: ~S"
                 (list 1 p) (list p))
      (if (struct-ref p 0)
          (struct-ref p 1)
          (let ((v ((struct-ref p 1))))
            (if (struct-ref p 0)
                (struct-ref p 1)
                (begin (struct-set! p 0 #t) (struct-set! p 1 v) v))))))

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

;; Ports that were collected open are closed, which flushes them
;; (finalize_port in ports.c).
(define (%close-dead-ports)
  (let ((p (%dead-port-pop!)))
    (when p
      (catch #t (lambda () (close-port p)) (lambda _ #f))
      (%close-dead-ports))))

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
(define (%rvm-run-async next)
  (cond ((procedure? next) (next))
        ((eq? next 'gc) (%close-dead-ports) (run-hook after-gc-hook))
        ;; The fork this thread runs was cancelled (rvm/src/runtime/tasks.rs):
        ;; its run ends here; nobody waits for its result.
        ((eq? next 'task-cancel) (if (%task-interrupt?) (throw '%task-cancelled)))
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
(define (%rvm-interrupted prim . args)
  (%rvm-run-asyncs)
  (apply prim args))
(define (call-with-blocked-asyncs thunk)
  (dynamic-wind
    (lambda () (%rvm-block-asyncs! 1))
    thunk
    (lambda () (%rvm-block-asyncs! -1))))
(define (call-with-unblocked-asyncs thunk)
  (if (zero? (%rvm-block-asyncs! 0))
      (scm-error 'misc-error "call-with-unblocked-asyncs"
                 "asyncs already unblocked" '() #f))
  (dynamic-wind
    (lambda () (%rvm-block-asyncs! -1))
    thunk
    (lambda () (%rvm-block-asyncs! 1))))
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

(define* (vector-copy! dst at src #:optional (start 0) (end (vector-length src)))
  (if (or (< at 0) (> (+ at (- end start)) (vector-length dst)))
      (scm-error 'out-of-range 'vector-copy! "Argument ~A out of range: ~S"
                 (list 2 at) (list at)))
  (if (<= at start)
      (let lp ((i start) (j at))
        (if (< i end)
            (begin (vector-set! dst j (vector-ref src i)) (lp (+ i 1) (+ j 1)))))
      (let lp ((i (- end 1)) (j (+ at (- end start 1))))
        (if (>= i start)
            (begin (vector-set! dst j (vector-ref src i)) (lp (- i 1) (- j 1)))))))

(define* (string-xcopy! target tstart s sfrom #:optional sto (start 0) (end (string-length s)))
  (let* ((len (- end start))
         (sto (or sto (+ sfrom len))))
    (do ((i sfrom (+ i 1)) (j tstart (+ j 1)))
        ((= i sto))
      (string-set! target j (string-ref s (+ start (modulo i len)))))))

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
(define (%rvm-close-finalizing prim x)
  (let ((fd+procs (%fdes-finalizers-take! x)))
    (for-each (lambda (f) (catch #t (lambda () (f (car fd+procs))) (lambda args #f)))
              (cdr fd+procs))
    (prim x)))
;; The Fibers library's own C extension (rvm/src/runtime/epoll.rs); its
;; `pipe2' is `pipe' with flags.
(%register-extension! "init_fibers_epoll"
  (cons (cons 'pipe2 pipe) (%extension-bindings "init_fibers_epoll")))

(define* (parse-path path #:optional (tail '()))
  (if (string? path)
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

;; (system vm loader) (loader.c): there are no ELF images; Guile's
;; bytecode cannot run here.  `compile' to a value goes through rvm's own
;; backend instead ((rvm compile)).
(%register-extension!
 "scm_init_loader"
 (list (cons 'load-thunk-from-file
             (lambda (file)
               (scm-error 'misc-error "load-thunk-from-file"
                          "Guile object files cannot be loaded by rvm: ~S" (list file) #f)))
       (cons 'load-thunk-from-memory
             (lambda (bv)
               (scm-error 'misc-error "load-thunk-from-memory"
                          "Guile bytecode cannot be loaded by rvm" '() #f)))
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
;; Guile 3.0.9, dumped from stock Guile.  Guile`s assembler and
;; disassembler load with them; rvm never runs Guile bytecode.
(define %guile-instruction-list (quote ((halt 0 ! X32) (instrument-entry 1 ! X32 N32) (instrument-loop 2 ! X32 N32) (call 3 ! X8_F24 X8_C24) (call-label 4 ! X8_F24 X8_C24 L32) (tail-call 5 ! X32) (tail-call-label 6 ! X32 L32) (return-values 7 ! X32) (receive 8 <- X8_F12_F12 X8_C24) (receive-values 9 ! X8_F24 B1_X7_C24) (assert-nargs-ee 10 ! X8_C24) (assert-nargs-ge 11 ! X8_C24) (assert-nargs-le 12 ! X8_C24) (assert-nargs-ee/locals 13 ! X8_C12_C12) (arguments<=? 14 ! X8_C24) (positional-arguments<=? 15 ! X8_C24 X8_C24) (bind-kwargs 16 ! X8_C24 C8_C24 X8_C24 N32) (bind-rest 17 <- X8_F24) (alloc-frame 18 ! X8_C24) (reset-frame 19 ! X8_C24) (mov 20 <- X8_S12_S12) (long-mov 21 <- X8_S24 X8_S24) (long-fmov 22 <- X8_F24 X8_F24) (push 23 ! X8_S24) (pop 24 <- X8_S24) (drop 25 ! X8_C24) (shuffle-down 26 ! X8_F12_F12) (expand-apply-argument 27 ! X32) (subr-call 28 ! X8_C24) (foreign-call 29 ! X8_C12_C12) (continuation-call 30 ! X8_C24) (compose-continuation 31 ! X8_C24) (capture-continuation 32 <- X8_S24) (abort 33 ! X32) (prompt 34 ! X8_S24 B1_X7_F24 X8_L24) (builtin-ref 35 <- X8_S12_C12) (throw 36 ! X8_S12_S12) (throw/value 37 ! X8_S24 N32) (throw/value+data 38 ! X8_S24 N32) (handle-interrupts 39 ! X32) (return-from-interrupt 40 ! X32) (call-thread 41 ! X32 C32) (call-thread-scm 42 ! X8_S24 C32) (call-thread-scm-scm 43 ! X8_S12_S12 C32) (call-scm-sz-u32 44 ! X8_S8_S8_S8 C32) (call-scm<-thread 45 <- X8_S24 C32) (call-s64<-scm 46 <- X8_S12_S12 C32) (call-scm<-u64 47 <- X8_S12_S12 C32) (call-scm<-s64 48 <- X8_S12_S12 C32) (call-scm<-scm 49 <- X8_S12_S12 C32) (call-f64<-scm 50 <- X8_S12_S12 C32) (call-u64<-scm 51 <- X8_S12_S12 C32) (call-scm<-scm-scm 52 <- X8_S8_S8_S8 C32) (call-scm<-scm-uimm 53 <- X8_S8_S8_C8 C32) (call-scm<-thread-scm 54 <- X8_S12_S12 C32) (call-scm<-scm-u64 55 <- X8_S8_S8_S8 C32) (make-short-immediate 56 <- X8_S8_I16) (make-long-immediate 57 <- X8_S24 I32) (make-long-long-immediate 58 <- X8_S24 A32 B32) (make-non-immediate 59 <- X8_S24 N32) (load-label 60 <- X8_S24 L32) (load-f64 61 <- X8_S24 AF32 BF32) (load-u64 62 <- X8_S24 AU32 BU32) (load-s64 63 <- X8_S24 AS32 BS32) (current-thread 64 <- X8_S24) (allocate-words 65 <- X8_S12_S12) (allocate-words/immediate 66 <- X8_S12_C12) (scm-ref 67 <- X8_S8_S8_S8) (scm-set! 68 ! X8_S8_S8_S8) (scm-ref/tag 69 <- X8_S8_S8_C8) (scm-set!/tag 70 ! X8_S8_C8_S8) (scm-ref/immediate 71 <- X8_S8_S8_C8) (scm-set!/immediate 72 ! X8_S8_C8_S8) (word-ref 73 <- X8_S8_S8_S8) (word-set! 74 ! X8_S8_S8_S8) (word-ref/immediate 75 <- X8_S8_S8_C8) (word-set!/immediate 76 ! X8_S8_C8_S8) (pointer-ref/immediate 77 <- X8_S8_S8_C8) (pointer-set!/immediate 78 ! X8_S8_C8_S8) (tail-pointer-ref/immediate 79 <- X8_S8_S8_C8) (atomic-scm-ref/immediate 80 <- X8_S8_S8_C8) (atomic-scm-set!/immediate 81 ! X8_S8_C8_S8) (atomic-scm-swap!/immediate 82 <- X8_S24 X8_S24 C8_S24) (atomic-scm-compare-and-swap!/immediate 83 <- X8_S24 X8_S24 C8_S24 X8_S24) (static-ref 84 <- X8_S24 R32) (static-set! 85 ! X8_S24 LO32) (static-patch! 86 ! X32 LO32 L32) (tag-char 87 <- X8_S12_S12) (untag-char 88 <- X8_S12_S12) (tag-fixnum 89 <- X8_S12_S12) (untag-fixnum 90 <- X8_S12_S12) (uadd 91 <- X8_S8_S8_S8) (usub 92 <- X8_S8_S8_S8) (umul 93 <- X8_S8_S8_S8) (uadd/immediate 94 <- X8_S8_S8_C8) (usub/immediate 95 <- X8_S8_S8_C8) (umul/immediate 96 <- X8_S8_S8_C8) (ulogand 97 <- X8_S8_S8_S8) (ulogior 98 <- X8_S8_S8_S8) (ulogsub 99 <- X8_S8_S8_S8) (ulogxor 100 <- X8_S8_S8_S8) (ursh 101 <- X8_S8_S8_S8) (srsh 102 <- X8_S8_S8_S8) (ulsh 103 <- X8_S8_S8_S8) (ursh/immediate 104 <- X8_S8_S8_C8) (srsh/immediate 105 <- X8_S8_S8_C8) (ulsh/immediate 106 <- X8_S8_S8_C8) (fadd 107 <- X8_S8_S8_S8) (fsub 108 <- X8_S8_S8_S8) (fmul 109 <- X8_S8_S8_S8) (fdiv 110 <- X8_S8_S8_S8) (u64=? 111 ! X8_S12_S12) (u64<? 112 ! X8_S12_S12) (s64<? 113 ! X8_S12_S12) (s64-imm=? 114 ! X8_S12_Z12) (u64-imm<? 115 ! X8_S12_C12) (imm-u64<? 116 ! X8_S12_C12) (s64-imm<? 117 ! X8_S12_Z12) (imm-s64<? 118 ! X8_S12_Z12) (f64=? 119 ! X8_S12_S12) (f64<? 120 ! X8_S12_S12) (=? 121 ! X8_S12_S12) (heap-numbers-equal? 122 ! X8_S12_S12) (<? 123 ! X8_S12_S12) (immediate-tag=? 124 ! X8_S24 C16_C16) (heap-tag=? 125 ! X8_S24 C16_C16) (eq? 126 ! X8_S12_S12) (j 127 ! X8_L24) (jl 128 ! X8_L24) (je 129 ! X8_L24) (jnl 130 ! X8_L24) (jne 131 ! X8_L24) (jge 132 ! X8_L24) (jnge 133 ! X8_L24) (u8-ref 134 <- X8_S8_S8_S8) (u16-ref 135 <- X8_S8_S8_S8) (u32-ref 136 <- X8_S8_S8_S8) (u64-ref 137 <- X8_S8_S8_S8) (u8-set! 138 ! X8_S8_S8_S8) (u16-set! 139 ! X8_S8_S8_S8) (u32-set! 140 ! X8_S8_S8_S8) (u64-set! 141 ! X8_S8_S8_S8) (s8-ref 142 <- X8_S8_S8_S8) (s16-ref 143 <- X8_S8_S8_S8) (s32-ref 144 <- X8_S8_S8_S8) (s64-ref 145 <- X8_S8_S8_S8) (s8-set! 146 ! X8_S8_S8_S8) (s16-set! 147 ! X8_S8_S8_S8) (s32-set! 148 ! X8_S8_S8_S8) (s64-set! 149 ! X8_S8_S8_S8) (f32-ref 150 <- X8_S8_S8_S8) (f64-ref 151 <- X8_S8_S8_S8) (f32-set! 152 ! X8_S8_S8_S8) (f64-set! 153 ! X8_S8_S8_S8) (bind-optionals 154 <- X8_F24) (call-f64<-f64 155 <- X8_S12_S12 C32) (call-f64<-f64-f64 156 <- X8_S8_S8_S8 C32) (allocate-pointerless-words 157 <- X8_S12_S12) (allocate-pointerless-words/immediate 158 <- X8_S12_C12) (s64->f64 159 <- X8_S12_S12) (call-scm-scm 160 ! X8_S12_S12 C32) (call-scm-scm-scm 161 ! X8_S8_S8_S8 C32) (call-scm-uimm-scm 162 ! X8_S8_C8_S8 C32) (jtable 163 ! X8_S24 V32_X8_L24) (make-immediate 164 <- X8_S8_ZI16) (eq-immediate? 165 ! X8_S8_ZI16) (call-scm<-scmn-scmn 166 <- X8_S24 N32 N32 C32))))
(define %guile-intrinsic-list (quote ((lookup-bound-private . 113) (lookup-bound-public . 112) (lookup-bound . 111) (lookup . 110) ($struct-set!/immediate . 109) ($struct-ref/immediate . 108) ($struct-set! . 107) ($struct-ref . 106) ($struct-vtable . 105) ($allocate-struct . 104) ($vector-set!/immediate . 103) ($vector-ref/immediate . 102) ($vector-set! . 101) ($vector-ref . 100) ($vector-length . 99) ($variable-set! . 98) ($variable-ref . 97) ($set-cdr! . 96) ($set-car! . 95) ($cdr . 94) ($car . 93) (s64->f64 . 92) (inexact . 91) (allocate-pointerless-words/freelist . 90) (allocate-pointerless-words . 89) (fatan2 . 88) (fatan . 87) (facos . 86) (fasin . 85) (ftan . 84) (fcos . 83) (fsin . 82) (fceiling . 81) (ffloor . 80) (atan2 . 79) (atan . 78) (acos . 77) (asin . 76) (tan . 75) (cos . 74) (sin . 73) (ceiling . 72) (floor . 71) (fsqrt . 70) (fabs . 69) (sqrt . 68) (abs . 67) (allocate-words/freelist . 66) (%handle-interrupt-code . 65) (unpack-values-object . 64) (push-prompt . 63) (current-module . 62) (allocate-words . 61) (get-callee-vcode . 60) (wrong-number-of-values . 59) (not-enough-values . 58) (no-values . 57) (wrong-num-args . 56) (throw/value+data . 55) (throw/value . 54) (throw . 53) (abort-to-prompt . 52) (expand-apply-argument . 51) (compose-continuation . 50) (capture-continuation . 49) (reinstate-continuation! . 48) (foreign-call . 47) (push-interrupt-frame . 46) (bind-kwargs . 45) (compute-kwargs-npositional . 44) (cons-rest . 43) (expand-stack . 42) (define! . 41) (module-variable . 40) (resolve-module . 39) (=? . 38) (<? . 37) (heap-numbers-equal? . 36) (rsh/immediate . 35) (lsh/immediate . 34) (rsh . 33) (lsh . 32) (pop-dynamic-state . 31) (push-dynamic-state . 30) (fluid-set! . 29) (fluid-ref . 28) (pop-fluid . 27) (push-fluid . 26) (unwind . 25) (wind . 24) (logsub . 23) (s64->scm . 22) (u64->scm . 21) (scm->s64 . 20) (scm->u64/truncate . 19) (scm->u64 . 18) (scm->f64 . 17) (class-of . 16) (symbol->keyword . 15) (string->symbol . 14) (string->number . 13) (string-set! . 12) (logxor . 11) (logior . 10) (logand . 9) (mod . 8) (rem . 7) (quo . 6) (div . 5) (mul . 4) (sub/immediate . 3) (sub . 2) (add/immediate . 1) (add . 0))))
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
;; apply, 2 return, 4 next, 8 abort); hooks run with the level at 0, and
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
        (run 8 3) (run 1 0) (run 4 2) (run 2 1)))
  (%rvm-run-asyncs))
(define %vm-engine 'regular)
(%register-extension!
 "scm_init_vm"
 (list (cons 'call-with-vm (lambda (proc . args) (apply proc args)))
       ;; THUNK runs with LIMIT more words of stack; running out calls
       ;; HANDLER where it happened, with the previous limit back in
       ;; place.  A handler that returns must return a new limit (vm.c);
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
               (let ((old #f))
                 (dynamic-wind
                   (lambda () (set! old (%rvm-limit-stack! limit)))
                   (lambda ()
                     (with-throw-handler 'stack-overflow
                       thunk
                       (lambda args
                         (%rvm-restore-stack-limit! old)
                         (check "call-with-stack-overflow-handler" (handler)))))
                   (lambda () (%rvm-restore-stack-limit! old))))))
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
        (vector-set! %signal-handlers signum
                     (and (procedure? handler) (cons handler flags))))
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
;; that is a copy of the stack words, and the frames picked from it.  A
;; frame is that continuation, the index of the header its callee wrote
;; (the return address there says where the frame stopped) and what
;; `%frame-data' says of it: #(kind function pc fp nlocals)
;; (rvm/src/interp/frames.rs).  Frames of both tiers look the same.
(define %frame-vtable (make-vtable "pwpwpw"))
(define %stack-vtable (make-vtable "pwpw"))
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
  (let ((data (%frame-data k h)))
    (and data (make-struct/no-tail %frame-vtable k h data))))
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
  (vector-ref (struct-ref f 2) i))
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
         ;; A loop, not `map': a stack overflow's handler makes the
         ;; stack of millions of frames in the stack's small margin.
         (frames (let lp ((hs (if (frame? obj) (or (memv (struct-ref obj 1) hs) '()) hs))
                          (acc '()))
                   (if (null? hs)
                       (reverse! acc)
                       (lp (cdr hs) (cons (%frame k (car hs)) acc))))))
    (define (prompt-fp tag)
      (or (%stack-prompt-fp k tag)
          (scm-error 'misc-error "make-stack"
                     "Prompt tag not found while narrowing stack" (list tag) #f)))
    ;; A cut that names code: a procedure, or a pair of addresses
    ;; (`program-address-range').
    (define (code-cut? cut)
      (or (procedure? cut)
          (and (pair? cut) (exact-integer? (car cut)) (exact-integer? (cdr cut)))))
    (define (in-code? f cut)
      (cond ((pair? cut)
             (let ((ip (frame-instruction-pointer f)))
               (and (<= (car cut) ip) (< ip (cdr cut)))))
            ((%frame-primitive? f) (eq? (vector-ref (struct-ref f 2) 1) cut))
            (else (eqv? (vector-ref (struct-ref f 2) 1) (%procedure-function cut)))))
    (define (cut-inner frames cut)
      (cond ((code-cut? cut)
             (let lp ((l frames))
               (cond ((null? l) l)
                     ((in-code? (car l) cut) (cdr l))
                     (else (lp (cdr l))))))
            ((exact-integer? cut)
             (list-tail frames (min (max cut 0) (length frames))))
            (else
             (let ((fp (prompt-fp cut)))
               (let lp ((l frames))
                 (if (or (null? l) (eqv? (frame-address (car l)) fp))
                     l
                     (lp (cdr l))))))))
    (define (cut-outer frames cut)
      (cond ((code-cut? cut)
             ;; Keep the frames inside the outermost frame of that code.
             (let lp ((l frames) (n 0) (keep 0))
               (cond ((null? l) (list-head frames keep))
                     ((in-code? (car l) cut) (lp (cdr l) (+ n 1) n))
                     (else (lp (cdr l) (+ n 1) keep)))))
            ((exact-integer? cut)
             (list-head frames (max 0 (- (length frames) (max cut 0)))))
            (else
             (let ((fp (prompt-fp cut)))
               (let lp ((l frames) (n 0))
                 (if (or (null? l) (eqv? (frame-address (car l)) fp))
                     (list-head frames n)
                     (lp (cdr l) (+ n 1))))))))
    (let lp ((frames frames) (args args))
      (if (or (null? frames) (null? args))
          (if (null? frames)
              #f
              (make-struct/no-tail %stack-vtable (list->vector frames) (stack-id obj)))
          (lp (cut-outer (cut-inner frames (car args))
                         (if (null? (cdr args)) 0 (cadr args)))
              (if (null? (cdr args)) '() (cddr args)))))))
(define (stack-id s)
  (cond ((eq? s #t)
         ;; (ID . PROMPT-TAG), as `%start-stack' binds it.
         (let ((stacks (fluid-ref %stacks)))
           (if (pair? stacks) (car stacks) #f)))
        ((or (%continuation? s) (frame? s)) #f)
        (else (%check-stack "stack-id" s) (struct-ref s 1))))
(define (stack-length s) (%check-stack "stack-length" s) (vector-length (struct-ref s 0)))
(define (stack-ref s i)
  (%check-stack "stack-ref" s)
  (if (not (and (exact-integer? i) (<= 0 i) (< i (stack-length s))))
      (scm-error 'out-of-range "stack-ref" "Argument ~A out of range: ~S"
                 (list 2 i) (list i)))
  (vector-ref (struct-ref s 0) i))

;; backtrace.c: the frames are printed by (system repl debug).
(define* (display-backtrace stack port #:optional first depth highlights)
  (%check-stack "display-backtrace" stack)
  (let* ((frames (struct-ref stack 0))
         (first (or first 0))
         (depth (or depth (cadr (memq 'depth (debug-options)))))
         (end (min (vector-length frames) (+ first depth))))
    ((module-ref (resolve-module '(system repl debug)) 'print-frames)
     (list->vector (list-tail (list-head (vector->list frames) end) (min first end)))
     port)))
;; backtrace.c: the message of an error, as `thread-handler` and the REPL print it.
(define (display-error frame port subr message args rest)
  (if subr
      (begin (display "In procedure " port) (display subr port) (display ": " port)))
  (if message (apply simple-format port message (or args '())))
  (newline port)
  (force-output port))
(define* (backtrace #:optional highlights)
  (let ((port (current-output-port))
        (stack (make-stack #t 1)))
    (if stack
        (begin
          (display "Backtrace:\n" port)
          (display-backtrace stack port #f #f highlights)
          (newline port)))))
(define (display-application frame . rest)
  (let ((port (if (pair? rest) (car rest) (current-output-port))))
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
     (%set-class-of-slow! (lambda (prim x) (class-of-slow x)))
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
               '("file" "string" "soft" "void" "r6rs-bytevector-input-port"
                 "r6rs-bytevector-output-port" "r6rs-custom-binary-input-port"
                 "r6rs-custom-binary-output-port" "r6rs-custom-binary-input/output-port"
                 "r6rs-transcoded-port")))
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
         (lambda* (prim obj #:optional (port (%rvm-current-output-port))) (g obj port))
         (lambda (prim . args) (apply g args))))
   (define (set-primitive-generic! subr generic)
     (unless (struct? generic)
       (scm-error 'wrong-type-arg "set-primitive-generic!"
                  "Wrong type argument in position ~A: ~S" (list 2 generic) (list generic)))
     (%set-primitive-generic! subr generic (trampoline subr generic))
     (cond ((eq? subr write) (vector-set! %goops-print-generics 0 generic))
           ((eq? subr display) (vector-set! %goops-print-generics 1 generic))))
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
;; A C extension this VM implements itself (`load-extension') has no file:
;; its library stands for the error, raised if something else is asked
;; of it than the init function `dynamic-call' knows.
(define (%foreign-library-ref name)
  (module-ref (resolve-interface '(system foreign-library)) name))
(define* (dynamic-link #:optional filename)
  (catch #t
    (lambda () ((%foreign-library-ref 'load-foreign-library) filename))
    (lambda args (lambda () (apply throw args)))))
(define (dynamic-object? obj)
  (or (procedure? obj) ((%foreign-library-ref 'foreign-library?) obj)))
(define (dynamic-pointer name obj)
  ((%foreign-library-ref 'foreign-library-pointer) (if (procedure? obj) (obj) obj) name))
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
       ;; A procedure of the C function's arity, as libguile's stubs.
       (case (length arg-types)
         ((0) (lambda () (call '())))
         ((1) (lambda (a) (call (list a))))
         ((2) (lambda (a b) (call (list a b))))
         ((3) (lambda (a b c) (call (list a b c))))
         ((4) (lambda (a b c d) (call (list a b c d))))
         ((5) (lambda (a b c d e) (call (list a b c d e))))
         ((6) (lambda (a b c d e f) (call (list a b c d e f))))
         ((7) (lambda (a b c d e f g) (call (list a b c d e f g))))
         ((8) (lambda (a b c d e f g h) (call (list a b c d e f g h))))
         (else
          (let ((n (length arg-types)))
            (letrec ((proc (lambda args
                             (unless (= (length args) n)
                               (scm-error 'wrong-number-of-args #f
                                          "Wrong number of arguments to ~A" (list proc) #f))
                             (call args))))
              proc))))))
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
       (if (= i len) acc (lp (+ i 1) (cons (logbit? i n) acc)))))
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
;;; Ports whose stream is Scheme procedures (runtime/ports.rs, K_SCHEME).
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

;; ports.c, scm_flush.
(define (%rvm-port-flush! port)
  (let ((pending (%rvm-port-pending port)))
    (if pending
        (let ((write (vector-ref (%rvm-port-procs port) 2))
              (bv (car pending)))
          (let lp ((start (cadr pending)) (count (cddr pending)))
            (if (> count 0)
                (let ((n (write port bv start count)))
                  (lp (+ start n) (- count n)))))))))
;; ports.c, scm_fill_input.
(define (%rvm-port-fill! port need grow?)
  (let ((procs (%rvm-port-procs port)))
    (if (vector-ref procs 7) (%rvm-port-flush! port))
    (let ((read (vector-ref procs 1)))
      (let lp ()
        (let ((t (%rvm-port-fill-target port need grow?)))
          (if t
              (begin
                (%rvm-port-filled! port (read port (car t) (cadr t) (cddr t)))
                (lp))))))))
;; ports.c, scm_end_input.
(define (%rvm-port-end-input! port)
  (let ((unread (car (%rvm-port-buffered port))))
    (%rvm-port-drop-input! port)
    (if (> unread 0)
        ((vector-ref (%rvm-port-procs port) 3) port (- unread) 1))))

(define (%rvm-port-fill-retry prim . args)
  (let ((s (%rvm-slow-port)))
    (%rvm-port-fill! (car s) (cadr s) (cddr s))
    (apply prim args)))
(define (%rvm-port-flush-retry prim . args)
  (%rvm-port-flush! (car (%rvm-slow-port)))
  (apply prim args))
(define (%rvm-port-end-input-retry prim . args)
  (%rvm-port-end-input! (car (%rvm-slow-port)))
  (apply prim args))
(define (%rvm-port-drain port result)
  (%rvm-port-flush! port)
  result)
(define (%rvm-flush-scheme-ports prim)
  (for-each %rvm-port-flush! (%rvm-scheme-ports-pending)))
(define (%rvm-port-for-each prim proc)
  (for-each proc (%rvm-open-ports)))
;; ports.c, close_port.
(define (%rvm-port-close-slow prim port)
  (let ((procs (%rvm-port-procs port)))
    (if (vector-ref procs 2) (%rvm-port-flush! port))
    (%rvm-port-mark-closed! port)
    (let ((close (vector-ref procs 4)))
      (if close (close port)))
    #t))
;; ports.c, scm_seek; `ftell' asks with the port alone.
(define* (%rvm-port-seek-slow prim port #:optional (offset 0) (whence 1))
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
(define* (%rvm-port-truncate-slow prim port #:optional length)
  (let ((truncate (vector-ref (%rvm-port-procs port) 5))
        (length (or length (%rvm-port-seek-slow prim port))))
    (if (not truncate)
        (scm-error 'misc-error "truncate-file" "port is not truncatable" '() #f))
    (%rvm-port-end-input! port)
    (%rvm-port-flush! port)
    (truncate port length)
    (if #f #f)))
(define (%rvm-port-input-waiting prim . args)
  (let* ((port (car (%rvm-slow-port)))
         (waiting? (vector-ref (%rvm-port-procs port) 6)))
    (or (not waiting?) (waiting? port))))

;; vports.c.  The port reads one character at a time, in its encoding,
;; and gives every write to the string procedure at once.
(define (make-soft-port pv modes)
  (if (not (and (vector? pv) (memv (vector-length pv) '(5 6))))
      (scm-error 'wrong-type-arg "make-soft-port"
                 "Wrong type argument in position ~A: ~S" (list 1 pv) (list pv)))
  (if (not (string? modes))
      (scm-error 'wrong-type-arg "make-soft-port"
                 "Wrong type argument in position ~A: ~S" (list 2 modes) (list modes)))
  (let ((write-string (vector-ref pv 1))
        (flush (vector-ref pv 2))
        (read-char (vector-ref pv 3))
        (close (vector-ref pv 4))
        (waiting (and (= (vector-length pv) 6) (vector-ref pv 5)))
        (bytes #f)
        (cur 0))
    (define (read port dst start count)
      (if (or (not bytes) (= cur (%rvm-bv-length bytes)))
          (let ((ans (read-char)))
            (cond
             ((or (not ans) (eof-object? ans)) (set! bytes #f))
             ((char? ans)
              (set! bytes (%rvm-port-encode port (string ans)))
              (set! cur 0))
             (else
              (scm-error 'wrong-type-arg "soft_port_read"
                         "Wrong type argument in position ~A: ~S"
                         (list 1 ans) (list ans))))))
      (if bytes
          (let lp ((n 0))
            (if (and (< n count) (< cur (%rvm-bv-length bytes)))
                (begin
                  (%rvm-bv-u8-set! dst (+ start n) (%rvm-bv-u8-ref bytes cur))
                  (set! cur (+ cur 1))
                  (lp (+ n 1)))
                n))
          0))
    (define (write port src start count)
      (write-string (%rvm-port-decode port src start count))
      (if flush (flush))
      count)
    (%rvm-make-scheme-port
     modes
     (vector "soft" read write #f
             (lambda (port) (if close (close)))
             #f
             (and waiting (lambda (port) (not (eqv? 0 (waiting)))))
             #f
             '(1024 . 1)
             #f)
     #t #f)))

;; r6rs-ports.c: custom binary ports and transcoded ports.
(define (%rvm-custom-binary-port mode type read! write! get-position set-position! close)
  (define (expected what)
    (lambda (port)
      (scm-error 'wrong-type-arg "custom_binary_port_seek" "Wrong type (expecting ~A): ~S"
                 (list what port) (list port))))
  (define (seek port offset whence)
    (define (set-to! offset)
      (if set-position!
          (set-position! offset)
          ((expected "seekable R6RS custom binary port") port))
      offset)
    (case whence
      ((1)
       (let ((pos (if get-position
                      (get-position)
                      ((expected "R6RS custom binary port with `port-position' support") port))))
         (if (eqv? offset 0) pos (set-to! (+ pos offset)))))
      ((0) (set-to! offset))
      (else ((expected "R6RS custom binary ports do not support `SEEK_END'") port))))
  (%rvm-make-scheme-port
   mode
   (vector type
           (and read!
                (lambda (port dst start count)
                  (let ((n (read! dst start count)))
                    (if (> n count)
                        (scm-error 'out-of-range "custom_binary_input_port_read"
                                   "Value out of range: ~S" (list n) (list n)))
                    n)))
           (and write!
                (lambda (port src start count)
                  (let ((n (write! src start count)))
                    (if (> n count)
                        (scm-error 'wrong-type-arg "custom_binary_output_port_write"
                                   "Wrong type (expecting ~A): ~S"
                                   (list "R6RS custom binary output port `write!' returned a incorrect integer" n)
                                   (list n)))
                    n)))
           seek
           (lambda (port) (if close (close)))
           #f #f
           (and set-position! #t)
           #f #f)
   #f 'error))

(%register-extension!
 "scm_init_r6rs_ports"
 (let* ((ext (%extension-bindings "scm_init_r6rs_ports"))
        (open-bv-out (cdr (assq '%open-bytevector-output-port ext)))
        (extract! (cdr (assq '%bytevector-output-port-extract! ext)))
        (get-bytevector-n! (cdr (assq 'get-bytevector-n! ext)))
        (put-bytevector (cdr (assq 'put-bytevector ext)))
;; `spread' orders the caller's procedures as read! write!
        ;; get-position set-position! close; all but the last three
        ;; are required.
        (custom
         (lambda (who mode type spread)
           (lambda (id . procs)
             (define (bad pos x)
               (scm-error 'wrong-type-arg who "Wrong type argument in position ~A: ~S"
                          (list pos x) (list x)))
             (if (not (string? id)) (bad 1 id))
             (let lp ((ps procs) (pos 2))
               (if (pair? ps)
                   (let ((optional? (<= (length ps) 3)))
                     (if (not (or (procedure? (car ps)) (and optional? (not (car ps)))))
                         (bad pos (car ps)))
                     (lp (cdr ps) (+ pos 1)))))
             (apply %rvm-custom-binary-port mode type (apply spread procs))))))
 (append
  (list
   (cons 'open-bytevector-output-port
         (lambda* (#:optional transcoder)
           (let ((port (open-bv-out)))
             (values port
                     (lambda () (extract! port))))))
   (cons 'make-custom-binary-input-port
         (custom "make-custom-binary-input-port" "r" "r6rs-custom-binary-input-port"
                 (lambda (read! get-position set-position! close)
                   (list read! #f get-position set-position! close))))
   (cons 'make-custom-binary-output-port
         (custom "make-custom-binary-output-port" "w" "r6rs-custom-binary-output-port"
                 (lambda (write! get-position set-position! close)
                   (list #f write! get-position set-position! close))))
   (cons 'make-custom-binary-input/output-port
         (custom "make-custom-binary-input/output-port" "r+"
                 "r6rs-custom-binary-input/output-port" list))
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
                    #f #f #f #f #t)
            #t #f))))
  ext)))

;;; ------------------------------------------------------------------
;;; The C half of SRFI-1 (srfi-1.c), the "scm_init_srfi_1" extension.

;;; Ported from libguile's srfi-1.c procedure by procedure: which pairs a
;;; linear-update procedure reuses, what it leaves in its argument and
;;; when it checks for a proper list are all visible to programs (Guile's
;;; srfi-1.test prints the argument after the call).  Where the C code
;;; appends through an `SCM *', this code appends to a dummy head pair.
(%register-extension!
 "scm_init_srfi_1"
 (let ((%core-delete delete) (%core-delete! delete!))
   (define (check-end who pos x)
     (unless (null? x)
       (scm-error 'wrong-type-arg who
                  "Wrong type argument in position ~A (expecting ~A): ~S"
                  (list pos "list" x) (list x))))
   (define (wrong-type who pos x)
     (scm-error 'wrong-type-arg who "Wrong type argument in position ~A: ~S"
                (list pos x) (list x)))
   (define (check-proc who pos p)
     (unless (procedure? p) (wrong-type who pos p)))
   (define (check-list who pos l)
     (unless (list? l) (wrong-type who pos l)))
   ;; list_copy_part: append copies of the first COUNT pairs of LST after
   ;; pair P; returns the last pair.
   (define (copy-part lst count p)
     (if (> count 0)
         (begin
           (unless (pair? lst) (wrong-type "list_copy_part" 0 lst))
           (let ((c (cons (car lst) '())))
             (set-cdr! p c)
             (copy-part (cdr lst) (- count 1) c)))
         p))
   (define (append-reverse rev tail)
     (if (pair? rev)
         (append-reverse (cdr rev) (cons (car rev) tail))
         (begin (check-end "append-reverse" 1 rev) tail)))
   (define (append-reverse! rev tail)
     (if (pair? rev)
         (let ((next (cdr rev)))
           (set-cdr! rev tail)
           (append-reverse! next rev))
         (begin (check-end "append-reverse!" 1 rev) tail)))
   (define (concatenate ls)
     (check-list "concatenate" 1 ls)
     (apply append ls))
   (define (concatenate! ls)
     (check-list "concatenate!" 1 ls)
     (apply append! ls))
   (define (count pred list1 . rest)
     (cond
      ((null? rest)
       (check-proc "count" 1 pred)
       (let lp ((l list1) (n 0))
         (if (pair? l)
             (lp (cdr l) (if (pred (car l)) (+ n 1) n))
             (begin (check-end "count" 2 l) n))))
      ((null? (cdr rest))
       (check-proc "count" 1 pred)
       (let lp ((l1 list1) (l2 (car rest)) (n 0))
         (cond ((not (pair? l1)) (check-end "count" 2 l1) n)
               ((not (pair? l2)) (check-end "count" 3 l2) n)
               (else (lp (cdr l1) (cdr l2)
                         (if (pred (car l1) (car l2)) (+ n 1) n))))))
      (else
       (let lp ((ls (cons list1 rest)) (n 0))
         (let chk ((l ls) (argnum 2))
           (cond ((null? l)
                  (lp (map cdr ls) (if (apply pred (map car ls)) (+ n 1) n)))
                 ((pair? (car l)) (chk (cdr l) (+ argnum 1)))
                 (else (check-end "count" argnum (car l)) n)))))))
   (define delete
     (case-lambda
       ((x lst) (%core-delete x lst))
       ((x lst pred)
        (check-proc "delete" 3 pred)
        (let ((head (cons #f '())))
          (let lp ((lst lst) (keeplst lst) (count 0) (p head))
            (if (pair? lst)
                (if (pred x (car lst))
                    (lp (cdr lst) (cdr lst) 0 (copy-part keeplst count p))
                    (lp (cdr lst) keeplst (+ count 1) p))
                (begin
                  (set-cdr! p keeplst)
                  (check-end "delete" 2 lst)
                  (cdr head))))))))
   (define delete!
     (case-lambda
       ((x lst) (%core-delete! x lst))
       ((x lst pred)
        (check-proc "delete!" 3 pred)
        (let ((head (cons #f lst)))
          (let lp ((prev head) (walk lst))
            (if (pair? walk)
                (if (pred x (car walk))
                    (begin (set-cdr! prev (cdr walk)) (lp prev (cdr walk)))
                    (lp walk (cdr walk)))
                (begin (check-end "delete!" 2 walk) (cdr head))))))))
   (define (equality who =)
     (check-proc who 2 =)
     =)
   (define* (delete-duplicates lst #:optional (= equal?))
     (let ((= (equality "delete-duplicates" =))
           (head (cons #f '())))
       (let lp ((lst lst) (keeplst lst) (count 0) (p head))
         (if (pair? lst)
             (let ((item (car lst)))
               (if (or (let mem ((l (cdr head)))
                         (and (pair? l)
                              (or (= (car l) item) (mem (cdr l)))))
                       (let mem ((i 0) (l keeplst))
                         (and (< i count) (pair? l)
                              (or (= (car l) item) (mem (+ i 1) (cdr l))))))
                   (lp (cdr lst) (cdr lst) 0 (copy-part keeplst count p))
                   (lp (cdr lst) keeplst (+ count 1) p)))
             (begin
               (check-end "delete-duplicates" 1 lst)
               (set-cdr! p keeplst)
               (cdr head))))))
   (define* (delete-duplicates! lst #:optional (= equal?))
     (if (pair? lst)
         (let ((= (equality "delete-duplicates!" =)))
           (let lp ((l lst) (endret lst))
             (let ((l (cdr l)))
               (if (pair? l)
                   (let ((item (car l)))
                     (let search ((r lst))
                       (cond ((= (car r) item) (lp l endret))
                             ((eq? r endret) (set-cdr! endret l) (lp l l))
                             (else (search (cdr r))))))
                   (begin
                     (set-cdr! endret '())
                     (check-end "delete-duplicates!" 1 l)
                     lst)))))
         (begin (check-end "delete-duplicates!" 1 lst) lst)))
   (define (length+ lst)
     (define (end hare n)
       (if (null? hare)
           n
           (scm-error 'wrong-type-arg "length+"
                      "Wrong type argument in position ~A (expecting ~A): ~S"
                      (list 1 "proper or circular list" lst) (list lst))))
     (let lp ((tortoise lst) (hare lst) (n 0))
       (if (not (pair? hare))
           (end hare n)
           (let ((hare (cdr hare)))
             (if (not (pair? hare))
                 (end hare (+ n 1))
                 (let ((hare (cdr hare)) (tortoise (cdr tortoise)))
                   (if (eq? hare tortoise)
                       #f
                       (lp tortoise hare (+ n 2)))))))))
   ;; Unlike the core list-copy, improper lists are allowed.
   (define (list-copy lst)
     (if (pair? lst)
         (let ((head (cons (car lst) (cdr lst))))
           (let lp ((last head) (from (cdr lst)))
             (if (pair? from)
                 (let ((c (cons (car from) (cdr from))))
                   (set-cdr! last c)
                   (lp c (cdr from)))
                 head)))
         lst))
   (define (lset-difference! equal lst . rest)
     (check-proc "lset-difference!" 1 equal)
     (let ((head (cons #f '())))
       (let lp ((lst lst) (pos head))
         (if (pair? lst)
             (let ((elem (car lst)))
               (if (let in-rest ((r rest) (argnum 3))
                     (and (pair? r)
                          (or (let in-list ((b (car r)))
                                (if (pair? b)
                                    (or (equal elem (car b)) (in-list (cdr b)))
                                    (begin
                                      (check-end "lset-difference!" argnum b)
                                      #f)))
                              (in-rest (cdr r) (+ argnum 1)))))
                   (lp (cdr lst) pos)
                   (begin (set-cdr! pos lst) (lp (cdr lst) lst))))
             (begin
               (check-end "lset-difference!" 2 lst)
               (set-cdr! pos '())
               (cdr head))))))
   (define (partition pred lst)
     (check-proc "partition" 1 pred)
     (let ((kept (cons #f '())) (dropped (cons #f '())))
       (let lp ((l lst) (kept-tail kept) (dropped-tail dropped))
         (if (null? l)
             (values (cdr kept) (cdr dropped))
             (begin
               (unless (pair? l) (wrong-type "partition" 2 lst))
               (let ((new-tail (cons (car l) '())))
                 (if (pred (car l))
                     (begin (set-cdr! kept-tail new-tail)
                            (lp (cdr l) new-tail dropped-tail))
                     (begin (set-cdr! dropped-tail new-tail)
                            (lp (cdr l) kept-tail new-tail)))))))))
   (define (partition! pred lst)
     (check-proc "partition!" 1 pred)
     (let ((t (cons #f '())) (f (cons #f '())))
       (let lp ((lst lst) (tp t) (fp f))
         (if (pair? lst)
             (if (pred (car lst))
                 (begin (set-cdr! tp lst) (lp (cdr lst) lst fp))
                 (begin (set-cdr! fp lst) (lp (cdr lst) tp lst)))
             (begin
               (check-end "partition!" 2 lst)
               (set-cdr! tp '())
               (set-cdr! fp '())
               (values (cdr t) (cdr f)))))))
   (define (remove pred lst)
     (check-proc "remove" 1 pred)
     (check-list "remove" 2 lst)
     (let ((head (cons #f '())))
       (let lp ((prev head) (walk lst))
         (if (pair? walk)
             (if (pred (car walk))
                 (lp prev (cdr walk))
                 (let ((c (cons (car walk) '())))
                   (set-cdr! prev c)
                   (lp c (cdr walk))))
             (cdr head)))))
   (define (remove! pred lst)
     (check-proc "remove!" 1 pred)
     (check-list "remove!" 2 lst)
     (let ((head (cons #f lst)))
       (let lp ((prev head) (walk lst))
         (if (pair? walk)
             (if (pred (car walk))
                 (begin (set-cdr! prev (cdr walk)) (lp prev (cdr walk)))
                 (lp walk (cdr walk)))
             (cdr head)))))
   (list (cons 'append-reverse append-reverse)
         (cons 'append-reverse! append-reverse!)
         (cons 'concatenate concatenate) (cons 'concatenate! concatenate!)
         (cons 'count count) (cons 'delete delete) (cons 'delete! delete!)
         (cons 'delete-duplicates delete-duplicates)
         (cons 'delete-duplicates! delete-duplicates!)
         (cons 'length+ length+) (cons 'list-copy list-copy)
         (cons 'lset-difference! lset-difference!)
         (cons 'partition partition) (cons 'partition! partition!)
         (cons 'remove remove) (cons 'remove! remove!))))

;;; ------------------------------------------------------------------
;;; Running the program (libguile's continuation barrier in scm_shell):
;;; an uncaught throw is printed before the stack unwinds, the unwind
;;; runs dynamic-wind exit thunks, then the process exits.  `quit'
;;; exits with its status after unwinding.

(define (%rvm-quit-status args)
  (cond ((null? args) 0)
        ((eq? (car args) #t) 0)
        ((eq? (car args) #f) 1)
        ((and (exact? (car args)) (integer? (car args))) (car args))
        (else 1)))

(define (%rvm-run-program thunk)
  ;; As `guile FILE' runs it: through `load', with relative port names.
  ;; Ports with Scheme procedures are flushed here; the rest when the
  ;; process exits (ports.rs, flush_all).
  (define (flush) (catch #t (lambda () (%rvm-flush-scheme-ports #f)) (lambda _ #f)))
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
    ;; The report is a program too: if it fails, the error is printed
    ;; as Guile prints it, after a line that names the report's own error.
    (catch #t
      (lambda ()
        ((module-ref (resolve-interface '(teramim errors)) 'report-error)
         port key args stack))
      (lambda (key2 . args2)
        (display "(the error report failed: " port)
        (display key2 port) (display " " port)
        (catch #t (lambda () (write args2 port)) (lambda _ #f))
        (display ")\n" port)
        (print-exception port (and stack (stack-ref stack 0)) key args)))))

;;; ------------------------------------------------------------------
;;; Two-valued integer division (libguile/numbers.c).

(define (floor/ x y) (let ((p (%floor/ x y))) (values (car p) (cdr p))))
(define (ceiling/ x y) (let ((p (%ceiling/ x y))) (values (car p) (cdr p))))
(define (truncate/ x y) (let ((p (%truncate/ x y))) (values (car p) (cdr p))))
(define (round/ x y) (let ((p (%round/ x y))) (values (car p) (cdr p))))
(define (euclidean/ x y) (let ((p (%euclidean/ x y))) (values (car p) (cdr p))))
(define (centered/ x y) (let ((p (%centered/ x y))) (values (car p) (cdr p))))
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
