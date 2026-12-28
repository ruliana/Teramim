;; A primitive gives one answer, however the program calls it: in compiled
;; code with variables, with a constant on either side, and as a value that
;; `apply' gets.  Each way is other code (the compiler's reducers, the
;; operations of the machine, the primitive itself).  Prints the calls whose
;; answers differ.
;; (one-answer.scm.expected is from tera: Guile does not compile the program,
;; docs/guile-bugs.md G69.)
(define kinds
  (vector 0 1 -1 3 61 62 64 -256 (1- (expt 2 60)) (1- (expt 2 61)) (expt 2 61)
        (- (expt 2 61)) (expt 2 64) (- (expt 10 30)) 1/2 -7/3 0.0 -0.0 2.5
        1e300 +inf.0 +nan.0 1+2i #f '() #\a "a" 'a '(a . b) #(1 2)))

(define (answer p . args)
  (catch #t (lambda () (apply p args)) (lambda (key . rest) '!)))
(define differ 0)
(define (same how name expected got . args)
  (unless (equal? (object->string expected) (object->string got))
    (set! differ (1+ differ))
    (write (list how name args expected got))
    (newline)))
(define places (iota (vector-length kinds)))
(define (kind i) (vector-ref kinds i))
(define (one name p direct)
  (for-each
   (lambda (i)
     (same 'variable name (answer p (kind i)) (answer direct i) (kind i)))
   places))
(define (two name p direct)
  (for-each
   (lambda (i)
     (for-each
      (lambda (j)
        (same 'variables name (answer p (kind i) (kind j)) (answer direct i j)
              (kind i) (kind j)))
      places))
   places))
(define (constant name p c left right)
  (for-each
   (lambda (i)
     (same 'left name (answer p c (kind i)) (answer left i) c (kind i))
     (same 'right name (answer p (kind i) c) (answer right i) (kind i) c))
   places))

;; The compiler has shorter code for what comes from a vector.
(define-syntax-rule (unary op ...)
  (begin (one 'op op (lambda (i) (op (vector-ref kinds i)))) ...))
(define-syntax-rule (constants op c ...)
  (begin (constant 'op op 'c (lambda (i) (op 'c (vector-ref kinds i)))
                   (lambda (i) (op (vector-ref kinds i) 'c)))
         ...))
(define-syntax-rule (binary op ...)
  (begin
    (begin
      (two 'op op
           (lambda (i j) (op (vector-ref kinds i) (vector-ref kinds j))))
      (constants op 0 1 -1 61 62 1152921504606846975 2305843009213693952
                 1/2 2.5 #f))
    ...))

(unary exact->inexact inexact->exact abs 1+ 1- - lognot sqrt floor truncate
       number? real? rational? integer? exact-integer? exact? inexact? nan? inf?
       zero? positive? negative? even? odd? integer-length logcount
       car cdr vector-length string-length char->integer not null? list?)
(binary + - * / quotient remainder modulo logand logior logxor logtest
        logbit? = < <= eqv? equal? max min cons)
(write (list 'differ differ))
(newline)
