;; sort, stable-sort, sort! and the rest: lengths around the powers of
;; two, stability, what the argument holds afterwards, and a `less' that
;; leaves, returns twice or sorts itself.
(use-modules (ice-9 control) (srfi srfi-1))

(define (numbers n) (map (lambda (i) (modulo (* i 7919) 101)) (iota n)))
(define (up? l) (or (null? l) (null? (cdr l)) (and (<= (car l) (cadr l)) (up? (cdr l)))))
(define (right? before after)
  (and (= (length before) (length after)) (up? after)
       (every (lambda (x) (= (count (lambda (y) (= x y)) before) (count (lambda (y) (= x y)) after)))
              (iota 101))))
(write (every (lambda (n)
                (let* ((l (numbers n)) (v (list->vector l)) (w (vector-copy v)))
                  (sort! w <)
                  (and (right? l (sort l <))
                       (right? l (vector->list (sort v <)))
                       (right? l (vector->list w))
                       (right? l (sort-list l <))
                       (equal? l (numbers n))
                       (equal? v (list->vector l)))))
              '(0 1 2 3 4 5 7 8 9 15 16 17 31 33 63 64 65 100 257)))
(newline)

;; Equal items keep their order.
(define pairs (map (lambda (i) (cons (modulo (* i 7) 5) i)) (iota 40)))
(define (by-car a b) (< (car a) (car b)))
(define (in-order? l)
  (every (lambda (a b) (or (< (car a) (car b)) (and (= (car a) (car b)) (< (cdr a) (cdr b)))))
         l (cdr l)))
(write (list (in-order? (stable-sort pairs by-car))
             (in-order? (vector->list (stable-sort (list->vector pairs) by-car)))
             (let ((v (list->vector pairs))) (stable-sort! v by-car) (in-order? (vector->list v)))))
(newline)

;; The rest of a vector stays.
(let ((v (vector 9 8 7 6 5 4 3 2 1 0)))
  (restricted-vector-sort! v < 2 7)
  (write v) (newline))
;; (Guile gets one whose first index is not 0 wrong: G63.)
(let ((a (make-array 0 5)))
  (for-each (lambda (i x) (array-set! a x i)) (iota 5) '(3 1 2 5 4))
  (write (sort a <)) (sort! a <) (write a) (newline))

;; `less' leaves in the middle: nothing is lost from the argument.
(let ((v (list->vector (numbers 50))) (n 0))
  (let/ec out (sort! v (lambda (a b) (set! n (+ n 1)) (if (= n 60) (out #f)) (< a b))))
  (write (= (apply + (numbers 50)) (apply + (vector->list v)))) (newline))

;; `less' sorts.
(write (sort '((3 1 2) (1 3 2) (2 1 3 0)) (lambda (a b) (< (car (sort a <)) (car (sort b <))))))
(newline)
(define (try thunk) (catch #t thunk (lambda (key . args) (write key) (newline))))
(try (lambda () (sort '(1 a 2) <)))
(try (lambda () (sort 5 <)))
(try (lambda () (sort '(2 1) 5)))
