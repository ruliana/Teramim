;; Every primitive that the compiler knows by name, used as a value: the
;; procedure that its module exports.
(use-modules (language tree-il primitives) (system base compile))
(define names
  (map (lambda (x) (if (pair? x) (car x) x))
       (@@ (language tree-il primitives) *interesting-primitive-names*)))
(define (as-value name)
  (let ((module (primitive-module name)))
    (compile `(list ,name) #:env (let ((user (make-fresh-user-module)))
                                       (module-use! user (resolve-interface module))
                                       user))))
(for-each
 (lambda (name)
   (catch #t
     (lambda ()
       (let ((variable (module-variable (resolve-module (primitive-module name)) name)))
         (unless (and variable (procedure? (car (as-value name))))
           (write name) (newline))))
     (lambda (key . args) (write (cons* name key args)) (newline))))
 names)
(write (> (length names) 200))
(newline)
;; (rnrs arithmetic fixnums) and flonums use theirs so.
(use-modules (rnrs arithmetic fixnums) (rnrs arithmetic flonums))
(write (list (fxmax 1 2 3 4) (fxand 7 6 5 4) (fl=? 1.0 1.0 1.0 1.0) (fl+ 1.0 2.0 3.0 4.0)
             (map fixnum? (list 1 (ash 1 70) 1.0 'a)) (map flonum? (list 1 1.0 +nan.0 'a 1+2i))))
(newline)
