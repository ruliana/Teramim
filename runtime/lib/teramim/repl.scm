;;; repl.scm -- what the clients of one REPL share: the terminal and the
;;; programs connected to it (nrepl.scm).
;;;
;;; - The source text of the code each client typed.  A client's code is
;;;   in a file of its own, <NAME>, so an error report can show a line
;;;   that another client typed.
;;; - The errors that are still open.  Each has a name (e1, e2...) and
;;;   keeps its frames until it is closed.  Its program can go on from any
;;;   of them.
(define-module (teramim repl)
  #:use-module (srfi srfi-1)
  #:use-module (srfi srfi-9)
  #:use-module (ice-9 format)
  #:use-module (ice-9 match)
  #:use-module (ice-9 threads)
  #:use-module (system vm frame)
  #:use-module ((teramim errors) #:select (own-frame-index))
  #:use-module ((system repl debug) #:select (stack->vector))
  #:export (exclusively interruptible
            before-run-hook
            current-client
            add-source! forget-last-source! sources
            repl-error error-name error-owner error-key error-frames
            error-report error-summary error-index
            error-frame-index error-retry error-return
            frame-variables
            error-restart set-error-restart! current-error
            open-error! close-error! close-errors-of! open-errors find-error))

;;; An interrupt runs an error handler where it lands, and the handler may
;;; open a prompt there.  So it must not land where a lock is held or
;;; where nothing catches it: the REPL works with asyncs blocked and lets
;;; them in for reading and for the program's code.

(define (interruptible thunk)
  "Call THUNK with asyncs let in, however deep they are blocked."
  ((@@ (guile) %rvm-with-asyncs) ((@@ (guile) %rvm-block-asyncs!) 0) thunk))

(define-syntax-rule (exclusively lock body ...)
  (call-with-blocked-asyncs
   (lambda ()
     (dynamic-wind
       (lambda () (take lock))
       (lambda () body ...)
       (lambda () (unlock-mutex lock))))))

;; What holds the lock may run a program (a reload): waiting for it can be
;; interrupted.
(define (take lock)
  (unless (lock-mutex lock (+ (current-time) 1))
    (interruptible (lambda () #t))
    (take lock)))

(define lock (make-mutex))

;; Runs before a client's code is compiled, and before the program of an
;; error goes on.
(define before-run-hook (make-hook))

;; The name of the client that this code runs for.
(define current-client (make-parameter "terminal"))

;;; Sources: file name -> texts, newest first.

(define texts '())

(define (add-source! file text)
  "Add TEXT to the end of FILE; the result is the line, from 0, where it starts."
  (exclusively lock
    (let ((before (or (assoc-ref texts file) '())))
      (set! texts (assoc-set! texts file (cons text before)))
      (fold (lambda (t line) (+ line (string-count t #\newline))) 0 before))))

;; The last text of FILE was no expression: keep only its line breaks,
;; so that the lines after it keep their numbers.
(define (forget-last-source! file)
  (exclusively lock
    (let ((l (assoc-ref texts file)))
      (when (pair? l)
        (set! texts (assoc-set! texts file
                                (cons (string-filter #\newline (car l)) (cdr l))))))))

;; File name -> its whole text.
(define (sources)
  (exclusively lock
    (map (lambda (e) (cons (car e) (string-concatenate-reverse (cdr e)))) texts)))

;;; Errors.  The report is made when the error happens, while the source
;;; text is what it was.

(define-record-type <repl-error>
  (make-error name owner key frames tag index variables report summary restart)
  repl-error?
  (name error-name set-error-name!)     ; #f: not open
  (owner error-owner)                   ; the client's name
  (key error-key)
  (frames error-frames)                 ; a vector, innermost first
  (tag error-tag)                       ; the prompt around its evaluation
  (index error-index)                   ; its frame, where the error is
  (variables error-variables)           ; function -> the variable it was in
  (report error-report)                 ; text
  (summary error-summary)               ; (TITLE PLACE), or #f
  (restart error-restart set-error-restart!)) ; how to go on, or #f

(define (repl-error owner key args stack)
  (let* ((summary #f)
         (report (call-with-output-string
                   (lambda (port)
                     (set! summary (%rvm-report-error port key args stack (sources))))))
         (frames (if stack (stack->vector stack) #())))
    (make-error #f owner key frames
                (match (fluid-ref %stacks) ((_ . tag) tag) (_ #f))
                (if stack (own-frame-index stack (sources)) 0)
                (function-variables frames)
                report summary #f)))

;; The error that the REPL of this thread is stopped at, or #f.
(define current-error (make-parameter #f))

;;; Going on from a frame.  A procedure of a module is called through its
;;; variable, so that one changed since the error is the new one.  Which
;;; variable that is must be found when the error happens: later its value
;;; is another procedure.

;; A stack overflow leaves millions of frames: the innermost ones do.
(define searched-frames 1000)

(define (function-variables frames)
  (define table (make-hash-table))
  (define modules
    (let walk ((m (resolve-module '() #f)) (acc '()))
      (hash-fold (lambda (name sub acc) (walk sub (cons sub acc))) acc (module-submodules m))))
  (define (variable-of function name)
    (any (lambda (m)
           (let ((v (hashq-ref (module-obarray m) name)))
             (and v (variable-bound? v)
                  (eqv? function (%procedure-function (variable-ref v)))
                  v)))
         modules))
  (let lp ((i 0))
    (when (< i (min searched-frames (vector-length frames)))
      (let* ((frame (vector-ref frames i))
             (function (%frame-function frame))
             (name (frame-procedure-name frame)))
        (when (and name (not (hashv-get-handle table function)))
          (hashv-set! table function (variable-of function name))))
      (lp (+ i 1))))
  table)

;; The index of the frame that WHICH names: a number, the name of its
;; procedure (the innermost such frame), or #f for the error's own.
(define (error-frame-index e which)
  (let ((n (vector-length (error-frames e))))
    (cond ((not which) (error-index e))
          ((exact-integer? which)
           (if (< -1 which n) which (error (format #f "there is no frame ~a" which))))
          (else
           (let lp ((i 0))
             (cond ((= i n) (error (format #f "no frame is a call of `~a'" which)))
                   ((eq? which (frame-procedure-name (vector-ref (error-frames e) i))) i)
                   (else (lp (+ i 1)))))))))

(define (error-frame e index)
  (when (zero? (vector-length (error-frames e)))
    (error "this error stopped no program"))
  (vector-ref (error-frames e) index))

;; Thunks that go on with the program of E, as if the frame INDEX had
;; just been called again, or had returned what THUNK returns.
(define (error-retry e index)
  (run-hook before-run-hook)
  (let* ((frame (error-frame e index))
         (arguments (cdr (frame-call-representation frame)))
         (variable (hashv-ref (error-variables e) (%frame-function frame)))
         (procedure (if variable (variable-ref variable) (%frame-procedure frame))))
    (unless (and procedure (not (memq '_ arguments)))
      (error (format #f "the call of `~a' cannot be made again: the compiler did not keep all of it.  A frame further out can."
                     (or (frame-procedure-name frame) "_"))))
    (error-return e index (lambda () (apply procedure arguments)))))
(define (error-return e index thunk)
  (let ((frame (error-frame e index))
        (tag (error-tag e)))
    ;; What it goes back to was in the prompt of a `start-stack', and says
    ;; so to the debugger (%stacks): here is that prompt again.
    (define (in-prompt thunk)
      (call-with-prompt tag thunk
        (lambda (k . args) (in-prompt (lambda () (apply k args))))))
    (lambda ()
      (in-prompt (lambda () (%call-in-frame frame tag thunk))))))

;; The variables of a frame that hold a value: name -> value.
(define (frame-variables frame)
  (delete-duplicates
   (filter-map (lambda (b)
                 (let ((v (false-if-exception (binding-ref b))))
                   (and (not (unspecified? v)) (cons (binding-name b) v))))
               (frame-bindings frame))
   (lambda (a b) (eq? (car a) (car b)))))

;;; Open errors, newest first.

(define errors '())
(define count 0)
;; A client that never closes its errors keeps this many: frames hold on
;; to the values in them.
(define kept 10)

(define (open-error! e)
  (exclusively lock
    (set! count (+ count 1))
    (set-error-name! e (string-append "e" (number->string count)))
    (let ((old (filter (lambda (x) (equal? (error-owner x) (error-owner e))) errors)))
      (when (>= (length old) kept)
        (set! errors (delq (last old) errors))))
    (set! errors (cons e errors))))

(define (close-error! e)
  (exclusively lock (set! errors (delq e errors))))
(define (close-errors-of! owner)
  (exclusively lock
    (set! errors (remove (lambda (e) (equal? (error-owner e) owner)) errors))))
(define (open-errors) errors)
(define (find-error name)
  (find (lambda (e) (equal? (error-name e) name)) errors))
