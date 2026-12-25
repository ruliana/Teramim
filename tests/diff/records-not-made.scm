;; A record that only its accessors see is not allocated: the compiler
;; folds them onto the constructor (docs/architecture.md, "Records that
;; are not made").  The type tests around it stay out of the loop's way.
(use-modules (srfi srfi-9) (rnrs bytevectors))
(define-record-type <point> (make-point x y) point? (x point-x) (y point-y))

;; Points side by side in a bytevector, read and written as records.
(define (point-at v i)
  (make-point (bytevector-ieee-double-native-ref v (* 16 i))
              (bytevector-ieee-double-native-ref v (+ 8 (* 16 i)))))
(define (set-point-at! v i p)
  (unless (point? p) (throw 'wrong-type-arg 'set-point-at! "not a point: ~S" (list p) #f))
  (bytevector-ieee-double-native-set! v (* 16 i) (point-x p))
  (bytevector-ieee-double-native-set! v (+ 8 (* 16 i)) (point-y p)))

(define n 100000)
(define many (make-bytevector (* 16 n) 0))
(define (shift! v d)
  (let loop ((i 0))
    (when (< i n)
      (let ((p (point-at v i)))
        (set-point-at! v i (make-point (+ d (point-x p)) (- (point-y p) d)))
        (loop (+ i 1))))))
(define (sum v)
  (let loop ((i 0) (s 0.0))
    (if (< i n) (loop (+ i 1) (+ s (point-x (point-at v i)))) s)))
(define (points v)
  (let loop ((i 0) (l '())) (if (< i n) (loop (+ i 1) (cons (point-at v i) l)) l)))

(define (allocated thunk)
  (let ((before (assq-ref (gc-stats) 'heap-total-allocated)))
    (thunk)
    (- (assq-ref (gc-stats) 'heap-total-allocated) before)))
(define (show x) (write x) (newline))
(show (< (allocated (lambda () (shift! many 0.5))) n))
(show (< (allocated (lambda () (sum many))) n))
(show (sum many))
(show (> (allocated (lambda () (points many))) (* 10 n)))
(show (point-y (car (points many))))
