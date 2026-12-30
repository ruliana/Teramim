;; `append` and `list-copy` refuse a circular list, however its circle lies.
;; Guile does not come back from them.
(define (circle n)
  (let ((l (iota n)))
    (set-cdr! (last-pair l) l)
    l))
(define (refused thunk) (catch #t thunk (lambda (key . _) key)))
(for-each
 (lambda (l)
   (write (list (refused (lambda () (append l '(1)))) (refused (lambda () (append '(1) l '())))
                (refused (lambda () (list-copy l)))))
   (newline))
 (list (circle 1) (circle 2) (circle 3) (cons 1 (circle 1)) (cons* 1 2 (circle 3)) (cons* 1 2 3 (circle 2))))
