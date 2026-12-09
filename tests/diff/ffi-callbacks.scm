(use-modules (ice-9 threads) (ice-9 atomic) (system foreign) (system foreign-library) (rnrs bytevectors) (srfi srfi-1))
(define qsort (foreign-library-function #f "qsort" #:arg-types (list '* size_t size_t '*)))
(define (byte p) (bytevector-u8-ref (pointer->bytevector p 1) 0))
(define input '(7 1 127 3 5 4 77 2 9 0))
(let ((bv (u8-list->bytevector input)))
  (qsort (bytevector->pointer bv) (bytevector-length bv) 1
         (procedure->pointer int (lambda (x y) (- (byte x) (byte y))) (list '* '*)))
  (write (bytevector->u8-list bv)) (newline))
(define (try thunk) (catch #t thunk (lambda (k . a) (write (list k (and (pair? a) (cadr a)))) (newline))))
(try (lambda () (let ((bv (u8-list->bytevector input)))
  (qsort (bytevector->pointer bv) (bytevector-length bv) 1
         (procedure->pointer int (lambda (x y) #f) (list '* '*))))))
(try (lambda () (let ((bv (u8-list->bytevector input)))
  (qsort (bytevector->pointer bv) (bytevector-length bv) 1
         (procedure->pointer int (lambda (x y z) #f) (list '* '*))))))
(let* ((proc (lambda (x y z) (+ x y z 0.0)))
       (args (list float int16 double))
       (proc* (pointer->procedure double (procedure->pointer double proc args) args)))
  (write (list (proc 1.5 -3 2.25) (proc* 1.5 -3 2.25))) (newline))
(let* ((p (procedure->pointer '* (lambda (i) (make-pointer i)) (list int)))
       (f (pointer->procedure '* p (list int))))
  (write (f 777)) (newline))
(let* ((called #f) (f (pointer->procedure void (procedure->pointer void (lambda () (set! called #t)) '()) '())))
  (f) (write called) (newline))
(let* ((ptr (procedure->pointer int (lambda (x) (gc) (+ x 7)) (list int)))
       (procs (map (lambda (i) (pointer->procedure int ptr (list int))) (iota 1000))))
  (gc) (gc)
  (write (every (lambda (f) (= 9 (f 2))) procs)) (newline))
;; escape by throw through qsort, to a handler outside
(write (catch 'out (lambda () (let ((bv (u8-list->bytevector input)))
  (qsort (bytevector->pointer bv) (bytevector-length bv) 1
         (procedure->pointer int (lambda (x y) (throw 'out 42)) (list '* '*))))) (lambda (k v) v)))
(newline)
;; nested: callback calls C which calls back
(let* ((inner (pointer->procedure int (procedure->pointer int (lambda (x) (* x 2)) (list int)) (list int)))
       (outer (pointer->procedure int (procedure->pointer int (lambda (x) (+ 1 (inner x))) (list int)) (list int))))
  (write (outer 20)) (newline))
;; structs
(define div (foreign-library-function #f "div" #:return-type (list int int) #:arg-types (list int int)))
(write (parse-c-struct (div 17 5) (list int int))) (newline)
(define ldiv (foreign-library-function #f "ldiv" #:return-type (list long long) #:arg-types (list long long)))
(write (parse-c-struct (ldiv -17 5) (list long long))) (newline)
(write (procedure-minimum-arity qsort)) (newline)
;; Callbacks while another thread allocates and collects.
(let* ((stop (make-atomic-box #f))
       (other (call-with-new-thread
               (lambda ()
                 (let lp ((n 0))
                   (if (atomic-box-ref stop)
                       n
                       (begin (make-vector 1000 n) (if (zero? (modulo n 20000)) (gc)) (lp (+ n 1))))))))
       (cmp (procedure->pointer int (lambda (x y) (- (byte x) (byte y))) (list '* '*))))
  (write (let lp ((i 0) (ok #t))
           (if (= i 100)
               ok
               (let ((bv (u8-list->bytevector input)))
                 (qsort (bytevector->pointer bv) (bytevector-length bv) 1 cmp)
                 (lp (+ i 1) (and ok (equal? (bytevector->u8-list bv) (sort input <))))))))
  (newline)
  (atomic-box-set! stop #t)
  (join-thread other))
;; A callback on a second Scheme thread.
(write (join-thread (call-with-new-thread
                     (lambda ()
                       ((pointer->procedure int (procedure->pointer int (lambda (x) (* 3 x)) (list int)) (list int)) 14)))))
(newline)
