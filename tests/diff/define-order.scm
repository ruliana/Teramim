;; A variable read before its definition has run is an error.  At -O2
;; Guile's compiler goes on with #<unspecified> (docs/guile-bugs.md,
;; G47); its evaluator raises an error too.
(define (try name thunk)
  (write (cons name (catch 'unbound-variable thunk
                           (lambda (key who text args . rest) (cons key args)))))
  (newline))

(try 'operand (lambda () (+ 1 later)))
(try 'argument (lambda () (list later)))
(define (reads) later)
(try 'procedure reads)
(try 'itself (lambda () (define x (list x)) x))
(try 'local (lambda () (define a (+ b 1)) (define b 2) a))
(try 'letrec*
     (lambda () (letrec* ((a (lambda () b)) (c (a)) (b (list 1))) c)))
(try 'loop
     (lambda ()
       (define (sum n) (if (= n 0) 0 (+ (vector-ref table 0) (sum (- n 1)))))
       (define total (sum 3))
       (define table (vector 1 (sum 0)))
       total))

(define later (list 1 (reads-nothing)))
(define (reads-nothing) 2)
(try 'after (lambda () later))
;; The unspecified value is a value.
(define nothing (if #f #f))
(define (get-nothing) nothing)
(define other (get-nothing))
(try 'unspecified (lambda () (list (unspecified? nothing) (unspecified? other))))
