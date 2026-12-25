;; Code compiled to a bytevector or a file, and loaded again: what Geiser,
;; `eval-string' and `compile-file' do.
(use-modules (system base compile) (system vm loader) (ice-9 eval-string)
             (rnrs bytevectors))
(define (show x) (write x) (newline))
(define-syntax-rule (key-of e)
  (catch #t (lambda () e 'none) (lambda (key . args) key)))

(define code (compile '(begin (define loaded-x 5) (* loaded-x 2)) #:to 'bytecode))
(show (bytevector? code))
(define thunk (load-thunk-from-memory code))
(show (procedure? thunk))
(show (defined? 'loaded-x))
(show (thunk))
(show loaded-x)
(show (compile '(let ((s "λ\x00;é")) (string-length s))))
(show (compile code #:from 'bytecode #:to 'value))
(show (call-with-values (lambda () (compile '(values 1 2))) list))

;; A module, compiled to a file.
(define dir (mkdtemp (string-append (or (getenv "TMPDIR") "/tmp") "/tera-load-code-XXXXXX")))
(define base (string-append dir "/code"))
(define source (string-append base ".scm"))
(define object (string-append base ".go"))
(call-with-output-file source
  (lambda (port)
    (write '(define-module (load-code-test) #:export (twice (my-if . iff))) port)
    (write '(define-syntax-rule (my-if a b c) (cond (a b) (else c))) port)
    (write '(define (twice x) "Twice X." (my-if #t (* 2 x) x)) port)
    (write '(twice 4) port)))
(show (string=? object (compile-file source #:output-file object
                                     #:canonicalization 'absolute)))
(show (save-module-excursion (lambda () (load-compiled object))))
(define twice (@ (load-code-test) twice))
(show (twice 21))
(show (procedure-documentation twice))
(show (save-module-excursion (load-thunk-from-file object)))
(delete-file source)
(delete-file object)
(rmdir dir)

;; Several forms are one unit; the value is the last one's.
(show (eval-string "(define ev-a 1) (define ev-b (+ ev-a 1)) (list ev-a ev-b)" #:compile? #t))
(show (eval-string "" #:compile? #t))
(show (module-name (eval-string "(current-module)" #:compile? #t #:module (resolve-module '(srfi srfi-1)))))

;; What is not compiled code.
(show (key-of (load-thunk-from-memory (string->utf8 "nonsense"))))
(show (key-of (load-thunk-from-memory "nonsense")))
(show (key-of (load-compiled object)))
