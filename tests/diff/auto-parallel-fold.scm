;; A fold whose calls do not look at the accumulator runs them on several
;; cores by itself (docs/architecture.md 10.6): same results, same errors,
;; in the same order as in Guile.
(use-modules (srfi srfi-1))

(define (work x)
  (let loop ((i 0) (a x)) (if (< i 400) (loop (+ i 1) (modulo (+ (* a 31) i) 1009)) a)))
(define l (iota 1000))
(define-syntax-rule (show e) (begin (write e) (newline)))
(define-syntax-rule (try e)
  (show (catch #t (lambda () e)
          (lambda (key who message args . _)
            (let ((s (apply format #f message args)))
              (list key who (substring s 0 (min 80 (string-length s)))))))))

(show (fold (lambda (x acc) (+ (work x) acc)) 0 l))
;; The order shows in the last digits.
(show (fold (lambda (x acc) (+ (/ 1.0 (+ 1 (work x))) acc)) 0.0 l))
(show (list-head (fold (lambda (x acc) (cons (list x (work x)) acc)) '() l) 5))
;; Parts of the body: tests, bindings, several calls.
(show (fold (lambda (x acc) (if (even? x) (+ acc (work x)) acc)) 0 l))
(show (fold (lambda (x acc) (if (even? (work x)) (+ acc (work (+ x 1))) (- acc 1))) 0 l))
(show (fold (lambda (x acc) (if (odd? acc) (+ acc (work x)) (+ acc 1))) 0 l))
(show (fold (lambda (x acc)
              (let* ((y (work x)) (z (+ y 1)) (w (+ acc z)) (v (work z)))
                (if (> v 500) (- w v) (+ w (* 2 z)))))
            0 l))
(show (fold (lambda (x acc)
              (let ((a (work x)) (b (+ acc 1)) (c x) (d (work (+ x 5))))
                (list-ref (list a b c d (+ a b c d)) (modulo x 5))))
            0 l))
(show (fold (lambda (x acc) (max (let loop ((i 0) (m 0)) (if (< i 3) (loop (+ i 1) (max m (work i))) m)) (work x) acc))
            0 l))
(show (fold (lambda (x acc) (append (if (= 0 (modulo x 100)) (map work (list x 2)) '()) acc)) '() l))
(show (fold (lambda (x acc) ((if (even? (work x)) + -) acc x)) 0 l))
(show (fold (lambda (x acc) (call-with-values (lambda () (values (work x) acc)) +)) 0 l))
(show (fold (lambda (x acc) (acc x)) (lambda (x) (lambda (y) (work (+ x y)))) '(1 2)))

;; Errors: the first one in the order of the list.
(define (bad n) (lambda (x) (if (= x n) (car x) (work x))))
(define bad700 (bad 700))
(try (fold (lambda (x acc) (+ (bad700 x) acc)) 0 l))
(try (fold (lambda (x acc) (if (= x 650) (vector-ref #(1) x) (+ (bad700 x) acc))) 0 l))
(try (fold (lambda (x acc) (+ (bad700 x) (if (> acc 50000) (string-length acc) acc))) 0 l))
(try (fold (lambda (x acc) (+ (work x) acc)) 0 (append l 'end)))
(try (fold (lambda (x acc) (+ (work x) acc)) 0 5))
(show (with-exception-handler
       (lambda (e) 1000000)
       (lambda ()
         (fold (lambda (x acc) (+ (if (= x 700) (raise-exception 'more #:continuable? #t) (work x)) acc))
               0 l))
       #:unwind? #f))
;; An element that takes for ever comes after the one that raises.
(define (slow x) (if (> x 900) (slow (+ x 1)) (work x)))
(try (fold (lambda (x acc) (if (= x 800) (car acc) (+ (slow x) acc))) 0 l))

;; Effects stay in order.
(define seen '())
(show (fold (lambda (x acc) (set! seen (cons x seen)) (+ (work x) acc)) 0 l))
(show (equal? seen (reverse l)))
(define table (make-hash-table))
(show (fold (lambda (x acc) (hash-set! table x (+ acc 1)) (+ (work (hash-ref table (- x 1) 0)) acc)) 0 l))
;; The accumulator is state.
(show (vector-ref (fold (lambda (x acc) (vector-set! acc 0 (+ (vector-ref acc 0) (work x))) acc)
                        (make-vector 1 0) l) 0))

;; Another `fold' by that name.
(let ((fold (lambda (f init l) (f (car l) init))))
  (show (fold (lambda (x acc) (+ (work x) acc)) 0 l)))
(define-module (other) #:export (total))
(define (fold f init l) (list 'mine (f (car l) init)))
(define (work x) (+ x 1))
(define (total l) (fold (lambda (x acc) (+ (work x) acc)) 0 l))
(define-module (guile-user) #:use-module (other))
(write (total '(1 2))) (newline)
;; Several lists.
(write (fold (lambda (x y acc) (+ (work x) y acc)) 0 l l)) (newline)
