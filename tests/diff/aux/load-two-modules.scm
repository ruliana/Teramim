;; Loaded by ../load-modules.scm: two modules in one file (G20).
(define-module (diff two-a) #:export (greet-macro))
(define (hello) 'hello)
(define-syntax greet-macro (syntax-rules () ((_) (hello))))
(define-module (diff two-b) #:use-module (diff two-a) #:export (two-b-result))
(define qux 30)
(define-syntax qux-id (identifier-syntax qux))
(define (two-b-result) (list (greet-macro) qux qux-id (equal? (module-name (current-module)) '(diff two-b))))
