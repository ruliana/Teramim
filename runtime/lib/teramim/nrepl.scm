;;; nrepl.scm -- the connection through which other programs operate a
;;; REPL: nREPL's protocol (https://nrepl.org), with operations of
;;; Teramim's own for errors and frames.  tools/tera-repl is a client
;;; (nrepl-client.scm); docs/manual.md documents the operations.
;;;
;;; Every REPL listens on a socket file in a directory that only its
;;; user can enter.  A port of the machine is opened on request only,
;;; because other users could connect to it.
;;;
;;; Each connection has a thread that reads its messages and answers all
;;; but evaluations.  Each session has a thread that evaluates, one
;;; message at a time, so a busy session still answers questions and can
;;; be interrupted.  A session outlives its connection: a command line
;;; tool that connects once per command finds its module and errors again.
(define-module (teramim nrepl)
  #:use-module (srfi srfi-1)
  #:use-module (srfi srfi-9)
  #:use-module (ice-9 match)
  #:use-module (ice-9 regex)
  #:use-module (ice-9 session)
  #:use-module (ice-9 soft-ports)
  #:use-module (ice-9 documentation)
  #:use-module (ice-9 binary-ports)
  #:use-module (ice-9 threads)
  #:use-module (rnrs bytevectors)
  #:use-module (system vm frame)
  #:use-module (system vm program)
  #:use-module ((system vm vm) #:select (set-default-vm-engine!))
  #:use-module (system repl common)
  #:use-module ((system repl error-handling) #:select (error-stack))
  #:use-module ((rvm repl) #:select (name-value cut-text))
  #:use-module (teramim bencode)
  #:use-module (teramim check)
  #:use-module (teramim definitions)
  #:use-module ((teramim errors) #:select (modules-exporting module-names similar-names))
  #:use-module (teramim repl)
  #:export (start-server! stop-server! serve serve-connection socket-directory
            lookup names-like))

;;; ------------------------------------------------------------------
;;; Connections and sessions

(define-record-type <connection>
  (make-connection port lock)
  connection?
  (port connection-port)
  (lock connection-lock))

;; A client that has gone gets nothing; what runs for it goes on.  It may
;; go before the write or during it: `serve-connection' closes the port
;; under the same lock.
(define (send connection message)
  (let ((bytes (bencode message))
        (port (connection-port connection)))
    ;; An interrupt in the middle would leave half a message.
    (call-with-blocked-asyncs
     (lambda ()
       (with-mutex (connection-lock connection)
         (unless (port-closed? port)
           (catch 'system-error
             (lambda ()
               (put-bytevector port bytes)
               (force-output port))
             (lambda _ #f))))))))

(define-record-type <session>
  (make-session name lock wake queue input module running line thread)
  session?
  (name session-name)
  (lock session-lock)                   ; guards the queue and the input
  (wake session-wake)
  (queue session-queue set-session-queue!)      ; jobs: (connection . message)
  (input session-input set-session-input!)      ; strings from `stdin'
  (module session-module set-session-module!)
  (running session-running set-session-running!) ; the job, or #f
  (line session-line set-session-line!)         ; lines evaluated so far
  (thread session-thread set-session-thread!))

(define sessions '())
(define sessions-lock (make-mutex))

(define (find-session name)
  (find (lambda (s) (equal? (session-name s) name)) sessions))

(define (open-session! name)
  (let ((s (make-session name (make-mutex) (make-condition-variable) '() '()
                         (resolve-module '(guile-user)) #f 0 #f)))
    (set! sessions (append sessions (list s)))
    (set-session-thread! s (call-with-new-thread (lambda () (run-session s))))
    s))

;; The session NAME, new if there is none.
(define (session-named! name)
  (with-mutex sessions-lock
    (or (find-session name) (open-session! name))))

;; A new session, with a name like NAME.
(define (new-session! name)
  (with-mutex sessions-lock
    (let lp ((n 1))
      (let ((name (if (= n 1) name (format #f "~a-~a" name n))))
        (if (find-session name) (lp (+ n 1)) (open-session! name))))))

(define (close-session! s)
  (with-mutex sessions-lock (set! sessions (delq s sessions)))
  (close-errors-of! (session-name s))
  (interrupt! s)
  (enqueue! s 'stop))

(define (enqueue! s job)
  (with-mutex (session-lock s)
    (set-session-queue! s (append (session-queue s) (list job)))
    (broadcast-condition-variable (session-wake s))))

;; The first element of what REF finds in S, once there is one.
(define (take! s ref set)
  (with-mutex (session-lock s)
    (let lp ()
      (match (ref s)
        (() (wait-condition-variable (session-wake s) (session-lock s)) (lp))
        ((first . rest) (set s rest) first)))))

(define (run-session s)
  (set-current-module (session-module s))
  (current-client (session-name s))
  (let lp ()
    (match (take! s session-queue set-session-queue!)
      ('stop #f)
      ((and job (connection . message))
       (evaluate s job (lambda (fields) (reply connection message fields)))
       (lp)))))

;; Interrupts the job that runs, if any.  The session's thread does it
;; itself, so the job cannot end in between.
(define (interrupt! s)
  (let ((job (session-running s)))
    (and job
         (begin
           (system-async-mark
            (lambda ()
              (when (eq? (session-running s) job)
                (set-session-running! s #f)
                (throw 'interrupted)))
            (session-thread s))
           #t))))

;;; ------------------------------------------------------------------
;;; Messages: alists from string to string, integer, list or alist

(define (field message name) (assoc-ref message name))

(define (reply connection message fields)
  (send connection
        (append fields
                (filter-map (lambda (name)
                              (let ((v (field message name))) (and v (cons name v))))
                            '("id" "session")))))

(define (status . names) (cons "status" (list->vector names)))

(define (module-text m) (object->string (module-name m)))

;; "(shop)", or "shop" as editors for other languages write it.
(define (named-module name)
  (let ((d (call-with-input-string name read)))
    (or (resolve-module (if (pair? d) d (list d)) #f #:ensure #f)
        (error "no such module:" name))))

(define (message-module message session)
  (cond ((field message "ns") => named-module)
        (session (session-module session))
        (else (resolve-module '(guile-user)))))

;;; ------------------------------------------------------------------
;;; Evaluation

(define (output-port send-text)
  (let ((port (make-soft-port #:id "nrepl" #:write-string send-text)))
    (setvbuf port 'line)
    port))

;; Input that the client sends with `stdin'; an empty string ends it.
(define (input-port s send-fields)
  (make-soft-port
   #:id "nrepl"
   #:read-string
   (lambda ()
     (when (null? (session-input s))
       (send-fields (list (status "need-input"))))
     (take! s session-input set-session-input!))))

;; The value whole, as nREPL has it, or cut when the message asks.
(define (value-fields v message)
  ;; "$1 = " is what the value history prints.
  (let ((name (string-trim-right (name-value v) (char-set #\space #\=))))
    (list (cons "value" (if (eqv? (field message "cut") 1) (cut-text v) (object->string v)))
          (cons "name" name)
          (cons "ns" (module-text (current-module))))))

;; What a client runs shows at the terminal, above the line being typed.
(define (announce s text)
  (let ((line (string-map (lambda (c) (if (char-whitespace? c) #\space c)) text)))
    (%readline-notice
     (string-append (session-name s) "> "
                    (if (> (string-length line) 100)
                        (string-append (substring line 0 100) "...")
                        line)
                    "\n"))))

(define (evaluate s job send-fields)
  (define message (cdr job))
  (define (text-sender name)
    (lambda (text) (send-fields (list (cons name text)))))
  (define out (output-port (text-sender "out")))
  (define err (output-port (text-sender "err")))
  (define error #f)
  ;; Whether the code runs already, rather than being read or compiled:
  ;; only then the frames of an error are the code's own.
  (define started? #f)
  ;; The session goes to the module where its code left it, but `ns' is
  ;; for this message only, and so is the module of a file.
  (define (keep-module!)
    (if (or (field message "ns") (field message "file-path"))
        (set-current-module (session-module s))
        (set-session-module! s (current-module))))
  (define (finish . names)
    (keep-module!)
    (force-output out)
    (force-output err)
    (send-fields (list (cons "ns" (module-text (session-module s)))
                       (apply status names))))
  (announce s (or (field message "code") (string-append "load " (or (field message "file-path") "a file"))))
  (parameterize ((current-output-port out)
                 (current-error-port err)
                 (current-warning-port err)
                 (current-input-port (input-port s send-fields)))
    (catch #t
      (lambda ()
        (set-session-running! s job)
        (set-current-module (message-module message s))
        (evaluate-forms s message
                        (lambda (starts?) (set! started? starts?))
                        (lambda (v) (send-fields (value-fields v message))))
        (set-session-running! s #f)
        (finish "done"))
      (lambda (key . args)
        (case key
          ((interrupted) (finish "done" "interrupted"))
          ;; (exit) leaves the session, not the program.
          ((quit) (finish "done" "session-closed") (close-session! s))
          (else
           (let ((data (error-data error)))
             (announce s (string-append "error: " (field data "message")))
             (force-output out)
             (send-fields (list (cons "err" (field data "report"))))
             (send-fields (list (cons "ex" (field data "key"))
                                (cons "root-ex" (field data "key"))
                                (cons "error" data)
                                (status "eval-error")))
             (finish "done")))))
      (lambda (key . args)
        (set-session-running! s #f)
        (unless (memq key '(interrupted quit))
          (set! error (repl-error (session-name s) key args (and started? (error-stack))))
          (if started?
              (open-error! error)
              (forget-last-source! (session-file s))))))))

;; The name of the file that the session's code is in.
(define (session-file s) (string-append "<" (session-name s) ">"))

;; Does what the message asks: evaluates its forms in turn, or goes on
;; with the program of an error.  STARTED! gets #t before the program runs
;; and #f when it stops; SEND-VALUE gets the values.
(define (evaluate-forms s message started! send-value)
  (define (values-of thunk)
    (started! #t)
    (let ((vals (call-with-values (lambda () (start-stack #t (thunk))) list)))
      (started! #f)
      vals))
  (define (send! vals)
    (for-each (lambda (v) (unless (unspecified? v) (send-value v))) vals))
  (define (run thunk) (send! (values-of thunk)))
  (define (go-on what . args)
    (let* ((e (named-error (required message "error")))
           (thunk (apply what e (message-frame e message) args)))
      (close-error! e)
      (run thunk)))
  (match (field message "op")
    ;; Changes of the file that it runs are followed from here on.
    ("load-file"
     (let ((path (field message "file-path"))
           (last '()))                  ; the values of the file
       (run-forms s message (lambda (thunk) (set! last (values-of thunk))))
       (send! last)
       (when (and path (file-exists? path)) (%note-live-file! path))))
    ("tera/retry" (go-on error-retry))
    ("tera/return"
     (required message "code")
     (call-with-values
         (lambda ()
           (let ((vals '()))
             (run-forms s message (lambda (thunk)
                                    (call-with-values thunk (lambda l (set! vals l)))))
             (apply values vals)))
       (lambda vals (go-on error-return (lambda () (apply values vals))))))
    (_ (run-forms s message run))))

;; The index of the frame that the message names in the error E.
(define (message-frame e message)
  (error-frame-index e (match (field message "frame")
                         ((? string? name) (string->symbol name))
                         (index index))))

;; Calls RUN with a thunk for each form of the message.
(define (run-forms s message run)
  (let* ((code (or (field message "code") (field message "file")))
         (repl (make-repl (current-language)))
         (file (field message (if (field message "code") "file" "file-path")))
         (port (open-input-string code))
         (compile (lambda (form) (repl-prepare-eval-thunk repl (repl-parse repl form))))
         (compile (match (field message "error")
                    (#f compile)
                    (name (let ((e (named-error name)))
                            (in-frame (vector-ref (error-frames e) (message-frame e message))
                                      compile))))))
    (cond (file
           (set-port-filename! port file)
           (set-port-line! port (- (or (field message "line") 1) 1))
           (set-port-column! port (- (or (field message "column") 1) 1)))
          (else
           (let ((code (string-append code "\n")))
             (add-source! (session-file s) code)
             (set-port-filename! port (session-file s))
             (set-port-line! port (session-line s))
             (set-session-line! s (+ (session-line s) (string-count code #\newline))))))
    (let lp ()
      (let ((form (read-syntax port)))
        (unless (eof-object? form)
          (run-hook before-eval-hook form)
          (run (compile form))
          ;; A file has it, or an editor that will write the file.
          (unless (or file (field message "error")) (note-definition! form))
          (lp))))))
;;; ------------------------------------------------------------------
;;; Errors and frames

(define (error-data e)
  (match (or (error-summary e) (list (object->string (error-key e)) #f))
    ((message place)
     `(,@(if (error-name e) `(("name" . ,(error-name e))) '())
       ("session" . ,(error-owner e))
       ("key" . ,(object->string (error-key e)))
       ("message" . ,message)
       ("frame" . ,(error-index e))
       ,@(if place `(("at" . ,place)) '())
       ("report" . ,(error-report e))))))

(define (named-error name)
  (or (find-error name) (error "no such open error:" name)))

;; The variables of a frame that hold a value: name -> value.
(define (frame-variables frame)
  (delete-duplicates
   (filter-map (lambda (b)
                 (let ((v (false-if-exception (binding-ref b))))
                   (and (not (unspecified? v)) (cons (binding-name b) v))))
               (frame-bindings frame))
   (lambda (a b) (eq? (car a) (car b)))))

(define (place-fields source)
  (match source
    ((_ (? string? file) line . column)
     `(("file" . ,file) ("line" . ,(+ line 1)) ("column" . ,(+ column 1))))
    (_ '())))

(define (frame-data frame index)
  `(("index" . ,index)
    ("name" . ,(match (frame-procedure-name frame) (#f "_") (name (object->string name))))
    ,@(place-fields (frame-source frame))
    ("variables" . ,(list->vector
                     (map (lambda (v)
                            `(("name" . ,(symbol->string (car v)))
                              ("value" . ,(cut-text (cdr v) 10 200))))
                          (frame-variables frame))))))

;; COMPILE for forms that see the variables of the frame.
(define (in-frame frame compile)
  (let ((variables (frame-variables frame)))
    (lambda (form)
      (let ((thunk (compile `(lambda ,(map car variables) ,(syntax->datum form)))))
        (lambda () (apply (thunk) (map cdr variables)))))))

;;; ------------------------------------------------------------------
;;; Names

(define (value-type v)
  (cond ((macro? v) "macro") ((procedure? v) "function") (else "var")))

(define (completions prefix module)
  (save-module-excursion
   (lambda ()
     (set-current-module module)
     (map (lambda (name)
            `(("candidate" . ,(symbol->string name))
              ("type" . ,(value-type (false-if-exception (module-ref module name))))))
          (sort (delete-duplicates (apropos-internal (string-append "^" (regexp-quote prefix))) eq?)
                (lambda (a b) (string<? (symbol->string a) (symbol->string b))))))))

(define (defined-at module name)
  (match (definition-place module (string->symbol name))
    ((file . line) `(("file" . ,file) ("line" . ,(+ line 1)) ("column" . 1)))
    (_ '())))

(define (describe name module)
  (let ((variable (module-variable module (string->symbol name))))
    (if (and variable (variable-bound? variable))
        (let ((v (variable-ref variable)))
          `(("name" . ,name)
            ("type" . ,(value-type v))
            ,@(if (procedure? v) '() (defined-at module name))
            ,@(match (object-documentation v) ((? string? doc) `(("doc" . ,doc))) (_ '()))
            ,@(if (procedure? v)
                  `(("arglists-str" . ,(arguments-text v))
                    ,@(place-fields (and (program? v) (program-source v 0))))
                  '())))
        '())))

;; What NAME is in MODULE, or in an installed module that exports it:
;; `modules' then has the modules to import it from, the usual one first.
(define (lookup name module)
  (match (describe name module)
    (()
     (let* ((modules (modules-exporting (string->symbol name)))
            (found (any (lambda (m)
                          (match (false-if-exception (describe name (resolve-interface m)))
                            ((or #f ()) #f)
                            (fields fields)))
                        modules)))
       (if found
           `(,@found ("modules" . ,(list->vector (map object->string modules))))
           '())))
    (fields fields)))

;; The names near NAME, which `lookup' did not find.
(define (names-like name module)
  (map symbol->string (similar-names (string->symbol name) (module-names module))))

(define (arguments-text proc)
  (let* ((arguments (or (procedure-arguments proc) '()))
         (get (lambda (name) (or (assq-ref arguments name) '())))
         (marked (lambda (mark l) (if (null? l) '() (cons mark l)))))
    (object->string
     (append (get 'required)
             (marked #:optional (get 'optional))
             (marked #:key (map (match-lambda ((k . _) (keyword->symbol k)) (k k)) (get 'keyword)))
             (get 'rest)))))

;;; ------------------------------------------------------------------
;;; Operations: name -> procedure of the message, its session (or #f) and
;;; the connection, that returns the fields of the answer.  One that
;;; answers later, or says how it ended, returns a `status' too, or #f.

(define (evaluation message session connection)
  (enqueue! (or session (error "this operation needs a session: see `clone'"))
            (cons connection message))
  #f)

(define (required message name)
  (or (field message name) (error "missing field:" name)))

(define (change-data c)
  `(("name" . ,(change-label c))
    ("ns" . ,(module-text (change-module c)))
    ("session" . ,(change-client c))
    ("time" . ,(change-time c))
    ("code" . ,(change-text c))
    ,@(match (change-file c) (#f '()) (file `(("file" . ,file))))
    ,@(match (change-line c) (#f '()) (line `(("line" . ,line))))
    ("text" . ,(change-description c))))

(define operations
  `(("clone"
     . ,(lambda (message session connection)
          ;; A name of the client's own finds its session again.
          (let ((s (match (field message "name")
                     (#f (new-session! (or (field message "client-name") "client")))
                     (name (session-named! name)))))
            (when session (set-session-module! s (session-module session)))
            (news (session-name s))
            `(("new-session" . ,(session-name s))))))
    ("close"
     . ,(lambda (message session connection)
          (close-session! (or session (error "missing field:" "session")))
          (list (status "done" "session-closed"))))
    ("ls-sessions"
     . ,(lambda _
          `(("sessions" . ,(list->vector (map session-name sessions))))))
    ("describe"
     . ,(lambda _
          `(("ops" . ,(map (lambda (o) (list (car o))) operations))
            ("versions" . (("guile" . (("version-string" . ,(version))))))
            ("aux" . (("cwd" . ,(getcwd)) ("pid" . ,(getpid)))))))
    ("eval" . ,evaluation)
    ("load-file" . ,evaluation)
    ("tera/retry" . ,evaluation)
    ("tera/return" . ,evaluation)
    ("interrupt"
     . ,(lambda (message session connection)
          (if (interrupt! (or session (error "missing field:" "session")))
              '()
              (list (status "done" "session-idle")))))
    ("stdin"
     . ,(lambda (message session connection)
          (let ((s (or session (error "missing field:" "session"))))
            (with-mutex (session-lock s)
              (set-session-input! s (append (session-input s) (list (required message "stdin"))))
              (broadcast-condition-variable (session-wake s))))
          '()))
    ("completions"
     . ,(lambda (message session connection)
          `(("completions" . ,(list->vector (completions (required message "prefix")
                                                         (message-module message session)))))))
    ("lookup"
     . ,(lambda (message session connection)
          (let* ((name (required message "sym"))
                 (module (message-module message session))
                 (info (lookup name module)))
            `(("info" . ,info)
              ,@(if (null? info) `(("similar" . ,(list->vector (names-like name module)))) '())))))
    ("tera/status"
     . ,(lambda _
          `(("pid" . ,(getpid))
            ("cwd" . ,(getcwd))
            ("sessions"
             . ,(list->vector
                 (map (lambda (s)
                        `(("name" . ,(session-name s))
                          ("ns" . ,(module-text (session-module s)))
                          ("busy" . ,(if (session-running s) 1 0))))
                      sessions)))
            ("errors" . ,(list->vector (map error-data (open-errors)))))))
    ("tera/error"
     . ,(lambda (message session connection)
          `(("error" . ,(error-data (named-error (required message "error")))))))
    ("tera/frames"
     . ,(lambda (message session connection)
          (let ((frames (vector->list (error-frames (named-error (required message "error"))))))
            `(("frames" . ,(list->vector (map frame-data frames (iota (length frames)))))))))
    ("tera/drop"
     . ,(lambda (message session connection)
          (close-error! (named-error (required message "error")))
          '()))
    ("tera/reload"
     . ,(lambda _ `(("lines" . ,(list->vector (reload-changed!))))))
    ("tera/changes"
     . ,(lambda _ `(("changes" . ,(list->vector (map change-data (changes)))))))
    ("tera/save"
     . ,(lambda (message session connection)
          (let* ((names (vector->list (required message "names")))
                 (l (changes))
                 (named (lambda (name)
                          (match (filter (lambda (c) (string=? name (change-label c))) l)
                            (() (error "no such change:" name))
                            (found found))))
                 (chosen (delete-duplicates (append-map named names) eq?)))
            `(("lines" . ,(list->vector (save-changes! chosen (field message "file"))))))))
    ("tera/check"
     . ,(lambda (message session connection)
          `(("problems"
             . ,(list->vector (problems (required message "code")
                                        (or (field message "file-path") "text")))))))
    ("tera/port"
     . ,(lambda (message session connection)
          `(("port" . ,(open-port! (or (field message "port") 0))))))))

(define (answer connection message)
  (catch #t
    (lambda ()
      (let* ((op (field message "op"))
             (operation (assoc-ref operations op))
             (name (field message "session"))
             (session (and name (find-session name))))
        (cond ((not operation)
               (reply connection message (list (status "done" "error" "unknown-op"))))
              ((and name (not session))
               (reply connection message (list (status "done" "error" "unknown-session"))))
              ((operation message session connection)
               => (lambda (fields)
                    (reply connection message
                           (if (assoc "status" fields) fields (cons (status "done") fields))))))))
    (lambda (key . args)
      (reply connection message
             (list (cons "err" (call-with-output-string
                                 (lambda (port) (print-exception port #f key args))))
                   (status "done" "error"))))))

;;; ------------------------------------------------------------------
;;; The server

(define (serve-connection port)
  (setvbuf port 'block)
  (let ((connection (make-connection port (make-mutex))))
    (catch #t
      (lambda ()
        (let lp ()
          (let ((message (read-bencode port)))
            (unless (eof-object? message)
              (answer connection message)
              (lp)))))
      ;; The client broke the connection, or speaks something else.
      (lambda _ #f))
    (with-mutex (connection-lock connection)
      (catch 'system-error (lambda () (close-port port)) (lambda _ #f)))))

(define (private! sock)
  (fcntl sock F_SETFD FD_CLOEXEC))

(define (accept-clients sock)
  (private! sock)
  (listen sock 16)
  (call-with-new-thread
   (lambda ()
     (let lp ()
       (match (accept sock)
         ((client . _)
          (private! client)
          (call-with-new-thread (lambda () (serve-connection client)))))
       (lp)))))

;; Where the sockets are: PID.sock in a directory of the user's own.
(define (socket-directory)
  (let ((runtime (getenv "XDG_RUNTIME_DIR")))
    (string-append (if (and runtime (absolute-file-name? runtime))
                       runtime
                       (string-append (or (getenv "HOME") (passwd:dir (getpwuid (getuid)))) "/.cache"))
                   "/tera-repl")))

(define (make-directories dir)
  (unless (file-exists? dir)
    (make-directories (dirname dir))
    (mkdir dir #o700)))

;; The files to remove at the end.
(define files '())
(define (made! file) (set! files (cons file files)))

(define (start-server!)
  "Let other programs operate this REPL, through a socket file that only
this user can reach."
  (catch #t
    (lambda ()
      (let* ((dir (socket-directory))
             (path (format #f "~a/~a.sock" dir (getpid)))
             (sock (socket PF_UNIX SOCK_STREAM 0)))
        (make-directories dir)
        (let ((st (lstat dir)))
          (unless (and (eq? (stat:type st) 'directory)
                       (= (stat:uid st) (getuid))
                       (= 0 (logand (stat:perms st) #o077)))
            (error "other users can enter the directory of the sockets:" dir)))
        ;; A program of the past with this process id left it.
        (when (file-exists? path) (delete-file path))
        (bind sock AF_UNIX path)
        (made! path)
        ;; A client that goes away is an error of the write, not the end
        ;; of the program.  (A handler, not SIG_IGN: programs that the
        ;; REPL starts would inherit that.)
        (sigaction SIGPIPE (lambda (sig) #f))
        (accept-clients sock)
        path))
    (lambda (key . args)
      (display "warning: other programs cannot connect to this REPL: " (current-error-port))
      (print-exception (current-error-port) #f key args)
      #f)))

;; Opens a port of this machine, for clients that know no socket files,
;; and writes its number where editors look for it.  Port 0: any.
(define (open-port! port)
  (let ((sock (socket PF_INET SOCK_STREAM 0)))
    (setsockopt sock SOL_SOCKET SO_REUSEADDR 1)
    (bind sock AF_INET INADDR_LOOPBACK port)
    (accept-clients sock)
    (let ((port (sockaddr:port (getsockname sock)))
          (file (string-append (getcwd) "/.nrepl-port")))
      (call-with-output-file file (lambda (p) (display port p)))
      (made! file)
      port)))

(define (stop-server!)
  (for-each (lambda (f) (false-if-exception (delete-file f))) files)
  (set! files '()))

(define (serve)
  "A REPL without a terminal: only other programs operate it."
  ;; What Guile's command line does for a REPL.
  (set-default-vm-engine! 'debug)
  (start-reloading!)
  (let ((path (start-server!)))
    (unless path (exit 1))
    (sigaction SIGTERM (lambda (sig) (exit 0)))
    (sigaction SIGINT (lambda (sig) (exit 0)))
    (format #t "listening on ~a~%" path)
    (force-output)
    (dynamic-wind
      (const #t)
      (lambda () (let lp () (pause) (lp)))
      stop-server!)))
