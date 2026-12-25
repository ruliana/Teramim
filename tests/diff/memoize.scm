;; (teramim memoize): same results, F called once for equal arguments, and
;; a warning if that is not proven to be right (docs/manual.md).
(use-modules (teramim memoize))
(define-syntax-rule (try e) (begin (write e) (newline)))
(define warnings (open-output-string))
(current-warning-port warnings)

(define calls 0)
(define (counted f) (lambda args (set! calls (+ calls 1)) (apply f args)))
(define-syntax-rule (calls-in e) (begin (set! calls 0) (let ((v e)) (list v calls))))

;; Proven: no warning.  The recursive calls are remembered too.
(define fib (memoize (lambda (n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))))
(try (fib 200))
(try (get-output-string warnings))
;; To a caller it has no effect.
(define (twice n) (* 2 (fib n)))
(try (%pure? twice))
(try (map twice (iota 10)))

;; Not proven: the first call says why, once.
(define slow (memoize (counted +)))
(try (calls-in (list (slow 1 2) (slow 1 2) (slow 2 1) (slow) (slow) (slow 3) (slow 3))))
(define (note! x) (set! calls (+ calls 1)) x)
(define (use x) (* 2 (note! x)))
(define named (memoize use))
(try (list (named 1) (named 1) (procedure-name named)))
(define shown (memoize (lambda (x) (display x) x)))
(shown 1) (shown 1)
(display (get-output-string warnings)) (newline)

;; Reading what can change is a reason too; a quoted list is constant.
(define (warning-of f . args)
  (let ((port (open-output-string)))
    (parameterize ((current-warning-port port)) (apply (memoize f) args))
    (get-output-string port)))
(define-syntax-rule (tell f arg ...) (begin (display (warning-of f arg ...)) (newline)))
(define rate 3)
(define (set-rate! x) (set! rate x))
(define table (iota 100))
(define (total x) (* x rate))
(define (look x) (list-ref table x))
(define (indirect x) (+ 1 (total x)))
(define scale (make-parameter 2))
(define (scaled x) (* x (scale)))
(define factor 10)
(define (fine l) (map (lambda (x) (* x factor)) (sort (append l '(5 6)) <)))
(tell total 1) (set-rate! 4) (tell look 1) (tell indirect 1) (tell scaled 1) (tell fine '(3 1))
(tell string-upcase "a") (tell (lambda (f x) (f x)) car '(1))

;; What counts as the same arguments.
(define rec (memoize (counted list)))
(try (calls-in (map (lambda (l) (apply rec l)) '((1) (1.0) (-0.0) (0.0) ((1)) (()) () ("a") (#\a) (a) (#(1 "a")) (#vu8(1 2))))))
(try (calls-in (map (lambda (l) (apply rec l)) (list '(1) '(1.0) '(-0.0) '(0.0) '((1)) '(()) '() (list (string #\a)) '(#\a) '(a) (list (vector 1 (string #\a))) '(#vu8(1 2))))))

;; Arguments changed after the call.
(define sum (memoize (counted (lambda (l) (apply + l)))))
(define l (list 1 2 3))
(try (calls-in (list (sum l) (begin (set-car! l 10) (sum l)) (sum (list 1 2 3)) (sum (list 10 2 3)))))
(define len (memoize (counted (lambda (s v) (list (string-length s) (vector-ref v 0))))))
(define s (string #\a #\b)) (define v (vector 1 2))
(try (calls-in (list (len s v) (begin (vector-set! v 0 5) (string-set! s 0 #\z) (len s v)) (len "ab" #(1 2)))))

;; Records, tables and circular lists: called each time.
(use-modules (srfi srfi-9))
(define-record-type <point> (point x) point? (x x-of set-x!))
(define p (point 1))
(define get (memoize (counted x-of)))
(try (calls-in (list (get p) (begin (set-x! p 2) (get p)))))
(define first (memoize (counted car)))
(define ring (list 1 2)) (set-cdr! (cdr ring) ring)
(try (calls-in (list (first ring) (first ring))))

;; Errors are raised again, and several values returned again.
(define inverse (memoize (counted /)))
(define (failing) (catch #t (lambda () (inverse 1 0)) (lambda (key . _) key)))
(try (calls-in (list (failing) (failing))))
(define split (memoize (counted (lambda (n) (values (quotient n 10) (remainder n 10))))))
(try (calls-in (list (call-with-values (lambda () (split 42)) list) (call-with-values (lambda () (split 42)) list))))
(define none (memoize (counted (lambda () (values)))))
(try (calls-in (list (call-with-values none list) (call-with-values none list))))

;; #f and the unspecified value are results as any other.
(define no (memoize (counted (lambda (x) #f))))
(try (calls-in (list (no 1) (no 1))))

;; Many threads.
(use-modules (ice-9 threads))
(define square (memoize (lambda (n) (* n n))))
(try (equal? (par-map (lambda (i) (square (modulo i 50))) (iota 5000))
             (map (lambda (i) (let ((n (modulo i 50))) (* n n))) (iota 5000))))
;; A `set!' outside any function, in the same file, is a reason too.
(define price 3)
(define before 2)
(set! before 3)
(define (cost x) (* x price))
(define (cost-before x) (* x before))
(tell cost 2) (tell cost-before 2)
(set! price 5)

;; define/memoize: as `define*', but remembers.
(define/memoize (paths x y)
  "Ways to walk X steps right and Y up."
  (if (or (zero? x) (zero? y)) 1 (+ (paths (- x 1) y) (paths x (- y 1)))))
(try (list (paths 30 30) (procedure-name paths) (procedure-documentation paths)))
(define (corner x) (paths x x))
(try (map %pure? (list paths corner)))
(define/memoize (scaled-by x #:optional (y 2) #:key (z (note! 1)) #:rest r) (list x y z r))
(set! calls 0)
(try (list (scaled-by 1) (scaled-by 1) (scaled-by 1 2) (scaled-by 1 2 #:z 3) (scaled-by 1 2 #:z 3) calls))
(define/memoize (all . l) (note! (apply + l)))
(try (calls-in (list (all) (all) (all 1 2) (all 1 2))))
(define (climb steps)
  (define/memoize (ways n) (if (< n 2) steps (+ (ways (- n 1)) (ways (- n 2)))))
  (ways 80))
(try (list (climb 1) (climb 2)))
(try (catch #t (lambda () (paths 1)) (lambda (key who . _) (list key who))))
(display (string-count (get-output-string warnings) #\newline)) (newline)
