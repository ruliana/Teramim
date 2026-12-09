;;; Scheme side of rvm/tests/ffi.rs; the library is the first argument.
(use-modules (system foreign) (system foreign-library))
(define lib (load-foreign-library (cadr (command-line))))
(define (c name ret . args) (foreign-library-function lib name #:return-type ret #:arg-types args))
(define (show x) (write x) (newline))

(define ii (list int32 int32))
(define ll (list int64 int64))
(define dd (list double double))
(define ff (list float float))
(define id (list int64 double))
(define di (list double int32))
(define big (list int64 double int64))
(define mix (list int8 double))

;; Struct arguments.
(show ((c "sum_ii" int64 ii) (make-c-struct ii '(3 -5))))
(show ((c "sum_ll" int64 ll) (make-c-struct ll '(10000000000 1))))
(show ((c "sum_dd" double dd) (make-c-struct dd '(1.5 2.25))))
(show ((c "sum_ff" double ff) (make-c-struct ff '(1.5 4.0))))
(show ((c "sum_id" double id) (make-c-struct id '(7 0.5))))
(show ((c "sum_di" double di) (make-c-struct di '(0.5 -7))))
(show ((c "sum_big" double big) (make-c-struct big '(1 2.5 3))))
(show ((c "sum_mix" double mix) (make-c-struct mix '(-1 2.5))))

;; Struct returns.
(show (parse-c-struct ((c "make_ii" ii int32 int32) 3 -5) ii))
(show (parse-c-struct ((c "make_ll" ll int64 int64) -1 10000000000) ll))
(show (parse-c-struct ((c "make_dd" dd double double) 1.5 -2.5) dd))
(show (parse-c-struct ((c "make_ff" ff float float) 1.5 -2.5) ff))
(show (parse-c-struct ((c "make_id" id int64 double) 9 0.25) id))
(show (parse-c-struct ((c "make_di" di double int32) 0.25 9) di))
(show (parse-c-struct ((c "make_big" big int64 double int64) 1 2.5 3) big))

(define crowded-types (list int64 int64 int64 int64 int64 ll int64 big double))
(show (apply (apply c "crowded" int64 crowded-types)
             (list 1 2 3 4 5 (make-c-struct ll '(6 7)) 8 (make-c-struct big '(1 0.5 9)) 2.5)))

;; Callbacks.
(show ((c "call_ll" int64 '* int64 int64)
       (procedure->pointer int64 (lambda (s) (apply - (parse-c-struct s ll))) (list ll))
       50 8))
(show ((c "call_big" double '* double)
       (procedure->pointer double
                           (lambda (n s d) (apply + n (append (parse-c-struct s big) (parse-c-struct d dd))))
                           (list int64 big dd))
       0.5))
(show ((c "call_make_id" double '* int64)
       (procedure->pointer id (lambda (x) (make-c-struct id (list x 0.5))) (list int64))
       4))
(show ((c "call_make_big" double '* double)
       (procedure->pointer big (lambda (x) (make-c-struct big (list 1 x 3))) (list double))
       0.25))
(show ((c "call_make_dd" double '*)
       (procedure->pointer dd (lambda () (make-c-struct dd '(5.5 1.25))) '())))
(show ((c "call_crowded" int64 '*)
       (procedure->pointer int64
                           (lambda (a b c d e s f g h)
                             (let ((s (parse-c-struct s ll)) (g (parse-c-struct g big)))
                               (+ a b c d e (* 100 (car s)) (* 1000 (cadr s)) (* 10000 f)
                                  (caddr g) (inexact->exact (floor (+ h (cadr g)))))))
                           crowded-types)))
(show ((c "call_scalars" float '*)
       (procedure->pointer float (lambda (a b c d e) (+ a b c d e)) (list int8 uint16 float double uint8))))
;; A throw inside a callback continues after C returns.
(show (catch 'out
        (lambda ()
          ((c "call_ll" int64 '* int64 int64)
           (procedure->pointer int64 (lambda (s) (throw 'out 'thrown)) (list ll)) 1 2))
        (lambda (key value) value)))
;; A continuation captured in a callback cannot be re-entered once C has
;; returned (Guile copies the C stack; here the callback is a barrier).
(define saved #f)
(define through-c
  (pointer->procedure int
                      (procedure->pointer int (lambda (x) (call/cc (lambda (k) (set! saved k) x))) (list int))
                      (list int)))
(show (through-c 5))
(show (catch #t (lambda () (saved 6)) (lambda (key subr message . rest) (list key message))))
;; A fiber cannot be set aside while C frames are above it; fibers that
;; a callback runs itself are free to.
(use-modules (fibers) (fibers channels))
(define (waiting-callback ch) (lambda (x) (+ x (get-message ch))))
(show (catch #t
        (lambda ()
          (run-fibers
           (lambda ()
             (let ((ch (make-channel)))
               (spawn-fiber (lambda () (sleep 1) (put-message ch 7)))
               ((pointer->procedure int (procedure->pointer int (waiting-callback ch) (list int)) (list int)) 1)))))
        (lambda (key subr message . rest) (list key message))))
(show ((pointer->procedure int
                           (procedure->pointer int
                                               (lambda (x)
                                                 (run-fibers
                                                  (lambda ()
                                                    (let ((ch (make-channel)))
                                                      (spawn-fiber (lambda () (put-message ch (* 2 x))))
                                                      (get-message ch)))))
                                               (list int))
                           (list int))
       21))
