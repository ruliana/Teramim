;; Quoted lists are mutable; one occurrence is one object every time it
;; is evaluated; a list is not the tail of another literal (srfi-1's
;; linear-update procedures rely on it).
(define (f) '(1 2 3))
(define (g) '(1 2 3))
(write (eq? (f) (f))) (newline)
(write (eq? (f) (g))) (newline)
(set-car! (f) 'x)
(write (f)) (newline)
(write (g)) (newline)
(define (s) "abc")
(define (t) "abc")
(write (eq? (s) (s))) (newline)
(write (eq? (s) (t))) (newline)
;; A tail is not shared with another literal that ends the same way.
(define a '(1 2 3))
(define b '(0 1 2 3))
(write (eq? a (cdr b))) (newline)
(set-cdr! (cdr b) '())
(write (list a b)) (newline)
;; Linear-update procedures may reuse the pairs of a quoted list.
(use-modules (srfi srfi-1))
(define l (list-copy '(1 2 3 4)))
(write (reverse! l)) (newline)
(write (append-reverse! (list 1 2) '(3))) (newline)
(write (delete! 2 (list 1 2 3))) (newline)
