;;; shell.scm -- guile's command line (scm_shell in libguile/script.c).
;;; `tera' runs this unless its first argument is a program to compile.
;;; Nothing is defined at top level: this file runs in (guile-user).
(let ()
  ;; One argument from the second line of a script (script_read_arg):
  ;; arguments end at a space, the list ends at the newline.
  (define (read-arg port)
    (let lp ((chars '()))
      (let ((c (read-char port)))
        (cond
         ((or (eof-object? c) (char=? c #\newline))
          (if (char? c) (unread-char c port))
          (and (pair? chars) (list->string (reverse chars))))
         ((char=? c #\space)
          (if (pair? chars) (list->string (reverse chars)) (lp chars)))
         ((char=? c #\\)
          (let ((e (read-char port)))
            (cond
             ((eof-object? e) (lp chars))
             ((char=? e #\n) (lp (cons #\newline chars)))
             ((char=? e #\newline) (lp chars))
             ((char<=? #\0 e #\7)
              (let digits ((n (- (char->integer e) 48)) (count 1))
                (let ((d (peek-char port)))
                  (if (and (< count 3) (char? d) (char<=? #\0 d #\7))
                      (begin (read-char port)
                             (digits (+ (* n 8) (- (char->integer d) 48)) (+ count 1)))
                      (lp (cons (integer->char n) chars))))))
             (else (lp (cons e chars))))))
         (else (lp (cons c chars)))))))
  ;; The meta switch (scm_get_meta_args): `\ FILE' stands for the
  ;; arguments on the second line of FILE, then FILE.
  (define (meta-args args)
    (if (and (pair? args) (pair? (cdr args)) (string=? (car args) "\\"))
        (let ((file (cadr args)))
          (append (call-with-input-file file
                    (lambda (port)
                      (let skip ((c (read-char port)))
                        (if (not (or (eof-object? c) (char=? c #\newline)))
                            (skip (read-char port))))
                      (let lp ((found '()))
                        (let ((arg (read-arg port)))
                          (if arg (lp (cons arg found)) (reverse found))))))
                  (list file)
                  (meta-args (cddr args))))
        args))
  ;; The options of the batch debugger, which is loaded for them alone, go
  ;; before the program's name.  RUN gets the other arguments and a
  ;; procedure to call the program with.
  (define (with-batch-options args run)
    (define (option? names) (or-map (lambda (a) (member a names)) args))
    (define (batch name) (module-ref (resolve-interface '(teramim batch)) name))
    (cond
     ((and (pair? args) (member (car args) '("-h" "--help")))
      ((@@ (ice-9 command-line) shell-usage) "tera" #f)
      (display (batch 'batch-usage))
      (display "
Commands of Teramim (each has --help):
  tera check FILE...   what is wrong in files, without running them
  tera test FILE...    run SRFI 64 tests; print the failures, exit with 1
  tera doc NAME        what a name is, and which module to import it from
  tera bundle FILE     make one file of a program, which runs without tera
  tera-repl            operate a running REPL from a shell or a program:
                       evaluate, look into errors, replace functions
Guides: share/doc/tera/agents.md and manual.md under the installation, or
https://github.com/ruliana/Teramim/tree/main/docs
")
      (exit 0))
     ((option? '("--batch" "--break" "--catch"))
      (call-with-values (lambda () ((batch 'batch-options) args))
        (lambda (options rest batch?)
          (if batch?
              (run (cons "--debug" rest)
                   (lambda (program) ((batch 'call-with-breakpoints) options program)))
              (run rest (lambda (program) (program)))))))
     (else (run args (lambda (program) (program))))))
  (define (run args call)
    ;; GUILE_AUTO_COMPILE as libguile reads it; the options may change it.
    (set! %load-should-auto-compile (not (equal? (getenv "GUILE_AUTO_COMPILE") "0")))
    (let ((form ((@ (ice-9 command-line) compile-shell-switches) (cons (car (program-arguments)) args) "tera")))
      ;; Compiled code here is rvm's, made by `primitive-load': boot-9's
      ;; `load' must never write Guile bytecode.
      (%rvm-auto-compile! %load-should-auto-compile)
      (set! %load-should-auto-compile #f)
      ;; scm_exit_status of what the form returns (a script quits itself).
      (let ((result (call (lambda () (eval form (current-module))))))
        (exit (cond ((null? result) 0)
                    ((not (pair? result)) 1)
                    ((integer? (car result)) (car result))
                    ((car result) 0)
                    (else 1))))))
  (with-batch-options (meta-args (cdr (program-arguments))) run))
