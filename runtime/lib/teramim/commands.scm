;;; commands.scm -- the commands that Teramim adds to the prompt.  What
;;; they do is in repl.scm, where the programs connected to the REPL
;;; reach it too (nrepl.scm).
(define-module (teramim commands)
  #:use-module (system repl common)
  #:use-module (system repl command)
  #:use-module (system repl debug)
  #:use-module (srfi srfi-1)
  #:use-module (ice-9 match)
  #:use-module (ice-9 rdelim)
  #:use-module (ice-9 readline)
  #:use-module (teramim definitions)
  #:use-module (teramim repl))

(define (stopped-error)
  (or (current-error) (error "no error stopped a program here")))

;; Leave this prompt, and go on with the program it stopped.
(define (go-on! thunk)
  (set-error-restart! (current-error) thunk)
  (throw 'quit))

(define-meta-command ((retry debug) repl #:optional frame)
  "retry [FRAME]
Make the call that failed again, and go on from there.

It is the call of the selected frame, or of FRAME: its number, or the name
of its procedure.  What it had done before the error is done again."
  (let ((e (stopped-error)))
    (go-on! (error-retry e (if frame
                               (error-frame-index e frame)
                               (debug-index (repl-debug repl)))))))

(define-meta-command ((return debug) repl (form))
  "return EXP
Go on as if the call of the selected frame had returned the value of EXP."
  (let ((e (stopped-error)))
    (call-with-values (repl-prepare-eval-thunk repl (repl-parse repl form))
      (lambda vals
        (go-on! (error-return e (debug-index (repl-debug repl))
                              (lambda () (apply values vals))))))))

;;; Files and definitions.

;; Guile's command, but the value of an option may also be `on' or `off'.
(define-meta-command (option repl . args)
  "option [NAME] [EXP]
List/show/set options."
  (match args
    (() (for-each (lambda (o) (format #t "  ~A~24t~A\n" (car o) (cadr o)))
                  (repl-options repl)))
    ((name) (format #t "~a~%" (repl-option-ref repl name)))
    ((name value)
     (repl-option-set! repl name
                       (case value
                         ((on) #t)
                         ((off) #f)
                         (else (eval value (current-module))))))))

(define-meta-command (reload repl . args)
  "reload [MODULE]
Run the definitions that changed in the files of the program, or load
MODULE again whole.

Files reload by themselves when they change; `,option reload off' leaves
it to this command."
  (match args
    (() (match (reload-changed!)
          (() (display "nothing changed\n"))
          (lines (for-each (lambda (l) (display l) (newline)) lines))))
    ((name) (reload-module (resolve-module (if (list? name) name (list name)))))))

(define (show-changes l)
  (for-each (lambda (c n) (format #t "~3d  ~a~%" n (change-description c)))
            l (iota (length l) 1)))

(define-meta-command ((changes module) repl)
  "changes
List the definitions made at a prompt that no file has yet, and who made
them."
  (match (changes)
    (() (display "every definition is in its file\n"))
    (l (show-changes l))))

(define (ask question)
  (let ((line (if (eq? (current-input-port) (readline-port))
                  (readline question)
                  (begin (display question) (read-line)))))
    (if (eof-object? line) "" (string-trim-both line))))

;; The changes that the words choose, by number or by name.
(define (choose l words)
  (define (one word)
    (or (match (string->number word)
          ((? exact-integer? n) (and (<= 1 n (length l)) (list (list-ref l (- n 1)))))
          (_ (match (filter (lambda (c) (string=? word (change-label c))) l)
               (() #f)
               (found found))))
        (error (string-append "no such change: " word))))
  (if (equal? words '("all"))
      l
      (delete-duplicates (append-map one words) eq?)))

(define-meta-command ((save module) repl . names)
  "save [NAME ...]
Write definitions made at a prompt to their files.

Shows the list to choose from, unless NAMEs, or `all', say which."
  (define (words s)
    (string-tokenize s (char-set-complement (char-set-adjoin char-set:whitespace #\,))))
  (match (changes)
    (() (display "every definition is in its file\n"))
    (l
     (let ((chosen (choose l (if (null? names)
                                 (begin
                                   (show-changes l)
                                   (words (ask "Save which? (numbers, or all; Enter: none) ")))
                                 (map (lambda (n) (object->string n display)) names)))))
       (define (save! l . path)
         (unless (null? l)
           (for-each (lambda (line) (display line) (newline))
                     (apply save-changes! l path))))
       (call-with-values (lambda () (partition change-file chosen))
         (lambda (placed new)
           (save! placed)
           (unless (null? new)
             (let ((path (ask (format #f "File for ~a? (Enter: do not save) "
                                      (string-join (map change-label new) ", ")))))
               (unless (string-null? path) (save! new path))))))))))
