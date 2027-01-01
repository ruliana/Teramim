;;; (rvm guild) -- the `guild' subcommands that make sense on tera
;;; (tools/tera-guild):
;;;   compile [-L DIR]... FILE...   compile into tera's code cache
;;;   compile -o OUT FILE...        compile into files a library ships
;;;   disassemble FILE...           print a file's rvm code
;;;   list, help
;;; Any other name runs Guile's (scripts NAME) module when one is on the
;;; load path.

(define-module (rvm guild)
  #:export (main))

(define (fail . strings)
  (for-each (lambda (s) (display s (current-error-port))) strings)
  (newline (current-error-port))
  (exit 1))

;; Takes the options that the build files of libraries give Guile's `guild
;; compile'.
(define (compile . args)
  (define output #f)
  ;; The value of the option SHORT or LONG that ARGS start with and the
  ;; arguments after it, or #f.
  (define (option args short long)
    (let ((arg (car args))
          (long= (string-append long "=")))
      (cond
       ((or (string=? arg short) (string=? arg long))
        (if (null? (cdr args))
            (fail "tera-guild compile: " arg " needs a value"))
        (cdr args))
       ((string-prefix? long= arg)
        (cons (substring arg (string-length long=)) (cdr args)))
       ((and (string-prefix? short arg) (not (string-prefix? "--" arg)))
        (cons (substring arg (string-length short)) (cdr args)))
       (else #f))))
  (define (check r)
    (if (string? r) (%rvm-raise-written r)))
  (define (compile-1 file)
    (let ((file (canonicalize-path file)))
      (cond
       (output
        ;; As a module on the load path is compiled, whoever imports it.
        (check (%rvm-ship-file file "guile" #f output)))
       ;; The thunk `tera FILE' would run; making it stores the code.
       (else
        (check (%rvm-compiles? file "guile-user" #f))
        (%compile-file file "guile-user"))))
    (format #t "compiled ~a\n" file))
  (let lp ((args args) (files '()))
    (cond
     ((null? args)
      (let ((files (reverse files)))
        (if (and output (pair? files) (pair? (cdr files)) (not (file-is-directory? output)))
            (fail "tera-guild compile: -o must name a directory for more than one file"))
        (for-each compile-1 files)))
     ((option args "-L" "--load-path")
      => (lambda (args)
           (set! %load-path (cons (car args) %load-path))
           (lp (cdr args) files)))
     ((option args "-C" "--load-compiled-path")
      => (lambda (args)
           (set! %load-compiled-path (cons (car args) %load-compiled-path))
           (lp (cdr args) files)))
     ((option args "-o" "--output")
      => (lambda (args)
           (set! output (car args))
           (lp (cdr args) files)))
     ((option args "-O" "--optimize")
      => (lambda (args)
           (if (not (member (car args) '("0" "1" "2" "3")))
               (fail "tera-guild compile: -O takes a level, 0 to 3"))
           (setenv "RVM_OPT_LEVEL" (car args))
           (lp (cdr args) files)))
     ;; (The compiler gives no warnings.)
     ((option args "-W" "--warn") => (lambda (args) (lp (cdr args) files)))
     ;; The code is the same for every machine tera runs on.
     ((option args "-T" "--target")
      => (lambda (args)
           (if (not (or-map (lambda (cpu) (string-prefix? cpu (car args)))
                            '("x86_64-" "aarch64-" "arm64-")))
               (fail "tera-guild compile: tera does not run on " (car args)))
           (lp (cdr args) files)))
     ((string-prefix? "-" (car args))
      (fail "tera-guild compile: unsupported option " (car args)))
     (else (lp (cdr args) (cons (car args) files))))))

(define (disassemble . files)
  (for-each (lambda (file)
              (let ((status (system* "/proc/self/exe" "--dump" file)))
                (if (not (zero? (status:exit-val status)))
                    (exit (status:exit-val status)))))
            files))

(define commands
  `(("compile" ,compile "compile FILE... into tera's code cache (-L DIR adds a load path),
               or with -o into the .go file or directory that a library ships")
    ("disassemble" ,disassemble "print the rvm code of FILE...")
    ("list" ,(lambda _ (list-commands)) "list the commands")
    ("help" ,(lambda _ (list-commands)) "show this help")))

(define (list-commands)
  (display "Usage: tera-guild COMMAND [ARGS]\n\nCommands:\n")
  (for-each (lambda (c)
              (format #t "  ~a~a~a\n" (car c)
                      (make-string (- 13 (string-length (car c))) #\space)
                      (caddr c)))
            commands)
  (display "\nAny other COMMAND runs Guile's (scripts COMMAND), when installed.\n"))

;; ARGS: the command line, program name first.
(define (main args)
  (let* ((args (cdr args))
         (name (if (null? args) "help" (car args)))
         (rest (if (null? args) '() (cdr args))))
    (cond
     ((assoc name commands)
      => (lambda (c) (apply (cadr c) rest)))
     ((false-if-exception (resolve-interface (list 'scripts (string->symbol name))))
      => (lambda (mod) (exit (apply (module-ref mod 'main) rest))))
     (else (fail "tera-guild: unknown command " name)))))
