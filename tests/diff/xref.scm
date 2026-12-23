;; Who calls whom (docs/guile-bugs.md, G53: Guile answers with nothing).
(define-module (xref-test) #:declarative? #f
  #:use-module (system xref) #:use-module (srfi srfi-1))
(define (show x) (write x) (newline))
(define (names procs) (sort (map procedure-name procs) (lambda (a b) (string<? (symbol->string a) (symbol->string b)))))
(define (callers name)
  (names (append-map cdr (procedure-callers (cons '(xref-test) name)))))

(define (area w h) (* w h))
(define (total l) (fold + 0 (map (lambda (s) (area (car s) (cdr s))) l)))
(define (passes-it) (list area))
(define (private x) ((@@ (srfi srfi-1) filter-map) area x x))
(define (unrelated x) (string-append x "a"))

;; Before any of them ran, and after.
(show (names (procedure-callees total)))
(show (names (procedure-callees passes-it)))
(show (names (procedure-callees private)))
(show (callers 'area))
(show (total '((1 . 2) (3 . 4))))
(show (names (procedure-callees total)))
(show (callers 'area))
(show (callers 'total))
(show (procedure-callees car))
