;; Modules that Teramim loads only when something needs them: the compiler
;; behind (system base compile), the primitives (oop goops) and
;; (ice-9 atomic) tell the compiler about, the REPL behind its commands.
(use-modules (oop goops) (ice-9 atomic) (system base compile))

;; class-of, before and after the compiler is in memory.
(define (kind x) (class-name (class-of x)))
(display (map kind (list 1 "s" 'a 1.5 '() #\c (list 1) (vector 1))))
(newline)
(define-class <point> () (x #:init-keyword #:x #:accessor point-x))
(define-method (norm (p <point>)) (abs (point-x p)))
(define p (make <point> #:x -3))
(display (list (kind p) (norm p)))
(newline)

(define box (make-atomic-box 1))
(define (bump!) (atomic-box-set! box (+ 1 (atomic-box-ref box))))
(bump!)
(display (list (atomic-box-ref box)
               (atomic-box-swap! box 10)
               (atomic-box-compare-and-swap! box 10 11)
               (atomic-box-compare-and-swap! box 10 12)
               (atomic-box? box) (atomic-box? 1)))
(newline)

;; The same, compiled by a compiler that was loaded late.
(define (run form) (compile form #:env (current-module)))
(display (run '(map kind (list 1 "s" 'a p))))
(display (run '((lambda (b) (atomic-box-set! b 5) (atomic-box-ref b)) (make-atomic-box 0))))
(display (run '(let ((c (class-of p))) (and (eq? c <point>) (norm p)))))
(newline)
(display (compile '(+ 1 2) #:to 'tree-il))
(newline)
(display (catch #t (lambda () (run '(atomic-box-ref 1))) (lambda (k . a) k)))
(display (catch #t (lambda () (run '(let ((x 1) (x 2)) x))) (lambda (k . a) k)))
(newline)

;; A module that comes after them uses all of it.
(define-module (late one) #:use-module (oop goops) #:use-module (ice-9 atomic) #:export (which))
(define-generic which)
(define-method (which (n <integer>)) (atomic-box-ref (make-atomic-box n)))
(define-method (which (s <string>)) (class-name (class-of s)))
(define-module (guile-user) #:use-module (late one))
(display (list (which 3) (which "x")))
(newline)

;; REPL commands, without a REPL.
(use-modules (system repl common) (system repl command))
(display (call-with-output-string
          (lambda (port)
            (with-output-to-port port
              (lambda ()
                (call-with-input-string "help module\n"
                  (lambda (in) (with-input-from-port in (lambda () (meta-command (make-repl 'scheme)))))))))))
