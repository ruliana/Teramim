;; A compiler for another machine that uses the compiler's own passes gets
;; the code Guile's give: Teramim's check for a `letrec' variable that is
;; not set yet ends in a primitive its backend may not know.
(use-modules (language tree-il) (language tree-il fix-letrec)
             (system base compile) (system base target) (ice-9 match))

(define (primitives x)
  (match x
    (('primcall name . rest) (cons name (primitives rest)))
    ((x . rest) (append (primitives x) (primitives rest)))
    (_ '())))
(define (fixed expression)
  (primitives
   (unparse-tree-il
    (fix-letrec (compile expression #:from 'scheme #:to 'tree-il #:env (current-module)
                         #:optimization-level 0)))))

(define cycle
  '(lambda (make)
     (letrec* ((a (make (lambda () b))) (b (make (lambda () a)))) (list a b))))
(with-target "wasm32-unknown-hoot"
  (lambda () (write (fixed cycle)) (newline)))
