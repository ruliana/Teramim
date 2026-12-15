;; Number corner cases (M8): signed zeros, NaNs, complex arithmetic and
;; functions, expt, sqrt of ratios, division by zero, string->number.
;; Expected output is the evaluator's (guile --no-auto-compile): compiled
;; Guile differs on (/ 1.0 0), docs/guile-bugs.md G16.
(define (id x) x)
(define (z) (string->number "0"))
(define-syntax t (syntax-rules () ((_ e) (begin (write 'e) (display " => ") (write (catch #t (lambda () e) (lambda (k . a) (list 'ERR k)))) (newline)))))
(t (* +inf.0 0)) (t (* 0 +inf.0)) (t (* +inf.0 0.0)) (t (* +inf.0 1/2)) (t (* -inf.0 (expt 10 30))) (t (* +inf.0 1+2i)) (t (* 0 +nan.0)) (t (* +nan.0 0)) (t (* +nan.0 1/2)) (t (* +nan.0 (expt 10 30)))
(t (* 0 -0.0)) (t (* -0.0 0)) (t (* -1 0.0)) (t (* 0.0 -1/2)) (t (* -0.0 (expt 10 30)))
(t (min 0.0 -0.0)) (t (min -0.0 0.0)) (t (min 0 -0.0)) (t (min -0.0 0)) (t (max 0.0 -0.0)) (t (max -0.0 0)) (t (max 0 -0.0)) (t (min 0.0 0)) (t (min 0 0.0))
(t (/ 0.0 0)) (t (/ 1.0 0)) (t (/ 0 0.0)) (t (/ 1 0.0)) (t (/ 1+2i)) (t (/ 1.0+2.0i)) (t (/ 3+4i)) (t (/ 0+1i))
(t (tan 0.0+1.0i)) (t (sin 0.0+1.0i)) (t (cos 0.0+1.0i)) (t (asin +nan.0)) (t (acos +nan.0))
;; (atan -0.5+2.0i) is not here: its last digit depends on the machine's libm.
(t (expt 0.0 -1.0)) (t (expt 0 -1.0)) (t (expt 0.0+12398.0i 2.0)) (t (numerator -0.0)) (t (sqrt 5e-324)) (t (sqrt (/ (expt 10 400) 3))) (t (sqrt (/ 1 (expt 10 400)))) (t (sqrt (/ (expt 3 800) (expt 2 801))))
(t (floor/ 7.0 0)) (t (floor/ 7 0.0)) (t (floor/ 7.5 2)) (t (floor/ 1/2 1/3)) (t (floor/ (expt 10 30) -7.0)) (t (floor/ 130.0 -7/2)) (t (round/ 7.0 2)) (t (centered/ 7 2.0)) (t (truncate/ -7.5 2)) (t (euclidean/ -7 2.5)) (t (ceiling/ 7 2.0)) (t (floor/ +inf.0 2)) (t (floor/ 3 +inf.0)) (t (floor/ +nan.0 2)) (t (floor/ 3 0))  (t (round/ 1e200 1e-200))
(t (* +inf.0+1.0i 0)) (t (* 0 0.0+inf.0i)) (t (* 1.0+inf.0i 0)) (t (* +nan.0+1.0i 0)) (t (* 0 1.0+nan.0i))
(t (* 0.0-1.0i -0.0)) (t (* 0.0+1.0i -0.0)) (t (* 0.0-1.0i 0.0)) (t (/ 1e200+1e200i)) (t (/ +i 0.0)) (t (/ 1.0 0))
(t (eqv? -0.0 (max -0.0 -0.0))) (t (min -0.0 -0.0)) (t (eqv? -0.0 (min -0.0 0))) (t (min -0.0 0.0)) (t (min 0 -0.0)) (t (min 0.0 -0.0))
(t (numerator -0.0)) (t (sqrt (/ (expt 2 2000) (expt 3 2001)))) (t (sqrt (/ (expt 3 2001) (expt 2 2000)))) (t (sqrt 5e-324)) (t (sqrt (* 5e-324 1)))
(t (call-with-values (lambda () (floor/ 0 +inf.0)) list)) (t (call-with-values (lambda () (round/ 0 +nan.0)) list)) (t (call-with-values (lambda () (truncate/ 0 -inf.0)) list))(t (call-with-values (lambda () (centered/ 0 -inf.0)) list))(t (call-with-values (lambda () (ceiling/ 0 -inf.0)) list)) (t (floor-quotient 0 +inf.0)) (t (floor-remainder 0 +inf.0))
(define (f x y) (min x y)) (t (f -0.0 0)) (t (f 0 -0.0)) (t (f -0.0 -0.0)) (t (f 0.0 -0.0)) (define (g x y) (max x y)) (t (g -0.0 -0.0)) (t (g 0 -0.0))
(define (m x y) (* x y)) (t (m 0 0.0+inf.0i)) (t (m 0.0-1.0i -0.0)) (define (d x y) (/ x y)) (t (d 1.0 0))  (t (d +i 0.0))
(for-each (lambda (s) (write (list s (string->number s))) (newline)) '("+inf.0" "1/0" "1/0.0" "+i" "1+2i" "1@0" "1@2" "#e1.5@2" "+inf.0i" "1e" "1@" "#i1/0" "0/0" "#e+inf.0" "1.2e1/2" "#x1.8" "1#.#" "1#" "12##.#" "#e1#" "1/2#" "#b1e2" "1e1.5" "+nan.0" "-nan.0" "+nan.1" "1d2" "1s2" "1f2" "1l2" "+inf" "+in" "1+i+i" ".e1" "1+" "i" "+.i" "+inf.0+i" "1e2i" "#d#e1" "#e#d1" "#e#e1" "0.0@0" "1@+inf.0" "+i@1" "1/2@1" "#e1@1" "#i1@0" "1.0@-0"))
(define (rd s) (call-with-input-string s read))
(define z (rd "0.0")) (define n (rd "+nan.0")) (define i (rd "+inf.0"))
(write (list (eqv? n (/ z z)) (eqv? n (- i i)) (eqv? n (- n)) (eqv? n (- 0 n)) (eqv? (* z i) (/ z z)) (equal? n (/ z z)) (memv (/ z z) (list n)) (eqv? n (sqrt (- i i))) (eqv? (string->number "-nan.0") n)))

(write (list (eqv? -0.0 (id -0.0)) (eqv? (id -0.0) (id -0.0)) (eqv? -0.0 (- (id 0.0))) (eqv? -0.0 (min -0.0 0)) (eqv? (id -0.0) (min -0.0 0)) (eqv? -0.0 (min (id -0.0) (id 0))) (eqv? -0.0 (* -1 (id 0.0))) (equal? -0.0 (max -0.0 -0.0)) (eqv? 1e308 (id 1e308)) (eqv? 5e-324 (id 5e-324)) (eqv? +nan.0 (id +nan.0)) (eqv? 2.5 (id 2.5))))
(newline)
(write (list (min -0.0 0) (min (id -0.0) (id 0)) (max -0.0 -0.0) (max (id -0.0) (id -0.0))))

(define (show2 s) (let ((z (string->number s))) (write (list s z (and z (exact? z)) (and z (real-part z)) (and z (imag-part z)))) (newline)))
(for-each show2 '("" "q" "1q" "6+7iq" "8+9q" "10+11" "13+" "18@19q" "20@q" "23@"
		"+25iq" "26i" "-q" "-iq" "i" "5#.0" "8/" "10#11" ".#" "."
		"#o.2" "3.4q" "15.16e17q" "18.19e+q" ".q" ".17#18" "10q" "#b2"
		"#b3" "#b9" "#ba" "#bf" "#q" "#b#b1" "#o#o1" "#d#d1" "#x#x1" "#e#e1"
		"#i#i1" "12@12+0i" "3/0" "0/0" "4+3/0i" "4/0-3i" "2+0/0i"
                "nan.0" "inf.0" "#e+nan.0" "#e+inf.0" "#e-inf.0"
                "3@inf.0" "4@nan.0"
 "#b0" "#B1" "#O7" "#D9" "#Xf" "#x1234567890abcdef" "#e1" "#e1.2" "#i1.1" "#i1" "2#" "2##" "12##" "#b#i100" "1#/1" "10/1#" "1#/1#" "#e9/10" "#e10/1#" "#i6/8" "#i1/1"
 "+Inf.0" "-InF.0" "#i+InF.0" "+nan.0" "-nan.0" "#i-nan.0" "1e2" "1S2" "1f2" "1D2" "1L2" "1e+2" "1e-2" ".1" ".0123456789" ".16#" ".0123456789e10" ".16#e3" "#d.3" "3." "3.e0" "3.1" "3.1#" "3.1#e0" "3#." "3#.e0" "3#.#" "3#.#e0"
 "1@0" "1@+0" "1@-0" "1/2@0" "1.0@0" "1.0@-0" "#e1@0" "#e1@+0" "#e1@-0" "#e0.5@0.0" "#e1.0@0" "#e1.0@-0" "#i1@0" "#i1@+0" "#i1@-0" "#i1/2@0" "#i1.0@0" "#i1.0@-0" "1@+0.0" "1.0@-0.0" "2+3i" "4-5i" "1+i" "1-i" "+1i" "-1i" "+i" "-i" "1.0+.1i" "1.0-.1i" ".1+.0i" "1.+.0i" ".1+.1i" "1e1+.1i" "0@+nan.0" "0@+inf.0" "0@-inf.0" "0.0@+nan.0" "0.0@+inf.0" "0.0@-inf.0" "#i0@+nan.0" "#i0@+inf.0" "#i0@-inf.0" "0.0@1" "0.0@2" "0.0@4" "0.0@5" "1@a" "1@1" "2@3.5" "#e1@1" "1/2@1/2" "#x10@10" "1+0i" "1.0+0i" "1+0.0i" "#e1.5+0i" "#e1+2i" "1/2+1/2i" "#i1/2+1/2i" "+inf.0i" "1+inf.0i" "+nan.0+i" "#e1e3" "#e1.5e-2" "#x1/2" "#xFF.8" "1/2e2" "#e.5" "- 1" "+" "-" "1 " " 1" "+5" "1_000"))
(define (try2 s) (write (catch #t (lambda () (string->number s)) (lambda k k))) (newline)) (for-each try2 (list "1e400" "1e-400" "1e-320" "1e308" "1e309" "12.13e141414" "#e1e400" "1e-324" "4.9e-324" "2.2250738585072011e-308" "0.1" "123456789012345678901234567890.5" "9007199254740993" "9007199254740993.0" "1e22" "1e23" "8.5e-5" "179769313486231580793728971405303415079934132710037826936173778980444968292764750946649017977587207096330286416692887910946555547851940402630657488671505820681908902000708383676273854845817711531764475730270069855571366959622842914819860834936475292719074168444365510704342711559699508093042880177904174497791.999" "+inf.0" "-inf.0i" "1/3" "#i1/3" "-0.0" "-0" "#i-0"))


(define-syntax t2 (syntax-rules () ((_ op ...) (begin (begin (write 'op) (display " ") (write (catch #t (lambda () (op 7 (z))) (lambda (k s . r) s))) (display " ") (write (catch #t (lambda () (op 7.0 (z))) (lambda (k s . r) s))) (display " ") (write (catch #t (lambda () (op 7 0.0)) (lambda (k s . r) s))) (newline)) ...))))
(t2 quotient remainder modulo floor/ floor-quotient floor-remainder ceiling/ ceiling-quotient ceiling-remainder truncate/ truncate-quotient truncate-remainder round/ round-quotient round-remainder euclidean/ euclidean-quotient euclidean-remainder centered/ centered-quotient centered-remainder / exact-integer-sqrt)
(for-each (lambda (th) (write (catch #t th (lambda (k s . r) (list k s)))) (newline)) (list (lambda () (quotient 1.5 2)) (lambda () (modulo 1 2.5)) (lambda () (remainder (quote a) 2)) (lambda () (quotient 7.0 2)) (lambda () (modulo -7 2.0))))

(define (d2 x y) (/ x y)) (write (catch #t (lambda () (d2 1.0 0)) (lambda k k))) (write (catch #t (lambda () (/ 1.0 0)) (lambda k k))) (define (e2 y) (/ 1.5 y)) (write (catch #t (lambda () (e2 0)) (lambda k k)))

