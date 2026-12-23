;;; lsp.scm -- `tera-repl lsp', a language server (LSP): an editor
;;; starts it and gets problems, completion, documentation, definitions,
;;; and running code.  It knows little itself: it asks the REPL that
;;; runs in the project's directory (nrepl.scm), and is one when there
;;; is none.
(define-module (teramim lsp)
  #:use-module (srfi srfi-1)
  #:use-module (srfi srfi-9)
  #:use-module (ice-9 match)
  #:use-module (ice-9 threads)
  #:use-module (ice-9 textual-ports)
  #:use-module (ice-9 binary-ports)
  #:use-module (rnrs bytevectors)
  #:use-module (web uri)
  #:use-module ((system vm vm) #:select (set-default-vm-engine!))
  #:use-module (teramim json)
  #:use-module (teramim errors)
  #:use-module ((teramim definitions) #:select (start-reloading!))
  #:use-module ((teramim nrepl) #:select (serve-connection))
  #:use-module ((teramim nrepl-client) #:select (repl-here (send . send-to) receive status?))
  #:export (serve-editor))

;;; ------------------------------------------------------------------
;;; Messages of the editor

(define output #f)
(define output-lock (make-mutex))

(define (tell message)
  (let ((bytes (string->utf8 (call-with-output-string
                               (lambda (port) (write-json `(("jsonrpc" . "2.0") ,@message) port))))))
    (with-mutex output-lock
      (put-bytevector output (string->utf8 (format #f "Content-Length: ~a\r\n\r\n" (bytevector-length bytes))))
      (put-bytevector output bytes)
      (force-output output))))

(define (notify method params) (tell `(("method" . ,method) ("params" . ,params))))

;; The next message, or #f at the end.
(define (read-message port)
  (let lp ((length #f))
    (match (read-header port)
      (#f #f)
      ("" (let ((bytes (get-bytevector-n port length)))
            (and (bytevector? bytes)
                 (call-with-input-string (utf8->string bytes) read-json))))
      (line (lp (if (string-prefix-ci? "content-length:" line)
                    (string->number (string-trim-both (substring line 15)))
                    length))))))

(define (read-header port)
  (let lp ((l '()))
    (match (get-u8 port)
      ((? eof-object?) #f)
      (10 (string-trim-right (reverse-list->string l) #\return))
      (b (lp (cons (integer->char b) l))))))

;; The value at the path NAMES in a message, or #f.
(define (get x . names)
  (fold (lambda (name x)
          (match (and (list? x) (assoc-ref x name)) ('null #f) (v v)))
        x names))

;;; ------------------------------------------------------------------
;;; The REPL

(define own-repl? #f)

;; A new connection for each question: the REPL of the project may start
;; and end while the editor runs.
(define (connection)
  (or (repl-here)
      (match (socketpair PF_UNIX SOCK_STREAM 0)
        ((mine . its)
         (unless own-repl?
           (set! own-repl? #t)
           (set-default-vm-engine! 'debug)
           (start-reloading!))
         (setvbuf mine 'block)
         (call-with-new-thread (lambda () (serve-connection its)))
         mine))))

;; Sends MESSAGE and calls PROC with each answer to it, up to the last.
(define (converse message proc)
  (let ((port (connection)))
    (send-to port message)
    (let lp ()
      (let ((answer (receive port)))
        (proc answer)
        (unless (status? answer "done") (lp))))
    (close-port port)))

;; The one answer to a question; #f when the REPL refuses it.
(define (ask op . fields)
  (let ((result #f))
    (converse `(("op" . ,op) ,@fields)
              (lambda (answer) (unless (status? answer "error") (set! result answer))))
    result))

;;; ------------------------------------------------------------------
;;; Documents

(define-record-type <document>
  (make-document path text version)
  document?
  (path document-path)
  (text document-text)
  (version document-version))

(define documents '())                  ; URI -> document

(define (document uri)
  (or (assoc-ref documents uri) (error "this file is not open:" uri)))

(define (uri->path uri) (uri-decode (uri-path (string->uri uri))))
(define (path->uri path)
  (string-append "file://" (string-join (map uri-encode (string-split path #\/)) "/")))

;; A position counts UTF-16 units; the index in a string, characters.
(define (units s) (string-fold (lambda (c n) (+ n (if (char>? c #\xFFFF) 2 1))) 0 s))
(define (unit->index line unit)
  (let lp ((i 0) (n 0))
    (if (or (>= n unit) (= i (string-length line)))
        i
        (lp (+ i 1) (+ n (units (string (string-ref line i))))))))

(define (document-line doc n)
  (let ((lines (text->lines (document-text doc))))
    (if (< n (vector-length lines)) (vector-ref lines n) "")))

(define (position doc line index)
  `(("line" . ,line) ("character" . ,(units (string-take (document-line doc line) index)))))
(define (range from to) `(("start" . ,from) ("end" . ,to)))

(define (name-char? c)
  (not (or (char-whitespace? c) (memv c '(#\( #\) #\[ #\] #\{ #\} #\" #\; #\' #\` #\,)))))

;; Calls PROC with the document, the line's number, and where the name at
;; the position starts, where it ends, and where the position is.
(define (call-with-name params proc)
  (let* ((doc (document (get params "textDocument" "uri")))
         (n (get params "position" "line"))
         (line (document-line doc n))
         (at (unit->index line (get params "position" "character"))))
    (proc doc n
          (let ((i (string-rindex line (negate name-char?) 0 at))) (if i (+ i 1) 0))
          (or (string-index line (negate name-char?) at) (string-length line))
          at)))

(define (document-name doc n from to) (substring (document-line doc n) from to))

;; What the text defines: (NAME LINE FROM TO KIND TOP?), KIND in LSP's
;; numbers for symbols (12 a function, 13 a variable), also when it does not
;; read yet.
(define (definitions doc)
  (define text (document-text doc))
  (define lines (text->lines text))
  (define (name-after rest)
    (find (lambda (l) (not (eq? (lx-type l) 'open))) rest))
  (let lp ((l (lex text)) (acc '()))
    (match l
      (((and open (? (lambda (l) (eq? (lx-type l) 'open)))) head . rest)
       (let ((name (and (eq? (lx-type head) 'atom)
                        (string-prefix? "define" (lx-text text head))
                        (not (member (lx-text text head) '("define-module" "define-library")))
                        (pair? rest)
                        (name-after rest))))
         (lp (cons head rest)
             (if (and name (eq? (lx-type name) 'atom))
                 (let ((from (col->index (vector-ref lines (lx-line name)) (lx-col name))))
                   (cons (list (lx-text text name) (lx-line name) from
                               (+ from (string-length (lx-text text name)))
                               (if (eq? name (car rest)) 13 12)
                               (= 0 (lx-col open)))
                         acc))
                 acc))))
      ((_ . rest) (lp rest acc))
      (() (reverse acc)))))

;; The name of the module that the text defines, or #f.
(define (module-name-of doc)
  (match (string-contains (document-text doc) "(define-module")
    (#f #f)
    (at (match (false-if-exception
                (call-with-input-string (substring (document-text doc) at) read))
          (('define-module (? pair? name) . _) name)
          (_ #f)))))

;; The answer to a question about names, in the module of the document,
;; or in the one of its last check when the program did not load it.
(define (ask-in-module doc op . fields)
  (define (in module)
    (apply ask op (cons "ns" (object->string module)) fields))
  (let ((name (module-name-of doc)))
    (or (and name (in name))
        (in (list 'teramim-check (string->symbol (document-path doc))))
        (in '(guile-user)))))

;;; ------------------------------------------------------------------
;;; Problems

;; Editors send each key: check once the typing pauses.
(define (check-soon! uri doc)
  (call-with-new-thread
   (lambda ()
     (usleep 300000)
     (when (eq? doc (assoc-ref documents uri))
       (let ((answer (ask "tera/check"
                          (cons "code" (document-text doc))
                          (cons "file-path" (document-path doc)))))
         (when (and answer (eq? doc (assoc-ref documents uri)))
           (notify "textDocument/publishDiagnostics"
                   `(("uri" . ,uri)
                     ,@(if (document-version doc) `(("version" . ,(document-version doc))) '())
                     ("diagnostics" . ,(vector-map* (lambda (p) (diagnostic doc p))
                                                    (get answer "problems")))))))))))

(define (vector-map* f v) (list->vector (map f (vector->list v))))

(define (diagnostic doc problem)
  (let* ((n (- (or (get problem "line") 1) 1))
         (line (document-line doc n))
         (from (col->index line (- (or (get problem "column") 1) 1)))
         (to (match (string-index line (negate name-char?) (min from (string-length line)))
               (#f (string-length line))
               (to (max to (min (+ from 1) (string-length line)))))))
    `(("range" . ,(range (position doc n from) (position doc n to)))
      ("severity" . ,(if (equal? (get problem "severity") "error") 1 2))
      ("source" . "tera")
      ("message" . ,(get problem "message")))))

;;; ------------------------------------------------------------------
;;; Names

(define (complete params)
  (call-with-name
   params
   (lambda (doc n from to at)
     (define prefix (document-name doc n from at))
     (define place (range (position doc n from) (position doc n to)))
     (define (item name kind)
       `(("label" . ,name) ("kind" . ,kind)
         ("textEdit" . (("range" . ,place) ("newText" . ,name)))))
     (define known
       (match (and (not (string-null? prefix))
                   (ask-in-module doc "completions" (cons "prefix" prefix)))
         (#f '())
         (answer (vector->list (get answer "completions")))))
     (define here
       (remove (lambda (name) (find (lambda (c) (equal? name (get c "candidate"))) known))
               (delete-duplicates
                (filter (lambda (name) (string-prefix? prefix name)) (map car (definitions doc))))))
     (list->vector
      (append (map (lambda (name) (item name 6)) here)
              (map (lambda (c)
                     (item (get c "candidate")
                           (match (get c "type") ("function" 3) ("macro" 14) (_ 6))))
                   known))))))

(define (hover params)
  (call-with-name
   params
   (lambda (doc n from to at)
     (define name (document-name doc n from to))
     (match (and (< from to) (get (or (ask-in-module doc "lookup" (cons "sym" name)) '()) "info"))
       ((or #f ()) 'null)
       (info
        `(("contents"
           . (("kind" . "markdown")
              ("value" . ,(string-append
                           "```scheme\n"
                           (match (get info "arglists-str")
                             (#f (string-append name " ; " (get info "type")))
                             ("()" (string-append "(" name ")"))
                             (arguments (string-append "(" name " " (substring arguments 1))))
                           "\n```\n"
                           (or (get info "doc") "")))))
          ("range" . ,(range (position doc n from) (position doc n to)))))))))

(define (definition params)
  (define (location uri line)
    (let ((start `(("line" . ,line) ("character" . 0))))
      `(("uri" . ,uri) ("range" . ,(range start start)))))
  (call-with-name
   params
   (lambda (doc n from to at)
     (define name (document-name doc n from to))
     (match (find (lambda (d) (equal? name (car d))) (definitions doc))
       ((_ line start end . _)
        `(("uri" . ,(get params "textDocument" "uri"))
          ("range" . ,(range (position doc line start) (position doc line end)))))
       (#f
        (let* ((info (get (or (ask-in-module doc "lookup" (cons "sym" name)) '()) "info"))
               (file (and info (get info "file")))
               (path (and file (or (%search-load-path file) (false-if-exception (canonicalize-path file))))))
          (if path
              (location (path->uri path) (- (get info "line") 1))
              'null)))))))

(define (symbols params)
  (let ((doc (document (get params "textDocument" "uri"))))
    (list->vector
     (filter-map (match-lambda
                   ((name line from to kind #t)
                    (let ((place (range (position doc line from) (position doc line to))))
                      `(("name" . ,name) ("kind" . ,kind)
                        ("range" . ,place) ("selectionRange" . ,place))))
                   (_ #f))
                 (definitions doc)))))

;;; ------------------------------------------------------------------
;;; Running code

;; The top-level form at the line N: (TEXT LINE COLUMN), or #f.
(define (form-at doc n)
  (define text (document-text doc))
  (define lexemes (lex text))
  (let lp ((l lexemes) (form #f))
    (match l
      ((o . rest)
       (cond ((> (lx-line o) n) form)
             ((and (eq? (lx-type o) 'open) (matching-close lexemes o))
              => (lambda (close)
                   (lp (cdr (memq close rest))
                       (if (<= (lx-line o) n (lx-line close))
                           (list (substring text (lx-start o) (lx-end close))
                                 (+ 1 (lx-line o)) (+ 1 (lx-col o)))
                           form))))
             (else (lp rest form))))
      (() form))))

(define (actions params)
  (define uri (get params "textDocument" "uri"))
  (define (action title command . arguments)
    `(("title" . ,title)
      ("command" . (("title" . ,title) ("command" . ,command) ("arguments" . ,(list->vector arguments))))))
  (list->vector
   `(,@(if (form-at (document uri) (get params "range" "start" "line"))
           (list (action "Run this form" "tera.run" uri (get params "range" "start" "line")))
           '())
     ,(action "Run the file" "tera.load" uri)
     ,(action "Stop what runs" "tera.stop"))))

(define (session) `("session" . ,(get (ask "clone" '("name" . "editor")) "new-session")))

(define (show type text)
  (notify "window/showMessage" `(("type" . ,type) ("message" . ,(string-trim-both text)))))

;; Runs code, and shows what it printed, its values or its error.
(define (run message)
  (define shown '())
  (define failed? #f)
  (define (add! . texts) (set! shown (append (reverse texts) shown)))
  (converse (cons (session) message)
            (lambda (answer)
              (when (or (get answer "error") (status? answer "error")) (set! failed? #t))
              (cond ((get answer "out") => add!)
                    ((get answer "err") => add!)
                    ((get answer "value") => (lambda (v) (add! (get answer "name") " = " v "\n"))))))
  (show (if failed? 1 3)
        (match (string-concatenate-reverse shown) ("" "done") (text text))))

(define (command params)
  (match (cons (get params "command") (vector->list (or (get params "arguments") #())))
    (("tera.run" uri line)
     (let* ((doc (document uri))
            (module (module-name-of doc)))
       (match (and (or (not module)
                       (ask "lookup" '("sym" . "car") (cons "ns" (object->string module)))
                       (begin (show 1 (format #f "~a is not loaded: run the file first" module)) #f))
                   (form-at doc line))
         (#f #f)
         ((code line column)
          (run `(("op" . "eval") ("code" . ,code) ("file" . ,(document-path doc))
                 ("line" . ,line) ("column" . ,column) ("cut" . 1)
                 ,@(if module `(("ns" . ,(object->string module))) '())))))))
    (("tera.load" uri)
     (let ((doc (document uri)))
       (run `(("op" . "load-file") ("file" . ,(document-text doc))
              ("file-path" . ,(document-path doc)) ("cut" . 1)))))
    (("tera.stop") (ask "interrupt" (session))))
  'null)

;;; ------------------------------------------------------------------
;;; The server

(define (initialize params)
  (let ((root (or (get params "rootUri")
                  (match (get params "workspaceFolders")
                    ((? vector? (= vector->list (folder . _))) (get folder "uri"))
                    (_ #f)))))
    (when root (false-if-exception (chdir (uri->path root)))))
  `(("serverInfo" . (("name" . "tera")))
    ("capabilities"
     . (("textDocumentSync" . (("openClose" . #t) ("change" . 1)))
        ("completionProvider" . (("resolveProvider" . #f)))
        ("hoverProvider" . #t)
        ("definitionProvider" . #t)
        ("documentSymbolProvider" . #t)
        ("codeActionProvider" . #t)
        ("executeCommandProvider" . (("commands" . #("tera.run" "tera.load" "tera.stop"))))))))

(define (keep! uri text version)
  (let ((doc (make-document (uri->path uri) text version)))
    (set! documents (assoc-set! documents uri doc))
    (check-soon! uri doc)))

;; Method -> procedure of the parameters; its value is the answer to a
;; request.
(define methods
  `(("initialize" . ,initialize)
    ("shutdown" . ,(const 'null))
    ("exit" . ,(lambda _ (exit 0)))
    ("textDocument/didOpen"
     . ,(lambda (params)
          (keep! (get params "textDocument" "uri") (get params "textDocument" "text")
                 (get params "textDocument" "version"))))
    ("textDocument/didChange"
     . ,(lambda (params)
          (keep! (get params "textDocument" "uri")
                 (get (last (vector->list (get params "contentChanges"))) "text")
                 (get params "textDocument" "version"))))
    ("textDocument/didClose"
     . ,(lambda (params)
          (set! documents (alist-delete (get params "textDocument" "uri") documents))))
    ("textDocument/completion" . ,complete)
    ("textDocument/hover" . ,hover)
    ("textDocument/definition" . ,definition)
    ("textDocument/documentSymbol" . ,symbols)
    ("textDocument/codeAction" . ,actions)
    ("workspace/executeCommand" . ,command)))

(define (handle message)
  (define id (get message "id"))
  (define (answer field value) (when id (tell `(("id" . ,id) (,field . ,value)))))
  (match (assoc-ref methods (get message "method"))
    (#f (answer "error" '(("code" . -32601) ("message" . "no such method"))))
    (method
     (catch #t
       (lambda () (answer "result" (method (or (get message "params") '()))))
       (lambda (key . args)
         (if (eq? key 'quit)
             (apply throw key args)
             (answer "error"
                     `(("code" . -32603)
                       ("message" . ,(call-with-output-string
                                       (lambda (port) (print-exception port #f key args))))))))))))

(define (serve-editor)
  "Serve the editor at the standard input and output."
  ;; What the program prints goes to the editor's log.
  (let ((input (fdopen (dup->fdes 0) "rb")))
    (set! output (fdopen (dup->fdes 1) "wb"))
    (dup2 2 1)
    (setvbuf output 'block)
    (sigaction SIGPIPE (lambda (sig) #f))
    (let lp ()
      (match (read-message input)
        (#f #t)
        (message
         ;; Code may run for long: the editor asks for other things then.
         (if (equal? (get message "method") "workspace/executeCommand")
             (call-with-new-thread (lambda () (handle message)))
             (handle message))
         (lp)))))
  0)
