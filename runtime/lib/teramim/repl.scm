;;; repl.scm -- what the clients of one REPL share: the terminal and the
;;; programs connected to it (nrepl.scm).
;;;
;;; - The source text of the code each client typed.  A client's code is
;;;   in a file of its own, <NAME>, so an error report can show a line
;;;   that another client typed.
;;; - The errors that are still open.  Each has a name (e1, e2...) and
;;;   keeps its frames until it is closed.
(define-module (teramim repl)
  #:use-module (srfi srfi-1)
  #:use-module (srfi srfi-9)
  #:use-module (ice-9 threads)
  #:use-module ((system repl debug) #:select (stack->vector))
  #:export (add-source! forget-last-source! sources
            repl-error error-name error-owner error-key error-frames
            error-report error-summary
            open-error! close-error! close-errors-of! open-errors find-error))

(define lock (make-mutex))

;;; Sources: file name -> texts, newest first.

(define texts '())

(define (add-source! file text)
  (with-mutex lock
    (set! texts (assoc-set! texts file (cons text (or (assoc-ref texts file) '()))))))

;; The last text of FILE was no expression: keep only its line breaks,
;; so that the lines after it keep their numbers.
(define (forget-last-source! file)
  (with-mutex lock
    (let ((l (assoc-ref texts file)))
      (when (pair? l)
        (set! texts (assoc-set! texts file
                                (cons (string-filter #\newline (car l)) (cdr l))))))))

;; File name -> its whole text.
(define (sources)
  (with-mutex lock
    (map (lambda (e) (cons (car e) (string-concatenate-reverse (cdr e)))) texts)))

;;; Errors.  The report is made when the error happens, while the source
;;; text is what it was.

(define-record-type <repl-error>
  (make-error name owner key frames report summary)
  repl-error?
  (name error-name set-error-name!)     ; #f: not open
  (owner error-owner)                   ; the client's name
  (key error-key)
  (frames error-frames)                 ; a vector, innermost first
  (report error-report)                 ; text
  (summary error-summary))              ; (TITLE PLACE), or #f

(define (repl-error owner key args stack)
  (let* ((summary #f)
         (report (call-with-output-string
                   (lambda (port)
                     (set! summary (%rvm-report-error port key args stack (sources)))))))
    (make-error #f owner key (if stack (stack->vector stack) #()) report summary)))

;;; Open errors, newest first.

(define errors '())
(define count 0)
;; A client that never closes its errors keeps this many: frames hold on
;; to the values in them.
(define kept 10)

(define (open-error! e)
  (with-mutex lock
    (set! count (+ count 1))
    (set-error-name! e (string-append "e" (number->string count)))
    (let ((old (filter (lambda (x) (equal? (error-owner x) (error-owner e))) errors)))
      (when (>= (length old) kept)
        (set! errors (delq (last old) errors))))
    (set! errors (cons e errors))))

(define (close-error! e)
  (with-mutex lock (set! errors (delq e errors))))
(define (close-errors-of! owner)
  (with-mutex lock
    (set! errors (remove (lambda (e) (equal? (error-owner e) owner)) errors))))
(define (open-errors) errors)
(define (find-error name)
  (find (lambda (e) (equal? (error-name e) name)) errors))
