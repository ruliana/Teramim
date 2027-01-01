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
  (user-modules-declarative? (not live?))
  (let* ((env (if (equal? env-name '(guile-user))
                  (fresh-guile-user)
                  (resolve-module env-name)))
         ;; The imports of the module the file is loaded from.
         (_ (for-each (lambda (name) (module-use! env (resolve-interface name)))
                      (or uses '())))
         ;; In a program under a debugger a loop is as it is written: a copy
         ;; of its first turn has no variables to show.
         (opts (if live?
                   (cons* '(#:peel-loops? . #f) '(#:rotate-loops? . #f) (opts-for-level level))
                   (opts-for-level level)))
         (compile-port
          (lambda (port)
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
                                         '()))))
         (text (call-with-input-file file
                 (lambda (port)
                   ;; As compile-file: a coding: comment, else UTF-8.
                   (set-port-encoding! port (or (file-encoding port) "UTF-8"))
                   (catch #t
                     (lambda () (cps-text (compile-port port) opts live?))
                     (lambda (key . args)
                       (if (or (own-file? file) (memq key '(quit signal out-of-memory)))
                           (apply throw key args))
                       (evaluated-text file port key args opts)))))))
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
    (display text %cps-out)))

(define (cps-text cps opts live?)
  (call-with-output-string
    (lambda (port) (emit-program (lower cps opts) port live?))))

;; What stands for the code of FILE when it cannot be compiled: a program
;; that has the evaluator run the file, form by form (kernel.scm,
;; `%rvm-eval-file'), as Guile does when its auto-compilation fails.  Many
;; a file runs that does not compile: a macro calls a procedure that the
;; file defines without `eval-when', or a form puts a procedure in its
;; expansion, or the load path is set by an ordinary form before the
;; import that needs it.  What is wrong with the program itself, a syntax
;; error say, it meets again where the program is when it gets there.
;;
;; The first line is the error, `(KEY . ARGS)', for who wants code and
;; nothing else (`tera-guild compile', `tera bundle').
(define (evaluated-text file port key args opts)
  (define (written x) (call-with-output-string (lambda (p) (write x p))))
  ;; A form that does not read back (it holds a procedure, say) is left
  ;; out; its place in the source stays.
  (define (readable x)
    (and (false-if-exception (begin (call-with-input-string (written x) read) #t))
         x))
  (define error
    (match (cons key (if (readable args) args (map readable args)))
      ;; A syntax error with no source (an `if' with five parts): the file
      ;; at least, where the report looks for the form.
      (('syntax-error who msg #f . rest)
       `(syntax-error ,who ,msg ((filename . ,(canonicalize-path file))) . ,rest))
      (error error)))
  ;; The end of the form that does not compile, or 0 when the file could be
  ;; read and expanded to its end (`read-and-compile' closes it then).
  (define position (if (port-closed? port) 0 (ftell port)))
  (define message
    (call-with-output-string
      (lambda (port) (print-exception port #f key args))))
  (string-append
   "; rvm-evaluated " (string-map (lambda (c) (if (char=? c #\newline) #\space c)) (written error)) "\n"
   (cps-text (compile `((@@ (guile) %rvm-eval-file) ,(canonicalize-path file) ,position ,message)
                      #:from 'scheme #:to 'cps #:env (make-fresh-user-module)
                      #:optimization-level level)
             opts #f)))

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

;; Teramim's own files and Guile's are compiled, or the build fails: run by
;; the evaluator they would be slow, and nobody would know.
(define %rvm-runtime-dir (string-append (dirname (canonicalize-path %rvm-modules)) "/"))
(define (own-file? file)
  (let ((file (canonicalize-path file)))
    (or (string-prefix? %rvm-runtime-dir file)
        (string-prefix? %guile-system-dir file)
        (string=? file (canonicalize-path (car (command-line)))))))

;;; The imports of a file, compiled ahead of it.
;;;
;;; Compiling a file loads the modules it imports, and each of those that
;;; is not in the code cache would be evaluated from its source (load.rs,
;;; `%rvm-no-code?'), in every process that needs it.  So the exporter first reads which modules the file imports, and what these
;;; import, and compiles the ones that are missing: every file in a fork of
;;; this process, which has the compiler loaded and its code compiled, as
;;; many at a time as there are processors, a file after the files it
;;; imports.  The fork leaves no trace of one file in the next.
;;;
;;; A module can also be loaded by a call (`resolve-interface', `@'), so a
;;; quoted list that names a missing module counts too, but no file waits
;;; for it.
;;;
;;; An import that is not found by reading (one that a macro makes, or an
;;; autoload that the expansion uses) has no compiled code yet: whoever
;;; compiles the file evaluates it.

(use-modules (srfi srfi-1)
             (srfi srfi-9)
             ((ice-9 threads) #:select (current-processor-count)))

;; Files to compile together: one, or several that import each other in a
;; circle.  IMPORTS are the jobs it waits for; BELOW is the most work on a
;; way from it up to the file all this is for.
(define-record-type <job>
  (make-job files size imports below state)
  job?
  (files job-files)
  (size job-size)
  (imports job-imports)
  (below job-below set-job-below!)
  (state job-state set-job-state!))     ; waiting, a process, done, failed

(define (job files imports)
  (make-job files (apply + (map (lambda (file) (stat:size (stat file))) files))
            imports 0 'waiting))

;; The jobs for what the file TOP imports or mentions and is not in the
;; cache, the ones with most BELOW first; and the module name of each file.
;; ABOVE are files that exporters up the process chain are compiling.
;;
;; The groups of files that import each other are found with Tarjan's
;; algorithm.  TOP is in one too, although another process compiles it: who
;; loads the others of its group evaluates it, and so needs all it imports.
(define (missing-imports top above live?)
  (define names (make-hash-table))      ; file -> module name
  (define seen (make-hash-table))       ; file -> number, then job; or #f: nothing to do
  (define waits (make-hash-table))      ; file -> jobs
  (define number 0)
  (define stack '())                    ; files whose group is not known yet
  (define jobs '())                     ; each before the jobs it waits for
  (define mentioned '())
  ;; The file that importing the module NAME would compile, or #f; as the
  ;; load path names it (load.rs, `take_shipped').
  (define (missing name)
    (and (not (module-public-interface* name))
         (let* ((found (%search-load-path (string-join (map symbol->string name) "/")))
                (real (and found (canonicalize-path found)))
                (file (if (equal? real top) top found)))
           (and file
                (%rvm-module-file? file)
                (match (hash-get-handle seen file)
                  ((_ . job) (and job file))
                  (#f
                   (hash-set! names file name)
                   (or (and (not (member real above))
                            (%rvm-export-begin file "guile" live?)
                            file)
                       (begin (hash-set! seen file #f) #f))))))))
  ;; The job of FILE, or the least number on the stack that it leads to.
  (define (visit file)
    (define me (begin (set! number (1+ number)) number))
    (hash-set! seen file me)
    (set! stack (cons file stack))
    (call-with-values (lambda () ((@ (rvm imports) file-imports) file))
      (lambda (imports mentions)
        (set! mentioned (append mentions mentioned))
        (let* ((found (map (lambda (file) (or (hash-ref seen file) (visit file)))
                           (filter-map missing imports)))
               (least (apply min me (filter number? found))))
          (hash-set! waits file (filter job? found))
          (if (< least me)
              least
              (call-with-values (lambda () (break (lambda (f) (string=? f file)) stack))
                (lambda (others rest)
                  (let* ((group (cons file others))
                         (new (job (delete top group)
                                   (delete-duplicates (append-map (lambda (f) (hash-ref waits f)) group)
                                                      eq?))))
                    (set! stack (cdr rest))
                    (for-each (lambda (f) (hash-set! seen f new)) group)
                    (set! jobs (cons new jobs))
                    new))))))))
  (visit top)
  (let lp ()
    (match mentioned
      ((name . rest)
       (set! mentioned rest)
       (let ((file (missing name)))
         (when (and file (not (hash-ref seen file)))
           (visit file)))
       (lp))
      (() #t)))
  (for-each (lambda (job)
              (let ((below (+ (job-below job) (job-size job))))
                (set-job-below! job below)
                (for-each (lambda (import)
                            (set-job-below! import (max below (job-below import))))
                          (job-imports job))))
            jobs)
  (values (stable-sort (remove (lambda (job) (null? (job-files job))) jobs)
                       (lambda (a b) (> (job-below a) (job-below b))))
          names))
(define (module-public-interface* name)
  (let ((m (resolve-module name #f #:ensure #f)))
    (and m (module-public-interface m))))

(define (export-imports! file live?)
  (define top (canonicalize-path file))
  (define chain (or (getenv "RVM_EXPORT_CHAIN") ""))
  ;; In a process of its own.  Files that import each other: all are
  ;; evaluated first, once, and then each is compiled in a fork that has
  ;; the others, as Guile compiles them in the process that loaded them.
  (define (compile! names files)
    (setenv "RVM_EXPORT_CHAIN" (string-join (cons chain (map canonicalize-path files)) "\n"))
    (match files
      ((file) (export-to-cache file live?))
      (_
       (for-each (lambda (file)
                   (false-if-exception (resolve-interface (hash-ref names file))))
                 files)
       (run-jobs! (map (lambda (file) (job (list file) '())) files)
                  (lambda (files) (export-to-cache (car files) live?))))))
  (call-with-values (lambda () (missing-imports top (string-split chain #\newline) live?))
    (lambda (jobs names)
      (unless (null? jobs)
        (finish-compiler-manifest!)
        (run-jobs! jobs (lambda (files) (compile! names files)))))))

;; Call COMPILE! with the files of each job, in a fork of this process, as
;; many at a time as there are processors, a job after the ones it waits for.
(define (run-jobs! jobs compile!)
  (define processors (min 8 (current-processor-count)))
  (define (state? . states) (lambda (job) (memq (job-state job) states)))
  (define (running) (filter (lambda (job) (integer? (job-state job))) jobs))
  (define (start! job)
    (let ((pid (false-if-exception (primitive-fork))))
      (when (eqv? pid 0)
        (dynamic-wind
          (const #t)
          (lambda ()
            (dup2 2 1)                  ; the CPS of the file all this is for goes to 1
            (compile! (job-files job))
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
        (lp warm?))))))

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
  ;; (Live: the imports are, too.)
  (when live? ((@ (system vm vm) set-default-vm-engine!) 'debug))
  (when (defined? '%rvm-export-begin)
    (export-imports! file live?))
  (export-file file env-name uses live?))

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
