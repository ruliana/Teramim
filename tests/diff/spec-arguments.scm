;; (teramim spec): functions with optional, keyword and rest arguments and
;; with several clauses, specs with their own name within them.
(use-modules (teramim spec) (ice-9 exceptions))
(define-syntax-rule (try e ...)
  (catch #t
    (lambda () (write (begin e ...)) (newline))
    (lambda (key . args) (print-exception (current-output-port) #f key args))))
(define/spec (pad (s string?) #:optional (n (between 0 100) (string-length s)) (c char?)
                  #:key (left boolean? #f) (tail string?))
  -> string?
  "Pad S."
  #:ensures (lambda (r) (>= (string-length r) n))
  (if (> n 3) (pad s 3 #\-) 
  (string-append ((if left string-pad string-pad-right) s n (or c #\space)) (or tail ""))))
(try (pad "a")) (try (pad "a" 3)) (try (pad "a" 2 #\- #:left #t #:tail "!")) (try (pad "a" 'x)) (try (pad "a" 1 1)) (try (pad "a" #:left 1))
(try (procedure-documentation pad)) (try (procedure-minimum-arity pad)) (try pad)
(try (check-spec pad))
(define/spec (sum (a number?) #:rest (l (list-of number?))) -> number? (apply + a l))
(try (sum 1 2 3)) (try (check-spec sum))
(define/spec (any a . l) (list a l)) (try (any 1 2)) (try (check-spec any))
(define/spec ref
  (case-lambda
    (((v (vector-of exact-integer?)) (i (between 0 20))) -> exact-integer? "Element." #:requires (< i (vector-length v)) (ref v i 0))
    (((v vector?) (i (between 0 20)) d) (if (< i (vector-length v)) (vector-ref v i) d))))
(try (ref #(1 2) 1)) (try (ref #(1 2) 5 'd)) (try (ref #(1) 1)) (try (ref #(1))) (try (check-spec ref)) (try (procedure-documentation ref))
(define/spec (mid (a (between 0 9))) -> (between 0 9) "Doc." (- 9 a)) (try (procedure-documentation mid)) (try (check-spec mid)) (try (mid 10))
(define-spec tree (or exact-integer? (list-of tree)))
(define/spec (flip (t tree)) -> tree #:ensures (lambda (r) (equal? t (flip r))) (if (pair? t) (reverse (map flip t)) t))
(try (tree '(1 (2 a)))) (try (tree '(1 (2 3)))) (try (check-spec flip))
(try (check-specs #:count 10 #:module (module-name (current-module))))

(define &date-error (make-exception-type '&date-error &error '()))
(define date-error? (exception-predicate &date-error))
(define (fail who message value)
  (raise-exception (make-exception ((record-constructor &date-error)) (make-exception-with-message (format #f "~a: ~a" who (format #f message value))))))
(define/spec (month (m exact-integer?)) -> (between 1 12)
  #:raises date-error? #:error fail #:requires (> m 0)
  m)
(define (error-of thunk) (with-exception-handler (lambda (e) (list (date-error? e) (exception-message e))) thunk #:unwind? #t))
(try (list (month 3) (error-of (lambda () (month 'a))) (error-of (lambda () (month 0))) (error-of (lambda () (month 13)))))
(try (check-spec month))

;; Errors of one's own, and names that another module has too.
(define/spec (digit (s string?)) -> (between 0 9)
  #:raises 'misc-error
  (or (and (= 1 (string-length s)) (char-numeric? (string-ref s 0)) (string->number s))
      (error "not a digit:" s)))
(try (check-spec digit))
(define-module (other) #:use-module ((teramim spec) #:prefix spec:))
(define (between a b) (- b a))
(spec:define/spec (gap (a (spec:between 0 9)) (l (spec:list-of (spec:one-of 1 2)))) -> (spec:between -9 9)
  (between a 9))
(display (gap 4 '())) (newline)
(spec:check-specs #:module '(other))
