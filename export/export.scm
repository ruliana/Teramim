;;; export.scm -- compile a Scheme file with stock Guile to lowered CPS
;;; for the Rust VM.  Usage: guile export/export.scm [--env "guile"] IN.scm > OUT.cps
;;; The pipeline itself is in runtime/modules/rvm/lower.scm, which rvm's
;;; own compiler shares.

;; rvm's own modules (runtime/modules) come first, as they do at run
;; time: code must be compiled against the interface it will run with.
;; (Guile's (ice-9 futures) exports `future?' as an inlinable record
;; predicate; compiled against it, `future?' tested for Guile's record
;; type and was #f for every rvm future.) The modules load in stock Guile
;; for their interface only; they guard what needs rvm's primitives.
(define %rvm-modules
  (string-append (dirname (dirname (car (command-line)))) "/runtime/modules"))
(set! %load-path (cons %rvm-modules %load-path))

(use-modules (system base compile))

;; Stage 0 (stock Guile runs this file): Guile finds its own compiled
;; file older than our copy of a compiler pass and would interpret the
;; copy, in every export of a cold start.  Compile each once into
;; Guile's cache, where it looks next.  (Compiling a pass needs the pass
;; loaded: the compiler would otherwise find its module still empty.)
(unless (defined? '%rvm-port?)
  (for-each
   (lambda (name)
     (let* ((source (string-append %rvm-modules "/"
                                   (string-join (map symbol->string name) "/") ".scm"))
            (compiled (compiled-file-name source)))
       (unless (and (file-exists? compiled)
                    (>= (stat:mtime (stat compiled)) (stat:mtime (stat source))))
         (resolve-module name)
         (compile-file source))))
   '((language cps switch) (language cps type-fold) (language cps cse)
     (language cps specialize-numbers) (language cps rotate-loops)
     (language cps licm)
     (language tree-il peval)
     (language tree-il fix-letrec) (language tree-il letrectify))))

(use-modules (ice-9 match)
             (rvm lower))

;; Levels 0 and 1 are 2: below -O2 Guile compiles tree-il straight to
;; bytecode, with no CPS to export.
(define level
  (let ((v (getenv "RVM_OPT_LEVEL")))
    (max 2 (or (and v (string->number v)) 3))))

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
;; sees.  USES are the imports of the (guile-user) a file is loaded from,
;; #f for the program itself: only there may -O3 drop the definitions
;; that nothing in the file uses (a loader may use any of them).
;; On rvm with a cold cache, load all of the compiler (the CPS pipeline
;; and the evaluator a macro transformer needs) before the file, then
;; tell rvm the compiler's file list is complete.
(define (finish-compiler-manifest!)
  (when (defined? '%rvm-end-program-manifest)
    (compile '(lambda () 1) #:from 'scheme #:to 'cps #:env (make-fresh-user-module))
    (primitive-eval '(define-syntax rvm-seed (syntax-rules () ((_ x) x))))
    (%rvm-end-program-manifest)))

;; LIVE? is for a program at a REPL (kernel.scm, `%compile-file'): its
;; modules are not declarative, so that a definition changed at the prompt
;; is the one its callers use, and its functions keep their arguments
;; until they return, so that an error can show them.  The modules it
;; imports are loaded the same way: Guile inlines small exports of the
;; declarative ones.
(define (export-file file env-name uses live?)
  ;; Modules are declarative, as Guile compiles them (top-level
  ;; definitions may be inlined and called directly, and a definition may
  ;; use one further down: srfi-207 does).  The kernel and boot files
  ;; define no module; their definitions stay in the root module, which
  ;; is not declarative.
  (finish-compiler-manifest!)
  (when live? ((@ (system vm vm) set-default-vm-engine!) 'debug))
  (user-modules-declarative? (not live?))
  (let* ((env (if (equal? env-name '(guile-user))
                  (fresh-guile-user)
                  (resolve-module env-name)))
         ;; The imports of the module the file is loaded from.
         (_ (for-each (lambda (name) (module-use! env (resolve-interface name)))
                      (or uses '())))
         (cps (call-with-input-file file
                (lambda (port)
                  ;; As compile-file: a coding: comment, else UTF-8.
                  (set-port-encoding! port (or (file-encoding port) "UTF-8"))
                  (read-and-compile port #:from 'scheme #:to 'cps #:env env
                                    #:optimization-level level
                                    ;; Only a program's private definitions
                                    ;; may leave its module (-O3 seals them):
                                    ;; the kernel, `@@' and `eval' find a
                                    ;; library's by name, as Guile's -O2.
                                    #:opts (if (and (= level 3)
                                                    (or live?
                                                        (not (equal? env-name '(guile-user)))
                                                        uses
                                                        (reflective-file? file)))
                                               '(#:seal-private-bindings? #f)
                                               '()))))))
    ;; What the expansion loaded (modules of macros and imports): the
    ;; code cache recompiles FILE when one of them changes.
    (display "; rvm-deps" %cps-out)
    (for-each (lambda (f)
                (unless (equal? f (canonicalize-path file))
                  (display "\t" %cps-out)
                  (display f %cps-out)))
              (filter (lambda (f) (not (or (string-prefix? %guile-system-dir f)
                                           (string-prefix? %rvm-modules-dir f))))
                      (lset-difference* (loaded-module-files) %loaded-before)))
    (newline %cps-out)
    ;; In a program under a debugger a loop is as it is written: a copy of
    ;; its first turn has no variables to show.
    (let ((opts (opts-for-level level)))
      (emit-program (lower cps (if live?
                                   (cons* '(#:peel-loops? . #f) '(#:rotate-loops? . #f) opts)
                                   opts))
                    %cps-out live?))))

;; A fresh (guile-user) for the program: its imports, nothing of the
;; exporter's, under the name the program runs in.  Since Guile 3.0.10 an
;; identifier a macro introduces is looked up in the module named in its
;; syntax object (not the module of the use, when that name is unbound
;; there), and a macro the program defines can be used by a file it
;; loads: so the name compiled in is the one `resolve-module' finds at
;; run time, and during the export it is this module.
(define (fresh-guile-user)
  (let ((m (make-fresh-user-module)))
    (set-module-name! m '(guile-user))
    (module-define-submodule! (resolve-module '() #f) 'guile-user m)
    m))

;; Absolute file names of the modules loaded so far.
(define (loaded-module-files)
  (let walk ((m (resolve-module '() #f)) (acc '()))
    (hash-fold (lambda (name sub acc) (walk sub acc))
               (let ((f (module-filename m)))
                 (if (string? f)
                     (let ((abs (if (absolute-file-name? f) f (%search-load-path f))))
                       (if abs (cons (canonicalize-path abs) acc) acc))
                     acc))
               (module-submodules m))))

;; Guile's own modules (pinned with the release) and ours (part of the
;; exporter's stamp) are not recorded.
(define %guile-system-dir
  (string-append (dirname (dirname (%search-load-path "ice-9/boot-9.scm"))) "/"))
(define %rvm-modules-dir (string-append (canonicalize-path %rvm-modules) "/"))

(define (lset-difference* a b)
  (filter (lambda (x) (not (member x b))) a))

;; The output is UTF-8 whatever the locale (symbols cannot be escaped).
;; Whatever the compiled code prints while it is expanded (the LALR
;; generator reports conflicts on the current output port) goes to
;; stderr, not into the CPS.
(define %cps-out (current-output-port))
(set-port-encoding! %cps-out "UTF-8")
(set-current-output-port (current-error-port))

;; Modules of ours that replace one of Guile's: Guile would still pick
;; its own compiled file, so load ours from source now.
(for-each (lambda (f)
            (let ((path (string-append %rvm-modules "/" f)))
              (when (file-exists? path)
                (save-module-excursion (lambda () (primitive-load path))))))
          '("ice-9/futures.scm"))

(define %loaded-before (loaded-module-files))

;; A read or syntax error, or an import of a module that does not
;; exist, is the program's, not the exporter's: it goes
;; back to the loader as data, `(KEY . ARGS)' after a "; rvm-error" line,
;; with exit status 3, and the loader raises it again (kernel.scm,
;; `%compile-file'), where the error report can read the source.
(define (export-or-return-error file thunk)
  (define (return-error key . args)
    (let* ((written (lambda (x) (call-with-output-string (lambda (p) (write x p)))))
           (readable? (lambda (x) (false-if-exception
                                   (begin (call-with-input-string (written x) read) #t))))
           ;; A form that does not read back (it holds a procedure,
           ;; say) is left out; its place in the source stays.
           (args (if (readable? args)
                     args
                     (map (lambda (a) (if (readable? a) a #f)) args)))
           ;; A syntax error with no source (an `if' with five parts):
           ;; the file at least, where the report looks for the form.
           (args (match (cons key args)
                   (('syntax-error who msg #f . rest)
                    `(,who ,msg ((filename . ,(canonicalize-path file))) . ,rest))
                   (_ args))))
      (display "; rvm-error\n" %cps-out)
      (write (cons key args) %cps-out)
      (newline %cps-out)
      (force-output %cps-out)
      (primitive-exit 3)))
  ;; boot-9's `resolve-interface'.
  (define (return-missing-module key . args)
    (match args
      ((_ "~A ~S" ("no code for module" . _) . _) (apply return-error key args))
      (_ (apply throw key args))))
  (catch 'misc-error
    (lambda () (catch 'read-error (lambda () (catch 'syntax-error thunk return-error)) return-error))
    return-missing-module))

;;; The imports of a file, compiled ahead of it.
;;;
;;; Compiling a file loads the modules it imports, and each of those that
;;; is not in the code cache would be compiled at that point by another
;;; exporter (load.rs, `export'), one at a time, each starting cold.  So
;;; the exporter first reads which modules the file imports, and what these
;;; import, and compiles the ones that are missing: every file in a fork of
;;; this process, which has the compiler loaded and its code compiled, as
;;; many at a time as there are processors, a file after the files it
;;; imports.  The fork leaves no trace of one file in the next.
;;;
;;; A module can also be loaded by a call (`resolve-interface', `@'), so a
;;; quoted list that names a missing module counts too, but no file waits
;;; for it.
;;;
;;; This is only work done early.  An import that is not found by reading
;;; (one that a macro makes, say) or does not compile is left to the file
;;; that imports it: loaded on demand, with its error reported there.

(use-modules (srfi srfi-1)
             (srfi srfi-9)
             ((ice-9 threads) #:select (current-processor-count)))

;; The module names FORM imports.
(define (form-imports form)
  (define (spec-name spec)              ; NAME or (NAME #:select ...)
    (match spec
      (((? pair? name) . _) name)
      (_ spec)))
  (define (import-set-name set)         ; R6RS and R7RS
    (match set
      (((or 'only 'except 'prefix 'rename 'library) (? pair? set) . _)
       (import-set-name set))
      (((or 'for) set . _) (import-set-name set))
      (('srfi (or (? integer? n) (? srfi-keyword? (= srfi-number n))) . _)
       `(srfi ,(symbol-append 'srfi- (string->symbol (number->string n)))))
      ((? list?) (filter symbol? set))  ; (no version)
      (_ #f)))
  (define (srfi-keyword? x)             ; (srfi :1), read as a symbol
    (and (symbol? x) (srfi-number x)))
  (define (srfi-number x)
    (let ((s (symbol->string x)))
      (and (string-prefix? ":" s) (string->number (substring s 1)))))
  (define (module-imports args)
    (match args
      ((#:use-module spec . rest) (cons (spec-name spec) (module-imports rest)))
      ((_ . rest) (module-imports rest))
      (_ '())))
  (match form
    ((? (negate list?)) '())
    (('define-module _ . args) (module-imports args))
    (('use-modules . specs) (map spec-name specs))
    (('import . sets) (map import-set-name sets))
    (((or 'library 'define-library) _ . declarations)
     (append-map form-imports declarations))
    (_ '())))

;; The lists that FORM quotes, and the modules it names with `@' or
;; imports further down.
(define (form-mentions form)
  (define (data x)
    (cond ((module-name? x) (list x))
          ((list? x) (append-map data x))
          ((pair? x) (append (data (car x)) (data (cdr x))))
          (else '())))
  (let walk ((form form))
    (match form
      (((or 'quote 'quasiquote) x) (data x))
      (((or '@ '@@) name _) (list name))
      ((? list?) (append (form-imports form) (append-map walk form)))
      (_ '()))))

(define (module-name? x)
  (and (pair? x) (list? x) (and-map symbol? x)))

;; The names of the modules FILE imports, and of those it mentions.
(define (file-imports file)
  (define (names l) (delete-duplicates (filter module-name? l)))
  (let lp ((forms (readable-forms file)) (imports '()) (mentions '()))
    (match forms
      (() (values (names imports) (names mentions)))
      ((form . rest)
       (lp rest
           (append imports (form-imports form))
           (append (form-mentions form) mentions))))))

;; The forms of FILE up to one that cannot be read.
(define (readable-forms file)
  (define forms '())
  (false-if-exception
   (call-with-input-file file
     (lambda (port)
       (set-port-encoding! port (or (file-encoding port) "UTF-8"))
       (let lp ()
         (let ((form (read port)))
           (unless (eof-object? form)
             (set! forms (cons form forms))
             (lp)))))))
  (reverse forms))

;; The file that importing the module NAME would compile, or #f.
(define (import-file name)
  (and (not (module-public-interface* name))
       (let ((file (%search-load-path (string-join (map symbol->string name) "/"))))
         (and file
              (%rvm-module-file? file)
              (not (%rvm-export-cycle? file))
              file))))
(define (module-public-interface* name)
  (let ((m (resolve-module name #f #:ensure #f)))
    (and m (module-public-interface m))))

;; A file to compile.  IMPORTS are the jobs it waits for; BELOW is the
;; most work on a way from it up to the file all this is for.
(define-record-type <job>
  (make-job file chain size imports below state)
  job?
  (file job-file)
  (chain job-chain)                     ; RVM_EXPORT_CHAIN on its way here
  (size job-size)
  (imports job-imports set-job-imports!)
  (below job-below set-job-below!)
  (state job-state set-job-state!))     ; waiting, a process, done, failed

;; The jobs for what FILE imports or mentions and is not in the cache, the
;; ones with most BELOW first.  A file that imports one it is itself
;; imported by does not wait for that one.
(define (missing-imports file chain live?)
  (define seen (make-hash-table))       ; file -> job, #f: nothing to do
  (define jobs '())                     ; each before the jobs it waits for
  (define mentioned '())
  ;; The jobs for the modules FILE imports.
  (define (visit file chain above)
    (call-with-values (lambda () (file-imports file))
      (lambda (imports mentions)
        (set! mentioned (append mentions mentioned))
        (filter-map (lambda (name) (visit-module name chain above)) imports))))
  (define (visit-module name chain above)
    (let ((file (import-file name)))
      (and file
           (match (hash-get-handle seen file)
             ((_ . job) (and job (not (memq job above)) job))
             (#f
              (let ((job (and (%rvm-export-begin file "guile" live?)
                              (make-job file (string-append chain "\n" (canonicalize-path file))
                                        (stat:size (stat file)) '() 0 'waiting))))
                (hash-set! seen file job)
                (when job
                  (set-job-imports! job (visit file (job-chain job) (cons job above)))
                  (set! jobs (cons job jobs)))
                job))))))
  (visit file chain '())
  (let lp ()
    (match mentioned
      ((name . rest)
       (set! mentioned rest)
       (visit-module name chain '())
       (lp))
      (() #t)))
  (for-each (lambda (job)
              (let ((below (+ (job-below job) (job-size job))))
                (set-job-below! job below)
                (for-each (lambda (import)
                            (set-job-below! import (max below (job-below import))))
                          (job-imports job))))
            jobs)
  (stable-sort jobs (lambda (a b) (> (job-below a) (job-below b)))))

(define (export-imports! file live?)
  (define jobs (missing-imports file (or (getenv "RVM_EXPORT_CHAIN") "") live?))
  (define processors (min 8 (current-processor-count)))
  (define (state? . states) (lambda (job) (memq (job-state job) states)))
  (define (running) (filter (lambda (job) (integer? (job-state job))) jobs))
  (define (start! job)
    (let ((pid (false-if-exception (primitive-fork))))
      (when (eqv? pid 0)
        (dynamic-wind
          (const #t)
          (lambda ()
            (setenv "RVM_EXPORT_CHAIN" (job-chain job))
            (dup2 2 1)                  ; the CPS of FILE goes to 1
            (export-to-cache (job-file job) live?)
            (primitive-_exit 0))
          (lambda () (primitive-_exit 1))))
      (set-job-state! job (or pid 'failed))))
  (define (wait!)
    (match (waitpid WAIT_ANY)
      ((pid . status)
       (for-each (lambda (job)
                   (when (eqv? (job-state job) pid)
                     (set-job-state! job (if (eqv? 0 (status:exit-val status)) 'done 'failed))))
                 jobs))))
  (unless (null? jobs)
    (finish-compiler-manifest!)
    (let lp ((warm? #f))
      (for-each (lambda (job)
                  (when (any (state? 'failed) (job-imports job))
                    (set-job-state! job 'failed)))
                (filter (state? 'waiting) jobs))
      (let ((ready (filter (lambda (job)
                             (and ((state? 'waiting) job)
                                  (every (state? 'done) (job-imports job))))
                           jobs)))
        (cond
         ((and (pair? ready) (< (length (running)) processors))
          (start! (car ready))
          (lp warm?))
         ((null? (running)))
         ((and (not warm?) (pair? (filter (state? 'waiting) jobs)))
          (warm-up!)
          (lp #t))
         (else
          (wait!)
          (lp warm?)))))))

;; Export FILE, a module, into the code cache.
(define (export-to-cache file live?)
  (let ((begun (%rvm-export-begin file "guile" live?)))
    (when begun
      (%rvm-export-store file "guile" live? begun
                         (call-with-output-string
                           (lambda (port)
                             (set! %cps-out port)
                             (export-file file '(guile) #f live?)))))))

;; Compile a module of ordinary size for nothing, so that the code of the
;; compiler is compiled itself before the next forks.
(define (warm-up!)
  (call-with-input-file (%search-load-path "ice-9/pretty-print.scm")
    (lambda (port)
      (match (read port)
        (('define-module _ . args)
         (let ((text (call-with-output-string
                       (lambda (out)
                         (write `(define-module (rvm warm-up) ,@args) out)
                         (let lp ()
                           (let ((form (read port)))
                             (unless (eof-object? form)
                               (write form out)
                               (lp))))))))
           (emit-program
            (lower (call-with-input-string text
                     (lambda (port)
                       (read-and-compile port #:from 'scheme #:to 'cps
                                         #:env (make-fresh-user-module)
                                         #:optimization-level level)))
                   (opts-for-level level))
            (%make-void-port "w") #f)))))
    #:encoding "UTF-8")
  (hashq-remove! (module-submodules (resolve-module '(rvm) #f)) 'warm-up))

(define (export-program file env-name uses live?)
  (export-or-return-error
   file
   (lambda ()
     (when (defined? '%rvm-export-begin)
       (export-imports! file live?))
     (export-file file env-name uses live?))))

(match (command-line)
  ((_ "--env" env file)
   ;; "guile", "guile-user" or "guile-user ((srfi srfi-1) ...)" (and a
   ;; comment that names the load path, load.rs `env_on_path'), after
   ;; "live" for a program at a REPL.
   (call-with-input-string env
     (lambda (port)
       (let* ((first (read port))
              (live? (eq? first 'live))
              (name (if live? (read port) first))
              (uses (read port)))
         (export-program file (list name) (if (eof-object? uses) #f uses) live?)))))
  ((_ file)
   (export-program file '(guile-user) #f #f)))
