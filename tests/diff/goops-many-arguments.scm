;;; A generic function takes any number of arguments, and `make' is one: ten
;;; keywords with their values and the class are twenty-one.
(use-modules (oop goops))

(define-class <chunk> ()
  (a #:init-keyword #:a #:getter chunk-a)
  (b #:init-keyword #:b #:getter chunk-b))

(define (chunk n)
  (make <chunk> #:a n #:b 2 #:c 3 #:d 4 #:e 5 #:f 6 #:g 7 #:h 8 #:i 9 #:j 10 #:k 11))
(write (map (lambda (n) (chunk-a (chunk n))) '(1 2 3)))
(newline)

(define-method (count . args) (length args))
(define-method (count (first <integer>) . args) (list first (length args)))
(define-method (count (first <string>) . args) (next-method))
(for-each
 (lambda (n)
   (write (list (apply count (iota n)) (apply count "x" (iota n)) (apply count 'x (iota n))
                (apply count (iota n))))
   (newline))
 '(1 2 19 20 21 22 40 300))

;; Specialized on more than twenty arguments, and called with such and
;; others, often enough to be compiled.
(define-method (all (a <integer>) (b <integer>) (c <integer>) (d <integer>) (e <integer>)
                    (f <integer>) (g <integer>) (h <integer>) (i <integer>) (j <integer>)
                    (k <integer>) (l <integer>) (m <integer>) (n <integer>) (o <integer>)
                    (p <integer>) (q <integer>) (r <integer>) (s <integer>) (t <integer>)
                    (u <integer>) (v <integer>))
  (+ a v))
(define-method (all . args) 'others)
(define (sum n last)
  (let lp ((i 0) (acc '()))
    (if (= i n)
        acc
        (lp (1+ i) (list (all 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 last)
                         (all 1 2 3))))))
(write (list (sum 2000 22) (sum 2000 "22") (sum 2000 23)))
(newline)
