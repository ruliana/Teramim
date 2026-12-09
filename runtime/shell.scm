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
  (let* ((args (program-arguments))
         (args (cons (car args) (meta-args (cdr args)))))
    ;; GUILE_AUTO_COMPILE as libguile reads it; the options may change it.
    (set! %load-should-auto-compile (not (equal? (getenv "GUILE_AUTO_COMPILE") "0")))
    (let ((form ((@ (ice-9 command-line) compile-shell-switches) args "tera")))
      ;; Compiled code here is rvm's, made by `primitive-load': boot-9's
      ;; `load' must never write Guile bytecode.
      (%rvm-auto-compile! %load-should-auto-compile)
      (set! %load-should-auto-compile #f)
      ;; scm_exit_status of what the form returns (a script quits itself).
      (let ((result (eval form (current-module))))
        (exit (cond ((null? result) 0)
                    ((not (pair? result)) 1)
                    ((integer? (car result)) (car result))
                    ((car result) 0)
                    (else 1)))))))
