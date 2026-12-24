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
     (language tree-il fix-letrec))))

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
    (emit-program (lower cps (opts-for-level level)) %cps-out live?)))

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
         (export-or-return-error
          file (lambda () (export-file file (list name) (if (eof-object? uses) #f uses) live?)))))))
  ((_ file)
   (export-or-return-error file (lambda () (export-file file '(guile-user) #f #f)))))
