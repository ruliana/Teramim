;;; nrepl-client.scm -- `tera-repl', the command that operates a running
;;; REPL: it finds one, does one thing there and exits.
(define-module (teramim nrepl-client)
  #:use-module (srfi srfi-1)
  #:use-module (ice-9 format)
  #:use-module (ice-9 ftw)
  #:use-module (ice-9 match)
  #:use-module (ice-9 textual-ports)
  #:use-module (ice-9 binary-ports)
  #:use-module (teramim bencode)
  #:use-module (teramim json)
  #:use-module (teramim nrepl)
  #:export (main repl-here send receive status?
            print-json print-problems problems-status print-doc))

(define usage "usage: tera-repl COMMAND [OPTION...]
Operates a running Teramim REPL.

  status             the sessions and the open errors
  eval CODE          run CODE (`-': read it from the standard input)
  load FILE          run a file there
  interrupt          stop what this client's session runs
  errors             the open errors
  error E1           the report of an error
  frames E1          its frames, innermost first, with their variables
  retry E1           make the call that failed again, and go on from there
  return E1 CODE     go on as if that call had returned the value of CODE
  drop E1            close an error
  changes            the definitions made at a prompt that no file has yet
  save NAME...       write those (or `all') to their files
  reload             run the definitions that changed in the files (they
                     reload by themselves, unless the REPL's user said no)
  complete PREFIX    the names that start with PREFIX
  doc NAME           what a name is, and the module to import it from
  port [N]           open a port of this machine, for nREPL clients that
                     cannot use a socket file; writes .nrepl-port
  check FILE         what is wrong in a file, without running it
  lsp                the language server that an editor starts
  serve              start a REPL without a terminal, and stay

  --json             answer with one line of JSON
  --as NAME          the session to use (default: tera-repl); each has its
                     own module and errors
  --repl PID         which REPL, when several run (default: the one
                     started in this directory, or the only one)
  --timeout SECONDS  interrupt what runs after this (default 30)
  --in E1            for eval: run CODE where the error happened...
  --frame FRAME      for --in, retry and return: this frame of the error, by
                     its number or the name of its procedure (default: the
                     one where the error is)
  --module '(M)'     for eval, complete and doc: in this module
  --to FILE          for save: the file for new definitions
  --full             for eval: do not cut long values

Exit status: 0; 1 when the code failed or `check' found an error; 2 when
the command could not run; 3 when it took too long.
")

(define (fail text . args)
  (apply format (current-error-port) (string-append "tera-repl: " text "~%") args)
  (exit 2))

;;; Arguments: the words, and an alist of the options.

(define flags '("--json" "--full"))
(define settings '("--as" "--repl" "--timeout" "--in" "--frame" "--module" "--to"))

(define (parse args)
  (let lp ((args args) (words '()) (options '()))
    (match args
      (() (values (reverse words) options))
      (((? (lambda (a) (member a flags)) flag) . rest)
       (lp rest words (acons flag #t options)))
      (((? (lambda (a) (member a settings)) name) value . rest)
       (lp rest words (acons name value options)))
      ((word . rest)
       (if (and (string-prefix? "--" word) (> (string-length word) 2))
           (fail "unknown option, or one without its value: ~a" word)
           (lp rest (cons word words) options))))))

(define (number-option options name default)
  (match (assoc-ref options name)
    (#f default)
    (text (match (string->number text)
            ((? exact-integer? n) (if (>= n 0) n (fail "~a needs a number: ~a" name text)))
            (_ (fail "~a needs a number: ~a" name text))))))

;;; Finding the REPL.

(define (connect-to path)
  (let ((sock (socket PF_UNIX SOCK_STREAM 0)))
    (catch 'system-error
      (lambda ()
        (connect sock AF_UNIX path)
        (setvbuf sock 'block)
        sock)
      ;; Its program ended without removing it.
      (lambda args
        (close-port sock)
        (when (= (system-error-errno args) ECONNREFUSED)
          (false-if-exception (delete-file path)))
        #f))))

;; The REPLs that run: (PID . CONNECTION).
(define (running-repls)
  (let ((dir (socket-directory)))
    (filter-map
     (lambda (file)
       (let ((port (connect-to (string-append dir "/" file))))
         (and port (cons (basename file ".sock") port))))
     (or (scandir dir (lambda (f) (string-suffix? ".sock" f))) '()))))

(define (cwd repl)
  (assoc-ref (assoc-ref (request (cdr repl) '(("op" . "describe"))) "aux") "cwd"))

;; The connection to the REPL that runs in this directory, or #f.
(define (repl-here)
  (call-with-values
      (lambda () (partition (lambda (r) (equal? (cwd r) (getcwd))) (running-repls)))
    (lambda (here others)
      (for-each (lambda (r) (close-port (cdr r))) (append others (if (null? here) '() (cdr here))))
      (and (pair? here) (cdar here)))))

;; The connection to the REPL that the options ask for.
(define (find-repl options)
  (let ((repls (running-repls)))
    (match (assoc-ref options "--repl")
      (#f
       (match repls
         (() (fail "no REPL is running: start `tera', or `tera-repl serve'"))
         ((only) (cdr only))
         (_ (match (filter (lambda (r) (equal? (cwd r) (getcwd))) repls)
              ((here) (cdr here))
              (_ (fail "several REPLs are running, choose one with --repl:~:{~%  ~a  ~a~}"
                       (map (lambda (r) (list (car r) (cwd r))) repls)))))))
      (pid (or (assoc-ref repls pid) (fail "no REPL with process id ~a" pid))))))

;;; Messages.

(define (send port message)
  (put-bytevector port (bencode message))
  (force-output port))

(define (receive port)
  (let ((answer (read-bencode port)))
    (if (eof-object? answer) (fail "the REPL ended") answer)))

(define (status? answer name)
  (match (assoc-ref answer "status")
    (#f #f)
    (names (member name (vector->list names)))))

;; The answer to a message that has one.
(define (request port message)
  (send port message)
  (let ((answer (receive port)))
    (when (status? answer "error")
      (fail "~a" (string-trim-right
                  (or (assoc-ref answer "err")
                      (string-join (vector->list (assoc-ref answer "status")))))))
    (alist-delete "session" (alist-delete "status" answer))))

;; JSON is UTF-8, whatever the locale.
(define (print-json x)
  (set-port-encoding! (current-output-port) "UTF-8")
  (display (json->string x))
  (newline))

;;; Commands.

;; Runs code, and returns the exit status.  Without JSON, output and
;; values print as they come.
(define (evaluate port message json? timeout)
  (define end (+ (current-time) timeout))
  (define late? #f)
  (define (interrupt!)
    (set! late? #t)
    ;; What ignores it for a while keeps running there.
    (set! end (+ (current-time) 3))
    (send port `(("op" . "interrupt") ("id" . "interrupt") ,(assoc "session" message))))
  (define texts '())                    ; "out" or "err" -> strings
  (define (keep! name text)
    (set! texts (assoc-set! texts name (cons text (or (assoc-ref texts name) '())))))
  (define (kept name) (string-concatenate-reverse (or (assoc-ref texts name) '())))
  (define (print name text port)
    (if json?
        (keep! name text)
        (begin (display text port) (force-output port))))
  (send port (acons "id" "eval" message))
  (let lp ((values '()) (error #f))
    (define (finish code status)
      (cond (json?
             (print-json `(("values" . ,(list->vector (reverse values)))
                           ("out" . ,(kept "out"))
                           ("err" . ,(kept "err"))
                           ,@(if error `(("error" . ,error)) '())
                           ("status" . ,status))))
            ((and error (assoc-ref error "name"))
             => (lambda (name)
                  (format (current-error-port) "~%This error is ~a: `tera-repl frames ~a' looks into it.~%"
                          name name)))
            ((not (= code (if error 1 0)))
             (format (current-error-port) "tera-repl: ~a~%" status)))
      code)
    (match (select (list port) '() '() (max 0 (- end (current-time))))
      ((() _ _)
       (cond (late? (finish 3 "still running: it did not stop when interrupted"))
             (else (interrupt!) (lp values error))))
      (_
       (let ((answer (receive port)))
         (define (field name) (assoc-ref answer name))
         (cond ((not (equal? (field "id") "eval")) (lp values error))
               ((field "out") => (lambda (s) (print "out" s (current-output-port)) (lp values error)))
               ((field "error") => (lambda (e) (lp values e)))
               ((status? answer "error")
                (fail "~a" (string-trim-right (or (field "err") "the REPL refused"))))
               ((field "err") => (lambda (s) (print "err" s (current-error-port)) (lp values error)))
               ((field "value")
                => (lambda (v)
                     (unless json? (format #t "~a = ~a~%" (field "name") v))
                     (lp (cons `(("name" . ,(field "name")) ("value" . ,v)) values) error)))
               ;; Nobody is there to type.
               ((status? answer "need-input")
                (send port `(("op" . "stdin") ("stdin" . "") ("id" . "stdin") ,(assoc "session" message)))
                (lp values error))
               ((status? answer "interrupted")
                (finish 3 (if late? (format #f "interrupted after ~a s" timeout) "interrupted")))
               ((status? answer "done") (finish (if error 1 0) (if error "error" "done")))
               (else (lp values error))))))))

(define (print-errors errors)
  (for-each
   (lambda (e)
     (format #t "~a  ~a~a  (~a)~%" (assoc-ref e "name") (assoc-ref e "message")
             (match (assoc-ref e "at") (#f "") (at (string-append "  at " at)))
             (assoc-ref e "session")))
   (vector->list errors)))

(define (print-status answer)
  (format #t "REPL ~a in ~a~%" (assoc-ref answer "pid") (assoc-ref answer "cwd"))
  (for-each (lambda (s)
              (format #t "session ~a  module ~a~a~%" (assoc-ref s "name") (assoc-ref s "ns")
                      (if (= 1 (assoc-ref s "busy")) "  busy" "")))
            (vector->list (assoc-ref answer "sessions")))
  (print-errors (assoc-ref answer "errors")))

(define (place x)
  (if (assoc-ref x "file")
      (format #f "~a:~a:~a" (assoc-ref x "file") (assoc-ref x "line") (assoc-ref x "column"))
      ""))

(define (print-frames answer)
  (for-each
   (lambda (f)
     (format #t "~a  ~a  ~a~%" (assoc-ref f "index") (assoc-ref f "name") (place f))
     (for-each (lambda (v) (format #t "     ~a = ~a~%" (assoc-ref v "name") (assoc-ref v "value")))
               (vector->list (assoc-ref f "variables"))))
   (vector->list (assoc-ref answer "frames"))))

(define (print-lines answer)
  (for-each (lambda (l) (format #t "~a~%" l)) (vector->list (assoc-ref answer "lines"))))

(define (print-problems file problems)
  (for-each (lambda (p)
              (format #t "~a:~@[~a:~]~@[~a:~] ~a: ~a~%" file (assoc-ref p "line") (assoc-ref p "column")
                      (assoc-ref p "severity") (assoc-ref p "message")))
            problems))

;; The exit status of a check.  A warning may be wrong; an error keeps the
;; file from running.
(define (problems-status problems)
  (if (any (lambda (p) (equal? (assoc-ref p "severity") "error")) problems) 1 0))

;; What `lookup' answered about a name.  Returns the exit status.
(define (print-doc name info similar)
  (match info
    (()
     (format (current-error-port) "no module here has the name `~a'~a~%" name
             (match similar
               (() "")
               (names (format #f ". Did you mean ~a?" (string-join names " or ")))))
     2)
    (_
     (format #t "~a ~a ~a  ~a~%" (assoc-ref info "type") (assoc-ref info "name")
             (or (assoc-ref info "arglists-str") "") (place info))
     (match (and=> (assoc-ref info "modules") vector->list)
       (#f #f)
       ((module . others)
        (format #t "not imported: add (use-modules ~a)~a~%" module
                (if (null? others) "" (format #f "; also in ~a" (string-join others ", "))))))
     (when (assoc-ref info "doc") (format #t "~a~%" (assoc-ref info "doc")))
     0)))

(define (main args)
  (call-with-values (lambda () (parse (cdr args)))
    (lambda (words options)
      (define json? (assoc-ref options "--json"))
      (define port (delay (find-repl options)))
      ;; The session: made on its first use.
      (define (session)
        (cons "session"
              (assoc-ref (request (force port)
                                  `(("op" . "clone") ("name" . ,(or (assoc-ref options "--as") "tera-repl"))))
                         "new-session")))
      (define (module)
        (match (assoc-ref options "--module") (#f '()) (m `(("ns" . ,m)))))
      (define (run message)
        (evaluate (force port)
                  `(("cut" . ,(if (assoc-ref options "--full") 0 1)) ,(session) ,@message)
                  json? (number-option options "--timeout" 30)))
      ;; One question with one answer, printed by PRINT.  STATUS makes the
      ;; exit status from the answer.
      (define* (ask message print #:optional (status (const 0)))
        (let ((answer (request (force port) message)))
          (if json? (print-json answer) (print answer))
          (status answer)))
      (define (error-fields name)
        `(("error" . ,name)
          ,@(match (assoc-ref options "--frame")
              (#f '())
              (frame `(("frame" . ,(or (string->number frame) frame)))))))
      (define (about-error op name print)
        (ask `(("op" . ,op) ("error" . ,name)) print))
      (setlocale LC_ALL "")
      (exit
       (match words
         (("status") (ask '(("op" . "tera/status")) print-status))
         (("eval" code)
          (run `(("op" . "eval")
                 ("code" . ,(if (string=? code "-") (get-string-all (current-input-port)) code))
                 ,@(module)
                 ,@(match (assoc-ref options "--in")
                     (#f '())
                     (name (error-fields name))))))
         (("retry" name) (run `(("op" . "tera/retry") ,@(error-fields name))))
         (("return" name code)
          (run `(("op" . "tera/return") ("code" . ,code) ,@(error-fields name))))
         (("load" file)
          (unless (file-exists? file) (fail "no such file: ~a" file))
          (run `(("op" . "load-file")
                 ("file" . ,(call-with-input-file file get-string-all #:guess-encoding #t))
                 ("file-path" . ,(canonicalize-path file)))))
         (("interrupt") (ask `(("op" . "interrupt") ,(session)) (const #t)))
         (("errors")
          (ask '(("op" . "tera/status")) (lambda (a) (print-errors (assoc-ref a "errors")))))
         (("error" name)
          (about-error "tera/error" name (lambda (a) (display (assoc-ref (assoc-ref a "error") "report")))))
         (("frames" name) (about-error "tera/frames" name print-frames))
         (("changes")
          (ask '(("op" . "tera/changes"))
               (lambda (a)
                 (for-each (lambda (c) (format #t "~a~%" (assoc-ref c "text")))
                           (vector->list (assoc-ref a "changes"))))))
         (("save" name . names)
          (ask `(("op" . "tera/save")
                 ("names" . ,(match (cons name names)
                               (("all")
                                (list->vector
                                 (map (lambda (c) (assoc-ref c "name"))
                                      (vector->list
                                       (assoc-ref (request (force port) '(("op" . "tera/changes")))
                                                  "changes")))))
                               (names (list->vector names))))
                 ,@(match (assoc-ref options "--to")
                     (#f '())
                     ;; The REPL may be in another directory.
                     (file `(("file" . ,(if (absolute-file-name? file)
                                            file
                                            (string-append (getcwd) "/" file)))))))
               print-lines))
         (("reload") (ask '(("op" . "tera/reload")) print-lines))
         (("drop" name) (about-error "tera/drop" name (const #t)))
         (("complete" prefix)
          (ask `(("op" . "completions") ("prefix" . ,prefix) ,@(module) ,(session))
               (lambda (a)
                 (for-each (lambda (c) (format #t "~a~%" (assoc-ref c "candidate")))
                           (vector->list (assoc-ref a "completions"))))))
         (("doc" name)
          (let* ((answer (request (force port)
                                  `(("op" . "lookup") ("sym" . ,name) ,@(module) ,(session))))
                 (info (assoc-ref answer "info")))
            (cond (json? (print-json answer) (if (null? info) 2 0))
                  (else (print-doc name info
                                   (vector->list (or (assoc-ref answer "similar") #())))))))
         (("port" . (or () (_)))
          (ask `(("op" . "tera/port")
                 ("port" . ,(match words
                              ((_) 0)
                              ((_ n) (or (string->number n) (fail "not a port number: ~a" n))))))
               (lambda (a) (format #t "127.0.0.1:~a~%" (assoc-ref a "port")))))
         (("check" file)
          (unless (file-exists? file) (fail "no such file: ~a" file))
          (ask `(("op" . "tera/check")
                 ("code" . ,(call-with-input-file file get-string-all #:guess-encoding #t))
                 ("file-path" . ,(canonicalize-path file)))
               (lambda (a) (print-problems file (vector->list (assoc-ref a "problems"))))
               (lambda (a) (problems-status (vector->list (assoc-ref a "problems"))))))
         (("lsp") ((@ (teramim lsp) serve-editor)))
         (("serve") (serve))
         ((or () ("help")) (display usage) 0)
         (_ (fail "no such command, or the wrong arguments for it: ~a~%~a" (string-join words) usage)))))))
