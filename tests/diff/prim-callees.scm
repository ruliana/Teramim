;; Primitives reached as values (the callee is only known at run time),
;; hot enough to be called from native code, and the comparison
;; primitives that no longer build intermediate lists.
(use-modules (srfi srfi-1))

(define (try thunk)
  (catch #t thunk (lambda (key . args) (list 'error key))))

(define (call2 f a b) (f a b))
(define (call1 f a) (f a))
(define (calln f . args) (apply f args))

(define fs2 (list < > <= >= = + - * eq? eqv? equal? cons string=? string<? char<? max))
(define (round-robin n a b)
  (let lp ((i 0) (l fs2) (acc '()))
    (cond ((= i n) acc)
          ((null? l) (lp i fs2 '()))
          (else (lp (+ i 1) (cdr l) (cons (try (lambda () (call2 (car l) a b))) acc))))))

(write (round-robin 4000 1 2)) (newline)
(write (round-robin 4000 2.5 1)) (newline)
(write (round-robin 4000 "a" "b")) (newline)
(write (round-robin 4000 #\a #\b)) (newline)
(write (round-robin 4000 (expt 10 30) 1/3)) (newline)

;; Wrong counts and control primitives through the same call site.
(define (hot f x)
  (let lp ((i 0) (r #f)) (if (= i 3000) r (lp (+ i 1) (call1 f x)))))
(write (list (hot car '(1 2)) (hot length '(1 2 3)) (hot values 7) (hot list 8)
             (try (lambda () (hot cons 1))) (try (lambda () (hot car 5)))
             (hot (lambda (k) (call-with-current-continuation (lambda (c) (c k)))) 9)
             (try (lambda () (hot 5 5)))
             (call-with-values (lambda () (call1 values 1)) list)
             (calln + 1 2 3) (calln apply + '(1 2))))
(newline)

(write (list (sort (list 3 1 2 5 4) <) (sort (list 2.5 1 3/2) >) (sort (list "b" "a" "c") string<?)
             (map car '((1 . 2) (3 . 4))) (assoc "k2" '(("k1" . 1) ("k2" . 2))) (assoc 2.0 '((1 . a) (2 . b)) =)
             (alist-delete 'b '((a . 1) (b . 2) (c . 3)) eq?) (fold + 0 (iota 100)) (reduce max 0 '(3 9 2))))
(newline)

;; Comparison chains: every argument is checked, in order.
(write (list (< 1 2 3) (< 1 3 2) (< 3 1 2) (<) (< 1) (<= 1 1 2.0) (> 3 2.5 1/2) (>= (expt 2 70) (expt 2 70) 1)
             (< 1 +nan.0) (< +nan.0 1) (= 1 1.0 1) (< -0.0 0) (< 1 +inf.0) (> (expt 10 400) 1e308)
             (try (lambda () (< 1 'a))) (try (lambda () (< 2 1 'a))) (try (lambda () (< 'a))) (try (lambda () (< 1 2+i)))
             (try (lambda () (> 3 2 "1")))))
(newline)
(write (list (char<? #\a #\b #\c) (char<? #\a #\c #\b) (char=? #\a) (char-ci=? #\a #\A #\a) (char>? #\λ #\a)
             (try (lambda () (char<? #\b #\a 1))) (try (lambda () (char=? 1)))
             (string=? "abc" "abc" "abc") (string=? "abc" "abd") (string<? "ab" "abc" "b") (string<? "b" "ab")
             (string-ci=? "Straße" "STRASSE") (string-ci<? "a" "B") (string>? "λ" "z") (string=? "" "")
             (try (lambda () (string=? "a" 'a))) (try (lambda () (string<? "b" "a" 1)))
             (equal? "héllo" (string-copy "héllo")) (equal? "abc" "abd") (equal? "abc" "abcd") (equal? '("a" #("b")) (list "a" (vector "b")))))
(newline)
(write (list (list-head '(1 2 3 4) 2) (list-head '(1 2) 0) (list-head '(1 2 . 3) 2)
             (try (lambda () (list-head '(1 2) 3))) (try (lambda () (list-head '(1 2 . 3) 3))) (try (lambda () (list-head '(1) -1)))
             (let ((l (list 1 2 3))) (eq? (list-head l 3) l))
             (symbol->string 'abc) (symbol->string 'λx) (string-length (symbol->string (string->symbol "")))
             (try (lambda () (string-set! (symbol->string 'abc) 0 #\x)))))
(newline)
