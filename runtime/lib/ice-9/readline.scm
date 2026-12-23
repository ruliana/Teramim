;;; (ice-9 readline): line editing and history for interactive input.
;;;
;;; Teramim's own module with the interface the Guile manual documents
;;; ("Readline Support").  Guile's module is GPL and binds GNU readline;
;;; this one is written from the documented interface over the line
;;; editor in rvm/src/runtime/readline.rs.

(define-module (ice-9 readline)
  #:use-module (ice-9 session)
  #:use-module (ice-9 regex)
  #:use-module (ice-9 ftw)
  #:export (readline
            add-history read-history write-history clear-history
            readline-port activate-readline
            set-readline-prompt!
            set-readline-input-port! set-readline-output-port!
            set-readline-read-hook!
            filename-completion-function
            apropos-completion-function
            make-completion-function
            with-readline-completion-function
            *readline-completion-function*
            readline-options readline-enable readline-disable)
  #:export-syntax (readline-set!))

;;; Options, with the interface of the other option sets
;;; (read-options, debug-options): history-file, history-length,
;;; bounce-parens.

(define %options
  (list (list 'history-file #t "Use history file.")
        (list 'history-length 200 "History length.")
        (list 'bounce-parens 500
              "Time (ms) to show matching opening parenthesis (0 = off).")))

(define (option name)
  (or (assq name %options)
      (scm-error 'misc-error "readline-options" "Unknown option name: ~S"
                 (list name) #f)))

(define (option-ref name) (cadr (option name)))

(define (option-set! name value)
  (set-car! (cdr (option name)) value)
  (case name
    ((history-length) (%readline-history-length! value))
    ((bounce-parens) (%readline-bounce-parens! (and value (not (eqv? value 0)))))))

(define (options->list)
  (let lp ((l %options))
    (cond ((null? l) '())
          ((boolean? (cadr (car l)))
           (if (cadr (car l)) (cons (caar l) (lp (cdr l))) (lp (cdr l))))
          (else (cons* (caar l) (cadr (car l)) (lp (cdr l)))))))

(define (readline-options . args)
  (cond ((null? args) (options->list))
        ((list? (car args))
         ;; A list as `readline-options' returns it sets every option.
         (let ((old (options->list)))
           (for-each (lambda (o) (if (boolean? (cadr o)) (option-set! (car o) #f)))
                     %options)
           (let lp ((l (car args)))
             (cond ((null? l) old)
                   ((boolean? (option-ref (car l)))
                    (option-set! (car l) #t)
                    (lp (cdr l)))
                   (else
                    (option-set! (car l) (cadr l))
                    (lp (cddr l)))))))
        (else
         (for-each (lambda (o)
                     (display (car o))
                     (display #\tab)
                     (display (if (boolean? (cadr o)) (if (cadr o) 'yes 'no) (cadr o)))
                     (display #\tab)
                     (display (caddr o))
                     (newline))
                   %options))))

(define (readline-enable . names)
  (for-each (lambda (n) (option-set! n #t)) names)
  (options->list))

(define (readline-disable . names)
  (for-each (lambda (n) (option-set! n #f)) names)
  (options->list))

(define-syntax-rule (readline-set! name value)
  (begin (option-set! 'name value) (options->list)))

;;; History.

(define (add-history line) (%readline-add-history line))
(define (read-history file) (%readline-read-history file))
(define (write-history file) (%readline-write-history file))
(define (clear-history) (%readline-clear-history))

;;; Reading a line.  The editor owns the terminal; the ports given to
;;; set-readline-input-port! and set-readline-output-port! are kept for
;;; programs that ask for them back, and output is flushed before the
;;; editor draws its prompt.

(define %input-port (current-input-port))
(define %output-port (current-output-port))
(define (set-readline-input-port! port) (set! %input-port port))
(define (set-readline-output-port! port) (set! %output-port port))

(define* (readline #:optional (prompt ""))
  "Read a line from the terminal with editing, after showing PROMPT.
The result is the line without its newline, or the end-of-file object."
  (read-input prompt #f))

;; With EXPRESSION?, Enter inside an unfinished expression starts a new
;; line of it instead of ending the input.
(define (read-input prompt expression?)
  (force-output (current-output-port))
  (force-output %output-port)
  (let ((line (%readline (if (string? prompt) prompt (object->string prompt display))
                          expression?)))
    ;; #f: the user interrupted; the signal's handler runs first.
    (or line (read-input prompt expression?))))

;;; What was typed so far, newest first: the source text of the code
;;; that the readline port gave, for error reports.  Its file name is
;;; that of the port.  (system repl error-handling) reads it; it is not
;;; part of the documented interface.

(define %typed '())
(define (typed-text) (string-concatenate-reverse %typed))
;; The last input was no expression: keep only its line breaks, so that
;; the lines after it keep their numbers.
(define (forget-typed-line!)
  (if (pair? %typed)
      (set! %typed (cons (string-filter #\newline (car %typed)) (cdr %typed)))))

;;; The readline port: characters come from lines the editor reads.
;;; The first line of a datum is read with the prompt, the lines after
;;; it with the continuation prompt, until the reader of the port says
;;; that a new datum starts (`set-readline-prompt!').

(define %prompt "")
(define %continuation-prompt "... ")
(define %fresh? #t)
(define %read-hook #f)
(define %buffer "")
(define %at 0)

(define* (set-readline-prompt! prompt #:optional (continuation "... "))
  (set! %prompt prompt)
  (set! %continuation-prompt continuation)
  (set! %fresh? #t))

(define (set-readline-read-hook! thunk) (set! %read-hook thunk))

(define (prompt->string p)
  (cond ((string? p) p)
        ((procedure? p) (prompt->string (p)))
        (else (object->string p display))))

(define (fill-buffer!)
  (if (and %fresh? %read-hook) (%read-hook))
  (let ((line (read-input (prompt->string (if %fresh? %prompt %continuation-prompt)) #t)))
    (set! %fresh? #f)
    (cond ((eof-object? line) line)
          (else
           (if (not (string-null? line)) (add-history line))
           (set! %buffer (string-append line "\n"))
           (set! %typed (cons %buffer %typed))
           (set! %at 0)
           #t))))

(define (read-char!)
  (if (< %at (string-length %buffer))
      (let ((c (string-ref %buffer %at)))
        (set! %at (+ %at 1))
        c)
      (let ((r (fill-buffer!)))
        (if (eof-object? r) r (read-char!)))))

(define %port
  (make-soft-port (vector #f #f #f read-char! #f
                          (lambda () (- (string-length %buffer) %at)))
                  "r"))

(set-port-filename! %port "<prompt>")

(define (readline-port) %port)

;;; Completion.  A completion function takes the text to complete and a
;;; state, #f for the first call and true after it, and returns one
;;; match per call, then #f.

(define *readline-completion-function* (make-fluid #f))

(define (with-readline-completion-function completer thunk)
  "Call THUNK with COMPLETER as the completion function."
  (with-fluids ((*readline-completion-function* completer)) (thunk)))

(define (all-completions text)
  (let ((completer (fluid-ref *readline-completion-function*)))
    (if completer
        (let lp ((state #f) (acc '()))
          (let ((match (completer text state)))
            (if (and (string? match) (< (length acc) 10000))
                (lp #t (cons match acc))
                (reverse acc))))
        '())))

(define (make-completion-function strings)
  "A completion function that offers the members of STRINGS."
  (let ((rest '()))
    (lambda (text state)
      (if (not state) (set! rest strings))
      (let lp ()
        (cond ((null? rest) #f)
              ((string-prefix? text (car rest))
               (let ((match (car rest)))
                 (set! rest (cdr rest))
                 match))
              (else (set! rest (cdr rest)) (lp)))))))

(define apropos-completion-function
  (let ((rest '()))
    (lambda (text state)
      "Offer the names bound in the current module that start with TEXT."
      (if (not state)
          (set! rest
                (map symbol->string
                     (apropos-internal
                      (string-append "^" (regexp-quote text))))))
      (if (null? rest)
          #f
          (let ((match (car rest)))
            (set! rest (cdr rest))
            match)))))

(define filename-completion-function
  (let ((rest '()))
    (lambda (text state)
      "Offer the file names that start with TEXT."
      (if (not state)
          (let* ((slash (string-rindex text #\/))
                 (dir (if slash (substring text 0 (+ slash 1)) ""))
                 (base (if slash (substring text (+ slash 1)) text))
                 (names (or (false-if-exception
                             (scandir (if (string-null? dir) "." dir)
                                      (lambda (name)
                                        (and (string-prefix? base name)
                                             (not (member name '("." "..")))))))
                            '())))
            (set! rest (map (lambda (name) (string-append dir name)) names))))
      (if (null? rest)
          #f
          (let ((match (car rest)))
            (set! rest (cdr rest))
            match)))))

(fluid-set! *readline-completion-function* apropos-completion-function)
(%readline-set-completer! all-completions)

;;; Activation: the REPL reads from the readline port, with its prompt
;;; as the editor's prompt.

(define (history-file)
  (or (getenv "GUILE_HISTORY")
      (string-append (or (getenv "HOME") ".") "/.guile_history")))

(define (activate-readline)
  "Make the REPL read its input with line editing, if the input is a
terminal."
  (if (and (isatty? (current-input-port))
           (not (equal? (getenv "TERM") "dumb")))
      (let ((guile (resolve-module '(guile)))
            (file (history-file)))
        (set-current-input-port (readline-port))
        (module-set!
         guile 'repl-reader
         (lambda* (prompt #:optional (reader (fluid-ref current-reader)))
           (set-readline-prompt! prompt "... ")
           (set-readline-read-hook! (lambda () (run-hook before-read-hook)))
           ((or reader read) (current-input-port))))
        (%readline-history-length! (option-ref 'history-length))
        (if (option-ref 'history-file)
            (begin
              (read-history file)
              (add-hook! exit-hook
                         (lambda ()
                           (if (option-ref 'history-file)
                               (write-history file)))))))))
