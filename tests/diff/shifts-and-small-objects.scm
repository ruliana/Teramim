;; Operations that native code does itself while the numbers are fixnums
;; and the objects small, on both sides of each limit: shifts to the left
;; (by a constant and by a variable), raw words from fixnums, vectors and
;; records of a fixed length.  Each loop runs often enough to be compiled.
(use-modules (srfi srfi-9) (rnrs bytevectors))

(define (repeat n thunk)
  (let lp ((i 1) (r (thunk)))
    (if (= i n) r (lp (+ i 1) (thunk)))))
(define-syntax-rule (show e)
  (begin (write (repeat 3000 (lambda () e))) (newline)))
(define-syntax-rule (caught e)
  (catch #t (lambda () e) (lambda (key . rest) key)))

(define numbers
  (list 0 1 -1 2 3 -3 31 (- (expt 2 60) 1) (expt 2 60) (- (expt 2 60))
        (- (expt 2 61) 1) (- (expt 2 61)) (expt 2 61) (- -1 (expt 2 61))
        (- (expt 2 62) 1) (expt 2 64) (- (expt 2 70))))

;; A variable distance, at both ends of a word.
(define (left n by) (ash n by))
(define (right n by) (ash n (- by)))
(for-each
 (lambda (n)
   (show (map (lambda (by) (left n by)) '(0 1 2 3 59 60 61 62 63 64 65 130)))
   (show (map (lambda (by) (right n by)) '(0 1 2 59 60 61 62 63 64 130))))
 numbers)

;; Constant distances.
(for-each
 (lambda (n)
   (show (list (ash n 1) (ash n 5) (ash n 32) (ash n 58) (ash n 59) (ash n 60)
               (ash n 61) (ash n 62) (ash n 64))))
 numbers)
(show (map (lambda (n) (caught (ash n 3))) '(1.5 a "s" #f)))
(show (map (lambda (by) (caught (left 1 by))) '(1.5 a #f)))

;; A set of small numbers as bits.
(define (bits l) (let lp ((l l) (s 0)) (if (null? l) s (lp (cdr l) (logior s (ash 1 (car l)))))))
(show (bits '(0 3 31 32 60)))
(show (bits '(0 61 62 63 64)))
(show (logand (lognot (ash 1 5)) (bits '(4 5 6))))

;; Words cut from any integer.
(define word (make-bytevector 8 0))
(define (cut n)
  (bytevector-u64-native-set! word 0 (logand n #xffffffffffffffff))
  (bytevector-u64-native-ref word 0))
(for-each (lambda (n) (show (cut n))) numbers)

;; Vectors: a new object each time, whatever fills it.
(define (v0 x) (make-vector 0 x))
(define (v3 x) (make-vector 3 x))
(define (v9 x) (let ((v (make-vector 9 #f))) (vector-set! v 8 x) v))
(define (v32 x) (make-vector 32 x))
(define (v33 x) (make-vector 33 x))
(show (map (lambda (f) (f 'a)) (list v0 v3 v9 v32 v33)))
(show (map (lambda (f) (f 1.5)) (list v3 v9)))
(show (let ((a (v3 (list 1))) (b (v3 (list 1))))
        (vector-set! a 0 2)
        (list a b (eq? a b) (eq? (vector-ref b 0) (vector-ref b 2)))))

;; Records, and structs with other kinds of vtable.
(define-record-type point (make-point x y) point? (x point-x set-point-x!) (y point-y))
(define-record-type empty (make-empty) empty?)
(define-record-type wide (make-wide a b c d e f g h i j) wide? (a wide-a) (b wide-b) (c wide-c)
  (d wide-d) (e wide-e) (f wide-f) (g wide-g) (h wide-h) (i wide-i) (j wide-j))
(show (let ((p (make-point 1 'b)) (q (make-point 1 'b)))
        (set-point-x! p 5)
        (list (point-x p) (point-y p) (point-x q) (eq? p q) (empty? (make-empty)) (point? (make-empty)))))
(show (let ((w (make-wide 1 2 3 4 5 6 7 8 9 10))) (list (wide-a w) (wide-e w) (wide-j w))))
(define raw (make-vtable "pwuwpw"))
(show (let ((s (make-struct/no-tail raw 'a 7 'c)))
        (list (struct-ref s 0) (struct-ref/unboxed s 1) (struct-ref s 2))))
(define applicable (make-struct/no-tail <applicable-struct-vtable> 'pwpw))
(show (let ((s (make-struct/no-tail applicable (lambda (x) (* x 2)) 'data)))
        (list (s 21) (procedure? s) (struct-ref s 1))))
(show (caught (make-struct/no-tail 'vtable 1)))
(show (caught (make-struct/no-tail (make-struct/no-tail raw 'a 7 'c) 1)))

;; What a list of new objects holds after collections.
(define kept
  (let lp ((i 0) (l '()))
    (if (= i 60000) l (lp (+ i 1) (cons (make-point (make-vector 3 i) (ash i 40)) l)))))
(write (let lp ((l kept) (i 59999))
         (cond ((null? l) (list 'kept i))
               ((and (equal? (point-x (car l)) (vector i i i)) (= (point-y (car l)) (* i (expt 2 40))))
                (lp (cdr l) (- i 1)))
               (else (list 'wrong i (car l))))))
(newline)
