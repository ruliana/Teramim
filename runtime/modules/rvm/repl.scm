;;; repl.scm -- Guile's REPL on rvm: how it compiles, and what a terminal
;;; shows of the results.  Loaded when (system repl common)
;;; is (kernel.scm, %after-load).
(define-module (rvm repl)
  #:use-module (system base language)
  #:use-module (system repl common)
  #:use-module (rvm compile)
  #:use-module ((teramim repl) #:select (exclusively))
  #:use-module (ice-9 threads)
  #:use-module ((srfi srfi-1) #:select (length+))
  #:export (name-value cut-text before-compile-hook))

;; Runs before a client's code is compiled.
(define before-compile-hook (make-hook))

;; Guile's REPL compiles to bytecode and loads that; on rvm it compiles to
;; a thunk through (rvm compile).
(let ((common (resolve-module '(system repl common))))
  (define (private name) (module-ref common name))
  (module-set!
   common 'repl-prepare-eval-thunk
   (lambda (repl form)
     (run-hook before-compile-hook)
     (let ((lang (repl-language repl)))
       (if (and (language-evaluator lang)
                (or (null? (language-compilers lang))
                    (repl-option-ref repl 'interp)))
           (lambda () ((language-evaluator lang) form (current-module)))
           (compile-thunk form
                          #:from lang
                          #:opts ((private 'repl-compile-options) repl)
                          #:optimization-level ((private 'repl-optimization-level) repl)
                          #:warning-level ((private 'repl-warning-level) repl)
                          #:env (current-module))))))
  (module-set! common 'repl-print
               (lambda (repl val)
                 (if (not (unspecified? val))
                     (begin
                       (display (name-value val))
                       (cond
                        ((repl-option-ref repl 'print)
                         => (lambda (print) (print repl val)))
                        ((isatty? (current-output-port))
                         (display (if (getenv "NO_COLOR")
                                      (cut-text val)
                                      (%highlight (cut-text val))))
                         (newline))
                        (else
                         (write val)
                         (newline))))))))

;; Runs `before-print-hook', where the value history gives VAL its name,
;; and returns what it printed: "$1 = ".  One client of the REPL at a
;; time, because the history counts.
(define history-lock (make-mutex))
(define (name-value val)
  (exclusively history-lock
    (with-output-to-string (lambda () (run-hook before-print-hook val)))))

;;; What a terminal shows of a value: what `write' prints, but at most
;;; ITEMS elements of a list or vector, TOTAL values in all, and CHARS
;;; characters of anything else.  `,pp $1' prints all of it.
(define total 1000)

(define* (cut-text val #:optional (items 50) (chars 2000))
  (define left total)
  (define (more n) (string-append "... " (number->string n) " more"))
  (define (cut-string s)
    (let ((n (string-length s)))
      (if (> n chars)
          (string-append (substring s 0 chars) (more (- n chars)))
          s)))
  (define (whole v) (call-with-output-string (lambda (port) (write v port))))
  ;; Whether V is small enough to print as it is; a cycle is not.
  (define (small? v)
    (set! left (- left 1))
    (and (> left 0)
         (cond ((pair? v)
                (let lp ((v v) (n 0))
                  (cond ((pair? v) (and (< n items) (small? (car v)) (lp (cdr v) (+ n 1))))
                        ((null? v) #t)
                        (else (small? v)))))
               ((vector? v)
                (and (<= (vector-length v) items)
                     (let lp ((i 0))
                       (or (= i (vector-length v))
                           (and (small? (vector-ref v i)) (lp (+ i 1)))))))
               (else #t))))
  (define (print v port)
    (define (put s) (display s port))
    (set! left (- left 1))
    (cond ((<= left 0) (put "..."))
          ((pair? v)
           (put "(")
           (let lp ((v v) (n 0))
             (if (or (= n items) (<= left 0))
                 (put (let ((len (length+ v))) (if len (more len) "...")))
                 (begin
                   (print (car v) port)
                   (cond ((pair? (cdr v)) (put " ") (lp (cdr v) (+ n 1)))
                         ((not (null? (cdr v))) (put " . ") (print (cdr v) port))))))
           (put ")"))
          ((vector? v)
           (put "#(")
           (let ((len (vector-length v)))
             (let lp ((i 0))
               (if (< i len)
                   (begin
                     (if (> i 0) (put " "))
                     (if (or (= i items) (<= left 0))
                         (put (more (- len i)))
                         (begin (print (vector-ref v i) port) (lp (+ i 1))))))))
           (put ")"))
          (else (put (cut-string (whole v))))))
  (if (small? val)
      (cut-string (whole val))
      (begin
        (set! left total)
        (call-with-output-string (lambda (port) (print val port))))))
