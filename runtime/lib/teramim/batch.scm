;;; batch.scm -- the batch debugger: `tera --batch --break ... FILE'.
;;;
;;; The breakpoints are on the command line, and nobody is asked anything:
;;; at each one the debugger does what the command line says, and the
;;; program goes on or ends.  What it prints goes to the error port, so the
;;; program's own output stays as it is.
;;;
;;; - A breakpoint waits for its file.  The kernel says when a file's code
;;;   is there, before any of it runs (`%file-compiled'), and the places
;;;   that the breakpoints name in it are marked.  The debug engine stops
;;;   there, in every thread, and nowhere else.
;;; - `--catch' is a breakpoint too, in `raise-exception': every error goes
;;;   through it, whoever catches it later.
;;; - Steps use the VM hooks of the thread that stopped.
(define-module (teramim batch)
  #:use-module (srfi srfi-1)
  #:use-module (srfi srfi-9)
  #:use-module (ice-9 format)
  #:use-module (ice-9 match)
  #:use-module (ice-9 threads)
  #:use-module (system vm frame)
  #:use-module (system vm vm)
  #:use-module ((rvm repl) #:select (cut-text))
  #:use-module ((teramim errors)
                #:select (report-error report-stop report-place own-frame-index resolve-file))
  #:use-module ((teramim repl) #:select (frame-variables))
  #:export (batch-options call-with-breakpoints batch-usage))

(define batch-usage "
Batch debugger, for scripts and coding agents: it never waits for input.

  --batch        run with the breakpoints below; print to the error output
  --break WHERE [if: EXPR] [ACTION]
                 WHERE is FILE:LINE or the name of a function of the program
  --catch KEY [if: EXPR] [ACTION]
                 stop where an error is raised, even if the program catches
                 it; KEY is its key or type, or `all'

  Without ACTION: show the calls, the line and the variables, and end the
  program.  ACTION is one of:
  log: TEXT      print TEXT, with the value of each {EXPR}, and go on
  do: COMMANDS   run COMMANDS and go on
  pre: COMMANDS  run COMMANDS and end the program

  COMMANDS are separated by ` ;; '.  Each is an expression, which sees the
  variables of the function, or one of: locals, bt, up, down, step (to the
  next line), next (the same, over calls), finish (until the function
  returns).

  tera --batch --break 'shop.scm:12 log: n={n} total={(+ n tax)}' shop.scm
  tera --batch --break 'price if: (> n 100) pre: locals ;; next ;; n' shop.scm
  tera --batch --catch wrong-type-arg shop.scm
  tera --batch --break shop.scm:12 -L . -c '(use-modules (shop)) (price 3)'

  Exit status: the program's own; 0 when the debugger ended it; 1 when a
  breakpoint is wrong, or was never set because its file or function never
  loaded.
")

(define-record-type <breakpoint>
  (make-breakpoint text kind place line condition action state error)
  breakpoint?
  (text breakpoint-text)                ; as on the command line
  (kind breakpoint-kind)                ; line, function or error
  (place breakpoint-place)              ; a file's full name, a function's, a key
  (line breakpoint-line)                ; from 0
  (condition breakpoint-condition)      ; an expression or #f
  (action breakpoint-action)            ; (KIND . PARTS)
  ;; #f: its place is not there yet; then set, reached, stopped.
  (state breakpoint-state set-breakpoint-state!)
  (error breakpoint-error set-breakpoint-error!)) ; of its condition, or #f

;;; ------------------------------------------------------------------
;;; Output

(define (say fmt . args)
  (let ((port (current-error-port)))
    (apply format port fmt args)
    (force-output port)))

(define (usage-error fmt . args)
  (say "tera: ~a~%Try `tera --help'.~%" (apply format #f fmt args))
  (primitive-exit 1))

(define (end-program status)
  (flush-all-ports)
  (primitive-exit status))

;;; ------------------------------------------------------------------
;;; The command line

;; The options of ARGS that are the debugger's, as ((NAME . VALUE) ...),
;; and the rest.  Those of the program, after its name, are not looked at.
(define (batch-options args)
  (let lp ((args args) (own '()) (rest '()))
    (match args
      (("--batch" . more) (lp more (cons '("--batch" . #t) own) rest))
      (((and name (or "--break" "--catch")) . more)
       (match more
         ((value . more) (lp more (acons name value own) rest))
         (() (usage-error "~a needs a place to stop at" name))))
      (((and option (or "-L" "-C" "-x" "-l" "-e" "--language")) value . more)
       (lp more own (cons* value option rest)))
      (((and option (? (lambda (a) (string-prefix? "-" a)))
             (not (or "-" "--" "-s" "-c"))) . more)
       (lp more own (cons option rest)))
      (_ (cond ((null? own))
               ((not (assoc "--batch" own)) (usage-error "~a works with --batch" (car (last own))))
               ((member args '(() ("--"))) (usage-error "--batch needs a program")))
         (values (remove (lambda (o) (equal? (car o) "--batch")) (reverse own))
                 (append-reverse rest args)
                 (pair? own))))))

(define (parse-breakpoint option)
  (define text (cdr option))
  (define (wrong fmt . args)
    (usage-error "~a '~a': ~a" (car option) text (apply format #f fmt args)))
  (define (read-expression s)
    (match (catch #t
             (lambda () (call-with-input-string s (lambda (p) (let* ((x (read p)) (y (read p))) (cons x y)))))
             (lambda _ #f))
      ((x . (? eof-object?)) (if (eof-object? x) (wrong "an expression is missing") x))
      (_ (wrong "`~a' is not one expression" s))))
  ;; "sum={(+ a b)}" => ("sum=" ((+ a b)))
  (define (read-template s)
    (match (string-index s #\{)
      (#f (list s))
      (open
       (let lp ((close (string-index s #\} open)))
         (unless close (wrong "`{' is not closed, or holds no expression"))
         (match (false-if-exception
                 (call-with-input-string (substring s (1+ open) close)
                   (lambda (p) (let* ((x (read p)) (y (read p))) (list x y)))))
           (((? (negate eof-object?) x) (? eof-object?))
            (cons* (substring s 0 open) (list x) (read-template (substring s (1+ close)))))
           (_ (lp (string-index s #\} (1+ close)))))))))
  (define (read-command s)
    (match (string-trim-both (if (string-prefix? "," s) (substring s 1) s))
      ((or "locals" "l") 'locals)
      ((or "bt" "backtrace" "where") 'bt)
      ("up" 'up) ("down" 'down) ("step" 'step) ("next" 'next) ("finish" 'finish)
      (s (cons s (read-expression s)))))
  (define (read-commands s)
    (let lp ((s s) (commands '()))
      (match (string-contains s " ;; ")
        (#f (reverse (cons (read-command s) commands)))
        (i (lp (string-trim (substring s (+ i 4))) (cons (read-command (substring s 0 i)) commands))))))
  ;; Where the first word of WORDS starts in S: (START . AFTER), or #f.
  (define (find-word s . words)
    (reduce (lambda (a b) (if (< (car a) (car b)) a b)) #f
            (filter-map (lambda (w)
                          (let* ((w (string-append " " w)) (i (string-contains s w)))
                            (and i (list i (+ i (string-length w)) (string->symbol (string-trim-both w (char-set #\space #\:)))))))
                        words)))
  (define-values (head action)
    (match (find-word text "log:" "do:" "pre:")
      (#f (values text '(stop)))
      ((start after kind)
       (let ((s (string-trim-both (substring text after))))
         (values (substring text 0 start)
                 (cons kind (if (eq? kind 'log) (read-template s) (read-commands s))))))))
  (define-values (where condition)
    (match (find-word head "if:")
      (#f (values (string-trim-both head) #f))
      ((start after _) (values (string-trim-both (substring head 0 start))
                               (read-expression (substring head after))))))
  (define (breakpoint kind place line)
    (make-breakpoint text kind place line condition action #f #f))
  (when (or (string-null? where) (string-any char-whitespace? where))
    (wrong "expected FILE:LINE or a name, then if:, log:, do: or pre:"))
  (if (string=? (car option) "--catch")
      (breakpoint 'error (string->symbol where) #f)
      (let* ((colon (string-rindex where #\:))
             (line (and colon (string->number (substring where (1+ colon))))))
        (cond
         ((and line (exact-integer? line) (> line 0))
          (let ((file (resolve-file (substring where 0 colon))))
            (unless file (wrong "there is no file ~a" (substring where 0 colon)))
            (breakpoint 'line (canonicalize-path file) (1- line))))
         ((or (string-suffix? ".scm" where) (and (string->number where) #t) (and colon (file-exists? (substring where 0 colon))))
          (wrong "a line is needed: FILE:LINE"))
         (else (breakpoint 'function (string->symbol where) #f))))))

;;; ------------------------------------------------------------------
;;; Marking the places

(define breakpoints '())
;; (FUNCTION . PC) -> its breakpoints.
(define places (make-hash-table))

(define (stop-at! function pc breakpoint)
  (let ((key (cons function pc)))
    (hash-set! places key (append (hash-ref places key '()) (list breakpoint)))
    (set-breakpoint-state! breakpoint 'set)
    (%function-stop! function pc)))

(define (entries function)
  (filter-map (match-lambda ((pc . entry?) (and entry? pc))) (%function-places function)))

;; The full name of a source file as the debug tables have it.
(define full-name
  (let ((names (make-hash-table)))
    (lambda (file)
      (or (hash-ref names file)
          (let ((name (or (false-if-exception (canonicalize-path (resolve-file file))) file)))
            (hash-set! names file name)
            name)))))

;; The places of FUNCTION in FILE: ((LINE . PC) ...).  A line has the place
;; where the function first gets to it, and each other one that gets there
;; from another line with the same expression: the compiler may copy code.
;; (Coming back to a line with the value of an argument on the next line is
;; not getting there again.)  A clause's first line is its entry, where the
;; arguments are there.
(define (line-places function file)
  (define sources (vector-ref (%function-debug function) 3))
  (define (source-at pc)                ; (LINE . COLUMN) or #f
    (let lp ((l sources) (found #f))
      (match l
        ((#(start f line column) . rest)
         (if (<= start pc)
             (lp rest (and (string? f) (equal? (full-name f) file) (cons line column)))
             found))
        (() found))))
  (let lp ((l (%function-places function)) (before #f) (first '()) (found '()))
    (match l
      (() (reverse found))
      (((pc . _) . rest)
       (match (source-at pc)
         (#f (lp rest before first found))
         ((and source (line . column))
          (match (assv line first)
            (#f (lp rest line (cons source first) (acons line pc found)))
            ((_ . (? (lambda (c) (and (= c column) (not (eqv? line before))))))
             (lp rest line first (acons line pc found)))
            (_ (lp rest line first found)))))))))

;; The functions from FIRST on are those of one file of the program, the
;; code of the file PATH itself among them.
(define (mark-file! path first)
  (define functions
    (filter %function-debug (iota (- (%function-count) first) first)))
  (define (name f) (vector-ref (%function-debug f) 0))
  (define (first-line f file)
    (any (match-lambda (#(_ f line _) (and (string? f) (equal? (full-name f) file) line)))
         (vector-ref (%function-debug f) 3)))
  (define (mark-line! b)
    (define file (breakpoint-place b))
    (define all
      (append-map (lambda (f) (map (match-lambda ((line . pc) (list line f pc))) (line-places f file)))
                  functions))
    ;; Another file has only what a macro of FILE expanded to there.
    (define lines
      (filter (if (equal? file path)
                  (lambda (n) (>= n (breakpoint-line b)))
                  (lambda (n) (= n (breakpoint-line b))))
              (map car all)))
    (when (pair? lines)
      (let* ((line (apply min lines))
             (here (filter (lambda (p) (= (car p) line)) all))
             ;; The line that defines a function is that function's: the
             ;; file's own code there only makes it.
             (starts (filter (lambda (p) (and (pair? (entries (cadr p)))
                                              (name (cadr p))
                                              (eqv? (first-line (cadr p) file) line)))
                             here)))
        (unless (= line (breakpoint-line b))
          (say "breakpoint ~a: no code on that line, stopping at line ~a~%" (breakpoint-text b) (1+ line)))
        (for-each (match-lambda ((_ f pc) (stop-at! f pc b)))
                  (if (pair? starts) starts here)))))
  (for-each
   (lambda (b)
     (match (breakpoint-kind b)
       ('line (mark-line! b))
       ('function
        (for-each (lambda (f)
                    (when (eq? (name f) (breakpoint-place b))
                      (for-each (lambda (pc) (stop-at! f pc b)) (entries f))))
                  functions))
       (_ #f)))
   breakpoints))

(define lock (make-recursive-mutex))
(define marked 0)                       ; the functions seen
(define (file-compiled path)
  (with-mutex lock
    (let ((first marked))
      (set! marked (%function-count))
      (match (%rvm-live-file path)
        ((path . _) (mark-file! path first))
        (_ #f)))))

;;; ------------------------------------------------------------------
;;; Expressions

;; The module of the program's file that FRAME runs.
(define frame-module
  (let ((modules (make-hash-table)))
    (define (find-module file)
      (let walk ((m (resolve-module '() #f)))
        (or (and (module-filename m) (equal? (full-name (module-filename m)) file) m)
            (hash-fold (lambda (name sub found) (or found (walk sub))) #f (module-submodules m)))))
    (lambda (frame)
      (match (frame-source frame)
        ((_ (? string? file) . _)
         (let ((file (full-name file)))
           (or (hash-ref modules file)
               (let ((m (find-module file)))
                 (when m (hash-set! modules file m))
                 (or m (resolve-module '(guile-user)))))))
        (_ (resolve-module '(guile-user)))))))

;; Expressions become procedures of the variables they can see, once for
;; each set of names.
(define procedures (make-hash-table))
(define (evaluate expression frame variables)
  (let* ((module (frame-module frame))
         (key (cons* module (map car variables) expression))
         (procedure (or (hash-ref procedures key)
                        (let ((p (eval `(lambda ,(map car variables) ,expression) module)))
                          (hash-set! procedures key p)
                          p))))
    (save-module-excursion
     (lambda ()
       (set-current-module module)
       (apply procedure (map cdr variables))))))

(define (error-text key args)
  (match (cons key args)
    (('unbound-variable _ _ (name) . _)
     (format #f "`~a' has no value here" name))
    (_ (string-trim-both
        (call-with-output-string (lambda (p) (print-exception p #f key args)))))))

;; What an expression gives, as text.
(define (value-text expression frame variables)
  (catch #t
    (lambda ()
      (call-with-values (lambda () (evaluate expression frame variables))
        (lambda values (string-join (map cut-text values) " "))))
    (lambda (key . args) (string-append "<error: " (error-text key args) ">"))))

(define (holds? b frame variables)
  (or (not (breakpoint-condition b))
      (catch #t
        (lambda () (evaluate (breakpoint-condition b) frame variables))
        (lambda (key . args)
          (set-breakpoint-error! b (error-text key args))
          #f))))

;;; ------------------------------------------------------------------
;;; Stopping

;; Below the current directory, the name from there.
(define short-name
  (let ((here (string-append (getcwd) "/")))
    (lambda (file)
      (if (string-prefix? here file) (substring file (string-length here)) file))))

(define (frame-place frame)
  (match (frame-source frame)
    ((_ (? string? file) line . _) (format #f "~a:~a" (short-name file) (1+ line)))
    (_ "?")))

(define (at-stop frame)
  (define address (%frame-code-address frame))
  (define here
    (with-mutex lock (hash-ref places (cons (ash address -24) (logand address #xffffff)) '())))
  (for-each (lambda (b)
              (if (eq? (breakpoint-kind b) 'error)
                  (stop-at-error b frame)
                  (let* ((stack (make-stack frame)))
                    (stop b stack 0 '() (lambda (port) (report-stop port (breakpoint-text b) stack 0))))))
            here))

(define (stop-at-error b frame)
  (define exn (assq-ref (frame-variables frame) 'exn))
  (define key (exception-kind exn))
  (when (error-matches? exn key (breakpoint-place b))
    (let* ((stack (make-stack frame))
           (index (own-frame-index stack '())))
      (stop b stack index `((exception . ,exn))
            (lambda (port)
              (format port "stopped: `~a' raised~%" key)
              (report-error port key (exception-args exn) stack '()))))))

(define (error-matches? exn key wanted)
  (define (type-names exn)
    (append-map (lambda (e)
                  (if (struct? e)
                      (let ((type (struct-vtable e)))
                        (map record-type-name (cons type (vector->list (record-type-parents type)))))
                      '()))
                (if (exception? exn) (simple-exceptions exn) '())))
  (define (bare name) (string->symbol (string-trim (symbol->string name) #\&)))
  (cond ((eq? wanted 'all) (not (eq? key 'quit)))
        ((or (eq? wanted key) (eq? wanted exn)) #t) ; (raise 'KEY) too
        (else (and (memq (bare wanted) (map bare (type-names exn))) #t))))

;; B was reached in the frame INDEX of STACK.  EXTRA are more variables
;; for its expressions; REPORT prints where the program is.
(define (stop b stack index extra report)
  (define frame (stack-ref stack index))
  (define (variables frame) (append extra (frame-variables frame)))
  (unless (eq? (breakpoint-state b) 'stopped) (set-breakpoint-state! b 'reached))
  (when (holds? b frame (variables frame))
    (set-breakpoint-state! b 'stopped)
    (match (breakpoint-action b)
      (('log . parts)
       (let ((text (string-concatenate
                    (map (match-lambda
                           ((? string? s) s)
                           ((expression) (value-text expression frame (variables frame))))
                         parts))))
         (with-mutex lock (say "[~a] ~a~%" (frame-place frame) text))))
      ((kind . commands)
       (with-mutex lock
         (report (current-error-port))
         (run-commands (if (eq? kind 'stop) '(locals) commands)
                       stack index variables (not (eq? kind 'do))))))))

(define (print-locals frame)
  (match (frame-variables frame)
    (() (say "  no variables~%"))
    (l (for-each (match-lambda ((name . value) (say "  ~a = ~a~%" name (cut-text value)))) l))))

(define (run-commands commands stack index variables end?)
  (define frame (stack-ref stack index))
  (define (own-frame from by)
    (let lp ((i (+ from by)))
      (cond ((not (< -1 i (stack-length stack))) #f)
            ((own? (stack-ref stack i)) i)
            (else (lp (+ i by))))))
  (match commands
    (() (when end?
          (say "stopped here: the rest of the program did not run~%")
          (end-program 0)))
    ((command . rest)
     (say "> ~a~%" (if (pair? command) (car command) command))
     (match command
       ((_ . expression)
        (match (value-text expression frame (variables frame))
          ("#<unspecified>" #f)
          (text (say "~a~%" text)))
        (run-commands rest stack index variables end?))
       ('locals (print-locals frame)
                (run-commands rest stack index variables end?))
       ('bt (report-stop (current-error-port) "here" stack index)
            (run-commands rest stack index variables end?))
       ((or 'up 'down)
        (let ((to (own-frame index (if (eq? command 'up) 1 -1))))
          (if to
              (report-place (current-error-port) (stack-ref stack to))
              (say "there is no call further ~a~%" command))
          (run-commands rest stack (or to index) variables end?)))
       (_ (go-on-until command (stack-ref stack 0)
                       (lambda (frame)
                         (let ((stack (make-stack frame)))
                           (with-mutex lock
                             (report-place (current-error-port) frame)
                             (run-commands rest stack 0 frame-variables end?))))))))))

;;; ------------------------------------------------------------------
;;; Steps

(define (own? frame)
  (match (frame-source frame)
    ((_ (? string? file) . _) (and (%rvm-live-file (full-name file)) #t))
    (_ #f)))

;; The steps that have not stopped yet.
(define waiting '())

;; Lets the program go on, and calls THEN with the frame where COMMAND
;; stops.
(define (go-on-until command frame then)
  (define start (frame-address frame))
  (define (place frame) (match (frame-source frame) ((_ file line . _) (cons file line)) (_ #f)))
  (define from (place frame))
  (define name (or (frame-procedure-name frame) "_"))
  (define id (list command))
  (define (add! add) (set! waiting (cons id waiting)) (add))
  (define (done!) (set! waiting (delq id waiting)))
  (define (at-label frame)
    (when (and (if (eq? command 'step) #t (<= (frame-address frame) start))
               (own? frame)
               (not (and (= (frame-address frame) start) (equal? (place frame) from))))
      (vm-remove-next-hook! at-label)
      (done!)
      (then frame)))
  (define (at-return frame)
    (when (<= (frame-address frame) start)
      (vm-remove-return-hook! at-return)
      (say "`~a' returned ~a~%" name
           (string-join (map cut-text (frame-return-values frame)) " "))
      (done!)
      (then frame)))
  (if (eq? command 'finish)
      (add! (lambda () (vm-add-return-hook! at-return)))
      (add! (lambda () (vm-add-next-hook! at-label)))))

;;; ------------------------------------------------------------------
;;; Running the program

;; What was asked for and did not happen.
(define (at-end)
  (define (explain b)
    (define kind (breakpoint-kind b))
    (match (breakpoint-state b)
      ('stopped #f)
      ('reached
       (if (breakpoint-error b)
           (format #f "never stopped, its condition failed: ~a" (breakpoint-error b))
           "never stopped: its condition was always false"))
      ('set (if (eq? kind 'error) "never stopped: no such error" "never reached"))
      (#f (if (eq? kind 'line)
              "never set: the program did not load that file, or it has no code from that line on (a file that defines several modules cannot have breakpoints)"
              "never set: the program loaded no function of that name"))))
  (flush-all-ports)
  (for-each (match-lambda ((command) (say "the program ended before `~a' stopped~%" command))) waiting)
  (for-each (lambda (b)
              (let ((why (explain b)))
                (when why (say "breakpoint ~a: ~a~%" (breakpoint-text b) why))))
            breakpoints)
  (unless (every breakpoint-state breakpoints) (end-program 1)))

(define (call-with-breakpoints options thunk)
  "Call THUNK, a program, with the breakpoints of OPTIONS (from
`batch-options')."
  (set! breakpoints (map parse-breakpoint options))
  (set! marked (%function-count))
  (%batch-debugger! file-compiled at-stop)
  (let ((raise (%procedure-function raise-exception)))
    (for-each (lambda (b)
                (when (eq? (breakpoint-kind b) 'error)
                  (for-each (lambda (pc) (stop-at! raise pc b)) (entries raise))))
              breakpoints))
  (dynamic-wind
    (lambda () #f)
    (lambda ()
      ;; The debug engine, where breakpoints are.
      (set-vm-trace-level! 1)
      (thunk))
    at-end))
