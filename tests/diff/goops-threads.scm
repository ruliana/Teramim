;; Threads that define classes and methods, and call the generics, at the
;; same time: no method and no subclass gets lost, neither in the
;; generic nor in its cache. (Guile loses them: docs/guile-bugs.md, G57.)
(use-modules (oop goops) (ice-9 threads) (srfi srfi-1))

(define threads 8)
(define each 15)

(define-class <base> () (n #:init-keyword #:n #:getter base-n))
(define-generic area)
(define-method (area (x <base>)) 'base)

;; Every thread defines classes with a method of the shared generic, one
;; of a primitive (`abs`, no generic yet) and one of `equal?`, and
;; asks for the answer at once and again when all are done.
(define (work t)
  (map (lambda (i)
         (let* ((class (make-class (list <base>) '() #:name 'sub))
                (x (make class #:n (+ i (* t each)))))
           (area x)
           (add-method! area (method ((x class)) (base-n x)))
           (add-method! abs (method ((x class)) (- (base-n x))))
           (add-method! equal? (method ((a class) (b class)) 'same))
           (list x (eqv? (area x) (base-n x)))))
       (iota each)))

(define results
  (append-map join-thread
              (map (lambda (t) (call-with-new-thread (lambda () (work t))))
                   (iota threads))))
(define (all? good?) (count good? results))
(write (list 'at-once (all? cadr))) (newline)
(write (list 'area (all? (lambda (r) (eqv? (area (car r)) (base-n (car r))))))) (newline)
(write (list 'abs (all? (lambda (r) (eqv? (abs (car r)) (- (base-n (car r)))))))) (newline)
(write (list 'equal? (all? (lambda (r) (equal? (car r) (make (class-of (car r)) #:n 0)))))) (newline)
(write (list 'subclasses (length (class-direct-subclasses <base>)))) (newline)
(write (list 'methods (length (generic-function-methods area)))) (newline)
