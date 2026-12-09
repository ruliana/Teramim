;;; (rvm guild) -- the `guild' subcommands that make sense on tera
;;; (tools/tera-guild):
;;;   compile [-L DIR]... FILE...   compile into tera's code cache
;;;   disassemble FILE...           print a file's rvm code
;;;   list, help
;;; Any other name runs Guile's (scripts NAME) module when one is on the
;;; load path.  There are no .go files: `compile -o' is refused.

(define-module (rvm guild)
  #:export (main))

(define (fail . strings)
  (for-each (lambda (s) (display s (current-error-port))) strings)
  (newline (current-error-port))
  (exit 1))

(define (compile . args)
  (let lp ((args args))
    (cond
     ((null? args) #t)
     ((and (string=? (car args) "-L") (pair? (cdr args)))
      (set! %load-path (cons (cadr args) %load-path))
      (lp (cddr args)))
     ((string-prefix? "-" (car args))
      (fail "tera-guild compile: unsupported option " (car args)
            "\ntera keeps compiled code in its cache (tera --cache show); "
            "`tera FILE' finds it there."))
     (else
      ;; The thunk `tera FILE' would run; making it stores the code.
      (%compile-file (canonicalize-path (car args)) "guile-user")
      (format #t "compiled ~a\n" (car args))
      (lp (cdr args))))))

(define (disassemble . files)
  (for-each (lambda (file)
              (let ((status (system* "/proc/self/exe" "--dump" file)))
                (if (not (zero? (status:exit-val status)))
                    (exit (status:exit-val status)))))
            files))

(define commands
  `(("compile" ,compile "compile FILE... into tera's code cache (-L DIR adds a load path)")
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
