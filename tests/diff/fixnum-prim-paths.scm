;; Numeric primitives called as procedures, on the fixnum short paths
;; (even?/odd? inline in native code, fixnum-only paths in +, -, *, abs,
;; max, min) and on the values just outside them: fixnum range limits,
;; bignums, flonums, fractions, and wrong types.
(define (try thunk)
  (catch #t thunk (lambda (key . args) (list 'error key))))

;; Hot loops so the calls are compiled; the callee is a constant
;; primitive at each call site.
(define (count-even xs)
  (let lp ((xs xs) (n 0)) (if (null? xs) n (lp (cdr xs) (if (even? (car xs)) (+ n 1) n)))))
(define (count-odd xs)
  (let lp ((xs xs) (n 0)) (if (null? xs) n (lp (cdr xs) (if (odd? (car xs)) (+ n 1) n)))))
(define (sum-abs xs)
  (let lp ((xs xs) (s 0)) (if (null? xs) s (lp (cdr xs) (+ s (abs (car xs)))))))
(define (biggest xs)
  (let lp ((xs xs) (m (car xs))) (if (null? xs) m (lp (cdr xs) (max m (car xs))))))
(define (smallest xs)
  (let lp ((xs xs) (m (car xs))) (if (null? xs) m (lp (cdr xs) (min m (car xs))))))

(define fix-max (- (expt 2 61) 1))
(define fix-min (- (expt 2 61)))
(define ints (append (iota 5000 -2500) (list fix-max fix-min (+ fix-max 1) (- fix-min 1))))

(write (list (count-even ints) (count-odd ints) (sum-abs ints) (biggest ints) (smallest ints)))
(newline)
(write (map (lambda (x) (list (even? x) (odd? x) (abs x)))
            (list 0 -1 fix-max fix-min (+ fix-max 1) (- fix-min 1) (expt 10 30) 4.0 -3.0)))
(newline)
;; Results that leave the fixnum range, through first-class + - *.
(define (fold2 f a b) (f a b))
(write (map (lambda (f) (list (fold2 f fix-max 1) (fold2 f fix-min -1) (fold2 f fix-max fix-max)
                              (fold2 f 7 3) (fold2 f 1/2 3) (fold2 f 2.5 2)))
            (list + - *)))
(newline)
(write (list (apply + (iota 100)) (apply * (iota 20 1)) (apply - 1 2 (list 3))
             (apply max (iota 10)) (apply min 5 3 (list 9)) (max 1 2.0) (min 1 2.0)
             (max fix-min fix-max) (min 3 3)))
(newline)
;; Wrong types still raise, with the argument's position.
(write (list (try (lambda () (even? 'a))) (try (lambda () (odd? 1.5)))
             (try (lambda () (abs "x"))) (try (lambda () (max 1 'b)))
             (try (lambda () (+ 1 'c))) (try (lambda () (apply + 1 2 '(d))))))
(newline)
(write (let lp ((i 0) (r '())) (if (= i 3000) r (lp (+ i 1) (try (lambda () (count-even '(1 x 2))))))))
(newline)
