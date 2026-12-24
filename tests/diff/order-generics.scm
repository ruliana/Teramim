;; `<`, `>`, `<=` and `>=` of instances. The compiler turns the last
;; three into `<` and `<=`, so compiled Guile asks the methods of `<`
;; alone (docs/guile-bugs.md, G56): here each operator finds its own
;; methods, then those of the operator it is a form of.
(use-modules (oop goops))

(define-class <version> () (n #:init-keyword #:n #:getter num))
(define-class <only-more> (<version>))
(define-class <only-less> (<version>))
(define-class <all> (<version>))
(define asked '())
(define (key x) (if (number? x) x (num x)))

(define-syntax-rule (define-order name class)
  (begin
    (add-method! name (method ((x class) (y <top>)) (set! asked (cons 'name asked)) (name (num x) (key y))))
    (add-method! name (method ((x <number>) (y class)) (set! asked (cons 'name asked)) (name x (num y))))))

(define-syntax-rule (try e ...)
  (begin
    (begin
      (set! asked '())
      (let ((r (catch #t (lambda () (list e (if e 'yes 'no))) (lambda (key . _) key))))
        (write (list 'e r asked)) (newline)))
    ...))
(define-syntax-rule (tries make-one)
  (let ((a (make-one 1)) (b (make-one 2)) (n (string->number "1")))
    (try (< a b) (> a b) (<= a b) (>= a b) (< a a) (> a a) (<= a a) (>= a a)
         (< 1 a) (> 1 a) (<= 1 a) (>= 1 a) (< a 1) (> a 1) (<= a 1) (>= a 1)
         (< n b) (> n b) (<= n b) (>= n b) (< b n) (> b n) (<= b n) (>= b n))
    (let ((l (list < > <= >=)))
      (try (map (lambda (f) (f a b)) (list-head l 1))))
    (let lp ((i 0) (r '()))
      (if (< i 3000)
          (lp (+ i 1) (list (< a b) (> b 1) (<= 2 a) (>= a b)))
          (begin (write r) (newline))))))

(define-order > <only-more>)
(define (more n) (make <only-more> #:n n))
(let ((a (more 1)) (b (more 2)))
  (try (< a b) (> a b) (<= a b) (>= a b) (< 1 a) (> 2 a) (<= 1 a) (>= 1 b)))
(define-order < <only-less>)
(tries (lambda (n) (make <only-less> #:n n)))
(define-order < <all>)
(define-order > <all>)
(define-order <= <all>)
(define-order >= <all>)
(tries (lambda (n) (make <all> #:n n)))
(try (< (make <version> #:n 1) 1) (<= (make <version> #:n 1) 1) (< 'a 1) (>= 1 'a))
