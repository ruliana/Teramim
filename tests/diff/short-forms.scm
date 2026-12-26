;; Primitives called through a variable, on values of every kind.  Many have
;; a short form that runs instead (rvm/src/jit/stencil/mod.rs, `fast_prim'):
;; it must answer as the primitive does, or leave the call to it.
(define kinds
  (list #f #t '() #nil (if #f #f) #\a
        0 -7 most-positive-fixnum most-negative-fixnum (expt 10 30)
        0.0 -2.5 +nan.0 1/2 1+2i
        'a "a" (vector) car
        '(a b) '(b . a) '(b a . c) (cons 'b (cons 'a #nil))
        '((b . 2) a) '((b . 2) . c) (cons '(b . 2) #nil)))
;; `!' for a wrong type, the key of another error: the messages are the
;; business of other tests.
(define (answer p . args)
  (catch #t
    (lambda () (apply p args))
    (lambda (key . rest) (if (eq? key 'wrong-type-arg) '! (list '! key)))))
(define (show name . results)
  (write (cons name results))
  (newline))
(for-each
 (lambda (p)
   (apply show (procedure-name p) (map (lambda (a) (answer p a)) kinds)))
 (list char-whitespace? char-alphabetic? char-numeric? even? odd? number?
       complex? real? rational? integer? exact-integer? exact? eof-object?
       zero? positive? negative? 1+ 1- abs not null? pair? list?))
(for-each
 (lambda (p)
   (for-each
    (lambda (a)
      (apply show (procedure-name p) (map (lambda (b) (answer p a b)) kinds)))
    kinds))
 (list char=? char<? char>? char<=? char>=? assq assv assoc memq memv member
       eq? eqv? equal? + - * < > <= >= = max min quotient remainder modulo))

;; A circular list has no end to find: an error, unless the element is there.
(define circle (list 'a 'b 'c))
(set-cdr! (cddr circle) circle)
(define one (list 'a))
(set-cdr! one one)
(for-each
 (lambda (p)
   (show (procedure-name p)
         (answer p 'z circle) (answer p 'z one)
         (let ((found (answer p 'b circle)))
           (or (eq? found (cdr circle)) found))))
 (list memq memv member))
