;; A library may look up, in the program's module, a name the program
;; hands it as data, or evaluate code that holds one (a parser
;; generator's actions). This file names no procedure that looks a name
;; up, so -O3 could take its private definitions out of the module; it
;; must leave those that a constant names.
(define-module (test quoted-names))

(define rate 3)
(define limit 100)
(define (scaled x) (* rate x))
(define (unnamed x) (+ x 1))

;; What a macro names goes with the macro: an accessor is one.
(use-modules (srfi srfi-9))
(define-record-type <point> (make-point x y) point? (x point-x) (y point-y))
(define (twice x) (* 2 x))
(define-syntax-rule (doubled x) (twice x))

(define-syntax-rule (action expression) 'expression)
(define (show x) (write x) (newline))

(show (local-ref '(rate)))
(show ((local-ref (list (action scaled))) 14))
(show (local-ref (vector-ref #(1 (limit)) 1)))
(show (unnamed 1))
;; "eval", found as a library finds it: named here, nothing would be sealed.
(define (found name) (local-ref (list (string->symbol name))))
(define (perform code) ((found "eval") code ((found "current-module"))))
(show (perform (action (doubled (point-x (make-point 21 1))))))
