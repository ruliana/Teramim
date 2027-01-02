;; `initialize` on a class that exists sets its number of fields to 0 and
;; then fails. What is made from <class> after that has no fields, so it is
;; no class, and nothing may look for its layout. (Guile 3.0.12 ends with a
;; segmentation fault: G73. Hence a recording.)
(use-modules (oop goops))

(define (try name thunk)
  (format #t "~a: ~s\n" name
          (catch #t thunk (lambda (key . _) key))))

(define-class <moved> (<object>) (a #:init-value 1) #:metaclass <redefinable-class>)
(define old (make <moved>))

(try "initialize" (lambda () (initialize <class> '())))
(try "initialize, class of an instance" (lambda () (initialize <moved> '()) 'done))
;; What was in the memory of the new objects.
(do ((i 0 (+ i 1))) ((= i 2000)) (make-string 3000 #\space))
(gc)
(try "make" (lambda ()
              (do ((i 0 (+ i 1))) ((= i 20000) 'made)
                (make-struct/no-tail <class>))))
(define empty (make-struct/no-tail <class>))
(try "a vtable?" (lambda () (struct-vtable? empty)))
(try "its name" (lambda () (struct-vtable-name empty)))
(try "its instance" (lambda () (make-struct/no-tail empty)))
(try "its layout" (lambda () (struct-ref empty 0)))
(try "%init-layout!" (lambda () ((@@ (oop goops) %init-layout!) empty "pw")))
(try "class-of" (lambda () (eq? (class-of empty) <class>)))
(try "print" (lambda () (string? (object->string empty))))
(try "an instance without slots" (lambda () (eq? (class-of (make-struct/no-tail <moved>)) <moved>)))
(try "an older instance" (lambda () (eq? (class-of old) <moved>)))
