;;; definitions.scm -- the definitions of the running program and those in
;;; its files: `,reload', `,save' and `,changes', for every client of the
;;; REPL (commands.scm, nrepl.scm).
;;;
;;; The program's files are the ones that a REPL compiled so that they can
;;; change (`%live-files', kernel.scm).  Of each it keeps the text that
;;; runs now, so that after an edit only the definitions that differ run
;;; again: data that others made stays.  A definition typed at a prompt is
;;; a change until its file says the same.
(define-module (teramim definitions)
  #:use-module (srfi srfi-1)
  #:use-module (srfi srfi-9)
  #:use-module (ice-9 match)
  #:use-module (ice-9 iconv)
  #:use-module (ice-9 textual-ports)
  #:use-module (ice-9 binary-ports)
  #:use-module (ice-9 threads)
  #:use-module (system syntax)
  #:use-module (rvm compile)
  #:use-module (teramim spec)
  #:use-module ((system repl error-handling) #:select (error-stack))
  #:use-module ((rvm repl) #:select (before-compile-hook))
  #:use-module ((teramim errors) #:select (text->lines col->index))
  #:use-module ((teramim repl) #:select (sources current-client exclusively interruptible))
  #:export (text-forms form-key form-name form-datum form-syntax form-line form-text
            definition-place
            reload-changed! start-reloading! news
            note-definition! changes
            change-label change-module change-client change-time
            change-text change-file change-line change-description
            save-changes!))

;;; ------------------------------------------------------------------
;;; The forms of a text

(define-record-type <form>
  (make-form key name text syntax datum start end line)
  form?
  (key form-key)       ; what makes two definitions the same one, or #f
  (name form-name)     ; a symbol, #f for what defines nothing by name
  (text form-text)
  (syntax form-syntax) ; the form with its places in the file
  (datum form-datum)
  (start form-start)   ; indexes in the text
  (end form-end)
  (line form-line))    ; from 0; #f: not where it is in the file

;; Forms that define nothing by name but belong to the program's text as
;; definitions do: running them again is harmless.
(define declarations
  '(define-module use-modules export re-export export! import library define-library))

(define (definition-head? x)
  (and (symbol? x) (string-prefix? "define" (symbol->string x))))

;; (KEY . NAME) of a form, (#f . #f) for an expression.
(define (key+name datum)
  (match datum
    (('define-module . _) '(define-module . #f))
    (('define-method signature . _)
     (let ((name (match signature ((name . _) name) (name name))))
       (cons (list 'define-method signature) name)))
    (((? definition-head? head) what . _)
     (let lp ((what what))
       (match what
         ((what . _) (lp what))
         ((? symbol? name) (cons (list 'define name) name))
         (_ (cons datum #f)))))
    (((? (lambda (h) (memq h declarations))) . _) (cons datum #f))
    ;; What a `begin' defines is one definition.
    (('begin (? (lambda (d) (car (key+name d)))) ..1) (cons datum #f))
    (_ '(#f . #f))))

(define-spec program? string?)

(define/spec (text-forms (text program?) (file (or string? (one-of #f)))) -> (list-of form?)
  "The top-level forms of TEXT.  A text that does not read is a
read-error in FILE."
  #:raises 'read-error
  ;; Outside of the forms are only comments and space, and none of that
  ;; is in the text of a form: no end of it reads the same.
  #:ensures (lambda (forms)
              (define (data text)
                (call-with-input-string text
                  (lambda (port)
                    (let lp ((l '()))
                      (match (read port)
                        ((? eof-object?) (reverse l))
                        (x (lp (cons x l))))))))
              (let lp ((forms forms) (at 0))
                (match forms
                  (() (null? (data (substring text at))))
                  ((f . rest)
                   (and (null? (data (substring text at (form-start f))))
                        (equal? (data (form-text f)) (list (form-datum f)))
                        (not (any (lambda (k)
                                    (equal? (false-if-exception (data (substring (form-text f) k)))
                                            (list (form-datum f))))
                                  (iota (- (string-length (form-text f)) 1) 1)))
                        (equal? (form-text f) (substring text (form-start f) (form-end f)))
                        (= (form-line f) (string-count text #\newline 0 (form-start f)))
                        (lp rest (form-end f)))))))
  (define lines (text->lines text))
  (define starts                        ; the index of each line
    (list->vector
     (let lp ((l (vector->list lines)) (at 0))
       (if (null? l) '() (cons at (lp (cdr l) (+ at (string-length (car l)) 1)))))))
  (define (index line column)
    (+ (vector-ref starts line) (col->index (vector-ref lines line) column)))
  (let ((port (open-input-string text)))
    (set-port-filename! port file)
    (let lp ((acc '()))
      (let ((syntax (read-syntax port)))
        (if (eof-object? syntax)
            (reverse acc)
            (let* ((source (syntax-source syntax))
                   (line (assq-ref source 'line))
                   (start (index line (assq-ref source 'column)))
                   (end (index (port-line port) (port-column port)))
                   (datum (syntax->datum syntax))
                   (key (key+name datum)))
              (lp (cons (make-form (car key) (cdr key) (substring text start end)
                                   syntax datum start end line)
                        acc))))))))

(define (find-form forms key)
  ;; The last one is the one in effect.
  (find-tail* (lambda (f) (equal? (form-key f) key)) forms))
(define (find-tail* pred l)
  (fold (lambda (x last) (if (pred x) x last)) #f l))

(define (function? datum)
  (match datum
    (((or 'define 'define*) (_ . _) . _) #t)
    (('define (? symbol?) ((or 'lambda 'lambda* 'case-lambda 'case-lambda*) . _)) #t)
    (_ #f)))
(define (macro? datum)
  (match datum
    (((or 'define-syntax 'define-syntax-rule 'define-syntax-parameter 'define-inlinable
          'define-macro) . _) #t)
    (_ #f)))
(define (mentions? datum names)
  (let lp ((x datum))
    (cond ((symbol? x) (memq x names))
          ((pair? x) (or (lp (car x)) (lp (cdr x))))
          ((vector? x) (lp (vector->list x)))
          (else #f))))

;;; ------------------------------------------------------------------
;;; The program's files

(define-record-type <file>
  (make-file path name module forms stamp)
  file?
  (path file-path)
  (name file-name)                      ; as errors show it
  (module file-module)
  (forms file-forms set-file-forms!)    ; what runs now
  (stamp file-stamp set-file-stamp!))   ; of the text seen last

(define files '())

;; One client at a time; the code that a reload runs may evaluate more.
(define lock (make-recursive-mutex))

(define* (read-text path #:optional (undecodable 'substitute))
  (call-with-input-file path
    (lambda (port)
      (set-port-conversion-strategy! port undecodable)
      (get-string-all port))
    #:guess-encoding #t))

;; What tells one state of a file from the next; #f: it is not there.
(define (stamp path)
  (let ((st (stat path #f)))
    (and st (list (stat:mtime st) (stat:mtimensec st) (stat:size st)))))

(define (display-name path)
  (with-fluids ((%file-port-name-canonicalization 'relative))
    (let* ((port (open-input-file path))
           (name (port-filename port)))
      (close-port port)
      name)))

;; Adds the files loaded since the last time.
(define (note-files!)
  (for-each
   (match-lambda
     (((path . mtime) . module)
      (false-if-exception
       (let* ((name (display-name path))
              (now (stamp path))
              (forms (text-forms (read-text path) name))
              (module (match (map form-datum forms)
                        ((('define-module name . _) . _) (resolve-module name))
                        (_ module))))
         ;; (Not a file of several modules.)
         (when (<= (count (lambda (f) (equal? (form-key f) '(define-module . #f))) forms) 1)
           (set! files
                 (cons (if (equal? mtime (list (car now) (cadr now)))
                           (make-file path name module forms now)
                           ;; Edited already: what runs is not known.
                           (make-file path name module '() #f))
                       (remove (lambda (f) (equal? (file-path f) path)) files))))))))
   (reverse (%take-live-files!))))

;; Where the program's files define NAME of MODULE: (PATH . LINE), or #f.
(define (definition-place module name)
  (let ((variable (module-variable module name)))
    (and variable
         (exclusively lock
           (note-files!)
           (any (lambda (file)
                  (and (eq? variable (module-local-variable (file-module file) name))
                       (match (find-form (file-forms file) (list 'define name))
                         ((? form? f) (and (form-line f) (cons (file-path file) (form-line f))))
                         (_ #f))))
                files)))))

;;; ------------------------------------------------------------------
;;; Reloading

;; Whether files reload when they change, or only on `,reload': the
;; option `reload' of the REPL, which is one for all its clients.
(define reload-option
  (let ((option (list 'reload #t #f)))
    (set-car! (cddr option)
              (lambda (on?) (set-car! (cdr option) (->bool on?)) (->bool on?)))
    (append! (@@ (system repl common) repl-default-options) (list option))
    option))
(define (auto-reload?) (cadr reload-option))

;; Runs the form.  The result is the report of its error, or #f.
(define (run-form! form module)
  (define report #f)
  (define started? #f)                  ; not a compile error
  (catch #t
    (lambda () (evaluate form module (lambda () (set! started? #t))))
    (const #f)
    (lambda (key . args)
      (set! report (report-text key args (and started? (error-stack))))))
  report)

(define (evaluate form module started!)
  (save-module-excursion
   (lambda ()
     (set-current-module module)
     ;; What it defines can be replaced in turn.
     (set-module-declarative?! module #f)
     (let ((thunk (compile-thunk form #:from 'scheme #:env module)))
       (started!)
       (start-stack #t (thunk))))))

(define (report-text key args stack)
  (call-with-output-string
    (lambda (port) (%rvm-report-error port key args stack (sources)))))

;; Runs what differs between the text of FILE and what runs now.  Returns
;; lines of text that say what it did.
(define (reload! file)
  (define name (file-name file))
  (define old (file-forms file))
  (define (changed forms)
    (let lp ((changed (filter (lambda (f)
                                (and (form-key f)
                                     (match (find-form old (form-key f))
                                       (#f #t)
                                       (o (not (equal? (form-datum o) (form-datum f)))))))
                              forms)))
      ;; Code has the macros it uses in it.
      (let* ((macros (filter-map (lambda (f) (and (macro? (form-datum f)) (form-name f))) changed))
             (more (filter (lambda (f)
                             (and (form-name f)
                                  (not (memq f changed))
                                  (or (function? (form-datum f)) (macro? (form-datum f)))
                                  (mentions? (cdr (form-datum f)) macros)))
                           forms)))
        (if (null? more) changed (lp (append changed more))))))
  ;; An unchanged function on another line runs again too: errors in it
  ;; would show the wrong line.  Not one that was changed at a prompt.
  (define (moved? f)
    (and (function? (form-datum f))
         (match (find-form old (form-key f))
           (#f #f)
           (o (and (not (eqv? (form-line o) (form-line f)))
                   (not (find-change (file-module file) (form-key f))))))))
  (define (run! forms module)
    (match (run-form! (match forms
                        ((f) (form-syntax f))
                        (_ `(begin ,@(map form-syntax forms))))
                      module)
      (#f #f)
      (report (cons (car forms) report))))
  (define (names forms)
    (string-join (map (lambda (f)
                        (if (form-name f)
                            (symbol->string (form-name f))
                            (object->string (car (form-datum f)))))
                      forms)
                 ", "))
  (let* ((forms (text-forms (read-text (file-path file)) name))
         (new (changed forms))
         (module (file-module file))
         (failed (filter-map (lambda (f) (and (memq f new) (run! (list f) module))) forms)))
    ;; In one unit: a file may have hundreds of them.
    (match (filter (lambda (f) (and (not (memq f new)) (moved? f))) forms)
      (() #f)
      (moved (run! moved module)))
    (let ((good (remove (lambda (f) (assq f failed)) new))
          (gone (filter (lambda (o)
                          (and (form-name o)
                               (not (find-form forms (form-key o)))
                               (not (find-form forms (list 'define (form-name o))))))
                        old))
          (skipped (filter (lambda (f)
                             (and (not (form-key f))
                                  (not (find (lambda (o) (equal? (form-datum o) (form-datum f))) old))))
                           forms)))
      ;; A definition that the file changed is no longer the prompt's.
      (for-each (lambda (f) (forget-change! module (form-key f))) good)
      ;; What failed runs again with the next change of the file.
      (set-file-forms! file (remove (lambda (f) (assq f failed)) forms))
      (append
       (if (null? good) '() (list (string-append name ": reloaded " (names good))))
       (if (null? gone) '()
           (list (string-append name ": " (names gone) " left the file, and is still defined")))
       (if (null? skipped) '()
           (list (format #f "~a: not run, as only definitions reload: ~a" name
                         (string-join (map (lambda (f) (format #f "line ~a" (+ 1 (form-line f)))) skipped)
                                      ", "))))
       (map cdr failed)))))

;; The stamps at the last look of the watching thread.
(define seen '())

(define* (reload-changed! #:key settled?)
  "Reload the files that changed on disk, and return lines of text that
say what was done.  With SETTLED?, leave alone those that changed since the
last such call: an editor may be writing them."
  (exclusively lock
    (note-files!)
    (let* ((before seen)
           (now (map (lambda (f) (cons (file-path f) (stamp (file-path f)))) files)))
      (when settled? (set! seen now))
      (append-map
       (lambda (f)
         (let ((s (assoc-ref now (file-path f))))
           (if (or (not s)
                   (equal? s (file-stamp f))
                   (and settled? (not (equal? s (assoc-ref before (file-path f))))))
               '()
               (begin
                 (set-file-stamp! f s)
                 (catch #t
                   (lambda () (interruptible (lambda () (reload! f))))
                   ;; It does not read: nothing of it ran.
                   (lambda (key . args)
                     (list (report-text key args #f)
                           (string-append (file-name f) ": not reloaded"))))))))
       (reverse files)))))

;; What the reloads said: (COUNT . LINES), newest first, and how much of
;; it each client saw.
(define said '(0))
(define seen-by '())
(define (say! lines)
  (unless (null? lines)
    (set! said (cons (+ (car said) (length lines)) (append (reverse lines) (cdr said))))
    (when (%readline-notice (string-concatenate (map (lambda (l) (string-append l "\n")) lines)))
      (set! seen-by (assoc-set! seen-by "terminal" (car said))))))

(define (news client)
  "The lines that reloads said since the last time CLIENT asked."
  (exclusively lock
    (let ((n (- (car said) (or (assoc-ref seen-by client) (car said)))))
      (set! seen-by (assoc-set! seen-by client (car said)))
      (reverse (list-head (cdr said) n)))))

(define (reload-automatically! settled?)
  (exclusively lock
    (when (auto-reload?) (say! (reload-changed! #:settled? settled?)))))

(define (start-reloading!)
  "Reload files as they change."
  (news "terminal")
  ;; What an evaluation uses is what the files say when it starts.
  (add-hook! before-compile-hook
             (lambda ()
               (reload-automatically! #f)
               (for-each (lambda (line)
                           (display line (current-warning-port))
                           (newline (current-warning-port)))
                         (news (current-client)))))
  (call-with-new-thread
   (lambda ()
     (let lp ()
       (usleep 300000)
       (reload-automatically! #t)
       (lp)))))

;;; ------------------------------------------------------------------
;;; Changes: definitions made at a prompt

(define-record-type <change>
  (make-change module form client time)
  change?
  (module change-module)
  (form change-form)
  (client change-client)
  (time change-time))

(define noted '())                      ; newest first

(define (find-change module key)
  (find (lambda (c) (and (eq? module (change-module c)) (equal? key (form-key (change-form c)))))
        noted))
(define (forget-change! module key)
  (set! noted (delq (find-change module key) noted)))

(define (note-definition! syntax)
  "SYNTAX, typed at a prompt, runs in the current module: remember it if
it is a definition."
  (let* ((datum (syntax->datum syntax))
         (key (key+name datum)))
    (when (cdr key)
      (exclusively lock
        (forget-change! (current-module) (car key))
        (set! noted
              (cons (make-change (current-module)
                                 (make-form (car key) (cdr key) (typed-text syntax datum)
                                            syntax datum 0 0 0)
                                 (current-client) (current-time))
                    noted))))))

;; The text of the form as it was typed.
(define (typed-text syntax datum)
  (or (match (and (syntax? syntax) (syntax-source syntax))
        ((? pair? source)
         (let* ((file (assq-ref source 'filename))
                (text (assoc-ref (sources) file)))
           (and text
                (false-if-exception
                 (let* ((line (assq-ref source 'line))
                        (rest (string-join (list-tail (vector->list (text->lines text)) line) "\n"))
                        (rest (substring rest (col->index rest (assq-ref source 'column)))))
                   (match (text-forms-from rest)
                     (form (and (equal? (form-datum form) datum) (form-text form)))))))))
        (_ #f))
      (string-trim-right
       (call-with-output-string
         (lambda (port) ((@ (ice-9 pretty-print) pretty-print) datum port))))))
;; The first form only: what follows was typed later, and may not read.
(define (text-forms-from text)
  (let ((port (open-input-string text)))
    (read port)
    (let ((end (+ (string-length* text (port-line port)) (port-column* text port))))
      (car (text-forms (substring text 0 end) #f)))))
(define (string-length* text lines)
  (let lp ((at 0) (n lines))
    (if (zero? n) at (lp (+ 1 (string-index text #\newline at)) (- n 1)))))
(define (port-column* text port)
  (col->index (vector-ref (text->lines text) (port-line port)) (port-column port)))

;; The file with the definition that C replaces, and that definition; or
;; the file of its module, and #f.
(define (home c)
  (let* ((key (form-key (change-form c)))
         (mine (filter (lambda (f) (eq? (file-module f) (change-module c))) files))
         (file (find (lambda (f) (find-form (file-forms f) key)) mine)))
    (cond (file (values file (find-form (file-forms file) key)))
          ((pair? mine) (values (car mine) #f))
          (else (values #f #f)))))

(define (changes)
  "The definitions made at a prompt that no file has, oldest first."
  (exclusively lock
    (note-files!)
    (reverse
     (filter (lambda (c)
               (call-with-values (lambda () (home c))
                 (lambda (file form)
                   (not (and form (equal? (form-datum form) (form-datum (change-form c))))))))
             noted))))

(define (change-label c)
  (match (form-key (change-form c))
    (('define-method signature) (object->string signature))
    (_ (symbol->string (form-name (change-form c))))))
(define (change-text c) (form-text (change-form c)))
;; The file it belongs in, or #f; and the line of the definition there, or
;; #f when it is new.
(define (change-file c)
  (call-with-values (lambda () (home c)) (lambda (file form) (and file (file-name file)))))
(define (change-line c)
  (call-with-values (lambda () (home c)) (lambda (file form) (and form (+ 1 (form-line form))))))

(define (change-description c)
  (format #f "~a  ~a  (~a, ~a)" (change-label c)
          (let ((file (change-file c)) (line (change-line c)))
            (cond (line (format #f "replaces ~a:~a" file line))
                  (file (string-append "new, for " file))
                  (else "new, in no file")))
          (change-client c)
          (strftime "%H:%M" (localtime (change-time c)))))

;;; ------------------------------------------------------------------
;;; Saving

;; The text of C in the place of the definition OLD, or of a new one.
(define (text-for c old)
  (let ((text (change-text c)))
    (match (and old (form-datum old))
      (('define-public . _)
       (match (form-datum (change-form c))
         (('define-public . _) text)
         (('define . _) (string-append "(define-public" (substring text (string-length "(define"))))
         (_ (string-append text "\n(export " (change-label c) ")"))))
      (_ text))))

(define* (save-changes! chosen #:optional path)
  "Write the changes CHOSEN to their files, each in the place of the
definition it replaces, or at the end of its file, or of PATH, when it is new.
Return lines of text that say where."
  (exclusively lock
    ;; An edit on disk that did not run yet does not get lost, and wins.
    (note-files!)
    (map
     (lambda (c)
       (call-with-values (lambda () (home c))
         (lambda (file form)
           (let* ((path (cond (form (file-path file))
                              (path path)
                              (file (file-path file))
                              (else (error (format #f "~a is in no file yet: name one" (change-label c))))))
                  (new? (not (file-exists? path)))
                  (text (if new? "" (unless-lossy path (lambda () (read-text path 'error)))))
                  (there (find-form (text-forms text path) (form-key (change-form c)))))
             (when (and form (not (equal? (and there (form-datum there)) (form-datum form))))
               (error (format #f "~a changed in ~a since it was loaded: reload it first"
                              (change-label c) (file-name file))))
             (when (and there (not form))
               (error (format #f "~a has another definition of ~a" path (change-label c))))
             (let* ((new (text-with text (text-for c there)))
                    (saved (find-form (text-forms new path) (form-key (change-form c)))))
               (write-text path new)
               ;; It runs already, so the next reload only gives it its
               ;; new place.
               (let* ((path (canonicalize-path path))
                      (file (find (lambda (f) (equal? (file-path f) path)) files)))
                 (cond (file (set-file-forms! file (append (delq form (file-forms file)) (list (unplaced saved)))))
                       ;; A file that this makes is one of the program's.
                       (new? (set! files (cons (make-file path (display-name path) (change-module c)
                                                          (list (unplaced saved)) #f)
                                               files))))
                 (forget-change! (change-module c) (form-key saved))
                 (format #f "~a:~a: ~a ~a" (display-name path) (+ 1 (form-line saved))
                         (if there "replaced" "added") (change-label c))))))))
     chosen)))

(define (unplaced f)
  (make-form (form-key f) (form-name f) (form-text f) (form-syntax f) (form-datum f) 0 0 #f))

(define-spec definition? program?)

;; TEXT with CODE in the place of the definition of the same thing, or at
;; the end if it has none.
(define/spec (text-with (text program?) (code definition?)) -> program?
  ;; All other forms stay as they are.
  #:ensures (lambda (new)
              (define (data forms) (map form-datum forms))
              (let* ((forms (text-forms text #f))
                     (code (text-forms code #f))
                     (old (find-form forms (form-key (car code)))))
                (equal? (data (text-forms new #f))
                        (data (if old
                                  (append-map (lambda (f) (if (eq? f old) code (list f))) forms)
                                  (append forms code))))))
  (match (find-form (text-forms text #f) (form-key (car (text-forms code #f))))
    (#f (string-append text
                       (cond ((string-null? text) "")
                             ((string-suffix? "\n" text) "\n")
                             (else "\n\n"))
                       code "\n"))
    (old (string-append (substring text 0 (form-start old)) code (substring text (form-end old))))))

;; A file with text that its encoding does not have stays as it is:
;; written back, it would lose that text.
(define (unless-lossy path thunk)
  (define (lossy . _)
    (error (format #f "~a is not saved: it has, or would get, characters that are not in its encoding" path)))
  (catch 'decoding-error (lambda () (catch 'encoding-error thunk lossy)) lossy))

(define (write-text path text)
  (let* ((encoding (or (and (file-exists? path)
                            (call-with-input-file path file-encoding))
                       "UTF-8"))
         (bytes (unless-lossy path (lambda () (string->bytevector text encoding 'error)))))
    (call-with-output-file path (lambda (port) (put-bytevector port bytes)) #:binary #t)))
