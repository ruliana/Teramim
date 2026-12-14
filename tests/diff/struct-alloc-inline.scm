;; Record allocation in hot code (the JIT allocates plain records inline):
;; plain records, records with many fields, applicable structs, a vtable
;; with unboxed fields, and an argument that is not a vtable.
(use-modules (srfi srfi-9) (ice-9 format))

(define-record-type <node> (make-node left right) node? (left node-left set-node-left!) (right node-right))
(define-record-type <wide> (make-wide a b c d e f g h) wide? (a wide-a) (b wide-b) (c wide-c) (d wide-d) (e wide-e) (f wide-f) (g wide-g) (h wide-h))
(define-record-type <none> (make-none) none?)

(define (tree n) (if (= n 0) (make-node #f #f) (make-node (tree (- n 1)) (tree (- n 1)))))
(define (count t) (if (node-left t) (+ 1 (count (node-left t)) (count (node-right t))) 1))

(define (loop n acc)
  (if (= n 0)
      acc
      (let ((w (make-wide n 2 3 4 5 6 7 (* 2 n))) (z (make-none)))
        (loop (- n 1) (+ acc (wide-a w) (wide-h w) (if (none? z) 1 0))))))

(display (count (tree 14))) (newline)
(display (loop 30000 0)) (newline)
(let ((n (make-node 1 2)))
  (set-node-left! n 'x)
  (write (list (node? n) (node-left n) (node-right n) (wide? n) n)) (newline))

;; Applicable struct: the instances carry the applicable flag.
(define <app> (make-struct/no-tail <applicable-struct-vtable> 'pwpw))
(define (make-app n) (let ((s (allocate-struct <app> 2))) (struct-set! s 0 (lambda (x) (+ x n))) s))
(define (apps n acc) (if (= n 0) acc (apps (- n 1) (+ acc ((make-app n) 1)))))
(display (apps 30000 0)) (newline)

;; Fresh fields are #f.
(define <two> (make-vtable "pwpw"))
(define (fresh n acc) (if (= n 0) acc (fresh (- n 1) (let ((s (allocate-struct <two> 2))) (if (or (struct-ref s 0) (struct-ref s 1)) (+ acc 1) acc)))))
(display (fresh 30000 0)) (newline)

;; Not a vtable.
(define (bad v n) (if (= n 0) (allocate-struct v 2) (begin (allocate-struct <two> 2) (bad v (- n 1)))))
(for-each
 (lambda (v)
   (write (catch #t (lambda () (bad v 30000) 'no-error) (lambda (key . args) key)))
   (newline))
 (list 5 "str" (allocate-struct <two> 2) (make-node 1 2)))
