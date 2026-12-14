;; Compiled code calls an applicable struct (a GOOPS generic, a procedure
;; with setter) by calling its procedure, reads `class-of` without
;; leaving, and takes a fixed number of returned values inline.  Each
;; function is made hot, then run with callees and values of other kinds.
(use-modules (oop goops))
(define (warm f . args)
  (let lp ((i 0)) (when (< i 3000) (apply f args) (lp (+ i 1)))))
(define (try f . args)
  (catch #t (lambda () (apply f args)) (lambda (key . rest) (list 'error key))))
(define (show name f warm-args . cases)
  (apply warm f warm-args)
  (display name)
  (for-each (lambda (c) (display " ") (write (apply try f c))) cases)
  (newline))

(define-class <a> () (x #:init-keyword #:x #:getter x-of))
(define-class <b> (<a>))
(define-generic g)
(define-method (g (o <a>)) (list 'a (x-of o)))
(define-method (g (o <b>)) (cons 'b (next-method)))
(define-method (g (o <integer>)) (list 'int o))
(define-method (g (o <string>) (p <symbol>)) (list 'str o p))
(define a (make <a> #:x 1))
(define b (make <b> #:x 2))
(define ps (make-procedure-with-setter (lambda (o) (list 'get o)) (lambda (o v) (list 'set o v))))
(define nested (make-procedure-with-setter ps ps))

;; A call that is not a tail call, with every kind of callee.
(define (call1 f o) (cons 'r (f o)))
(show 'call1 call1 (list g a)
      (list g b) (list g 5) (list g 'none) (list ps 7) (list nested 8) (list car '(1 2)) (list 5 5)
      (list (lambda (o) (values o o)) 1) (list (lambda (o) (values)) 1))
;; The same call in tail position.
(define (tail1 f o) (f o))
(show 'tail1 tail1 (list g a)
      (list g b) (list g 5) (list g 'none) (list ps 7) (list nested 8) (list car '(1 2)) (list "f" 5))
;; Two arguments: another arity of the generic.
(define (call2 f o p) (cons 'r (f o p)))
(show 'call2 call2 (list g "s" 'y) (list g "s" 1) (list g a a) (list ps 1 2))

;; class-of: instances, immediates, heap numbers, classes made on demand.
(define (class-name-of o) (class-name (class-of o)))
(define rtd (make-record-type 'point '(x y)))
(show 'class-of class-name-of (list a)
      (list b) (list 1) (list 1.5) (list (expt 2 80)) (list 1/2) (list #\a) (list "s") (list 'sym)
      (list '()) (list '(1)) (list #t) (list (vector 1)) (list car) (list g) (list <a>)
      (list ((record-constructor rtd) 1 2)) (list rtd) (list (current-output-port))
      (list (make-hash-table)) (list #:key) (list ps))
(define (same-class? o p) (eq? (class-of o) (class-of p)))
(show 'same-class same-class? (list a a) (list a b) (list b b) (list 1 2) (list 1 1.0) (list "a" 'a))

;; A fixed number of values, taken inline; any other count is an error.
(define (two f) (call-with-values f (lambda (p q) (list p q))))
(show 'two two (list (lambda () (values 1 2)))
      (list (lambda () (values 1 2 3))) (list (lambda () 1)) (list (lambda () (values)))
      (list (lambda () (values 'a 'b))))
(define (three f)
  (call-with-values f (lambda (p q r) (vector r q p))))
(show 'three three (list (lambda () (values 1 2 3)))
      (list (lambda () (values 1 2))) (list (lambda () (values 1 2 3 4))) (list (lambda () (values "x" 'y 3.5))))
;; First value kept, the rest dropped.
(define (first-of f) (+ 1 (f)))
(show 'first-of first-of (list (lambda () 1))
      (list (lambda () (values 5 6))) (list (lambda () (values))) (list (lambda () (values 1 2 3))))
;; Nothing expected.
(define (none f) (f) 'done)
(show 'none none (list (lambda () 1)) (list (lambda () (values))) (list (lambda () (values 1 2))))
