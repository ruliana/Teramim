;; Structs by value through the FFI, on every machine: libm's complex
;; functions take and return a pair of floats (a homogeneous float
;; aggregate on AArch64, two vector registers on x86-64), and callbacks
;; check the rest against Cranelift's own idea of the convention:
;; larger structs, argument registers running out, narrow stack arguments.
(use-modules (system foreign) (system foreign-library))
(define (fn name ret args) (foreign-library-function #f name #:return-type ret #:arg-types args))
(define (show s types) (write (parse-c-struct s types)) (newline))
(define (rt ret proc args) (pointer->procedure ret (procedure->pointer ret proc args) args))

(define cz (list double double))
(define (c2 a b) (make-c-struct cz (list a b)))
(show ((fn "cconj" cz (list cz)) (c2 3.0 4.0)) cz)
(write ((fn "cabs" double (list cz)) (c2 3.0 4.0))) (newline)
(show ((fn "csqrt" cz (list cz)) (c2 -4.0 0.0)) cz)
(show ((fn "cexp" cz (list cz)) (c2 0.0 0.0)) cz)
(define cf (list float float))
(show ((fn "cconjf" cf (list cf)) (make-c-struct cf '(3.0 4.0))) cf)
(write ((fn "cabsf" float (list cf)) (make-c-struct cf '(3.0 4.0)))) (newline)

;; Callbacks, through pointer->procedure.
(define big (list long long long long long))
(define (sum-big a b) (make-c-struct big (map + (parse-c-struct a big) (parse-c-struct b big))))
(show ((rt big sum-big (list big big)) (make-c-struct big '(1 2 3 4 5)) (make-c-struct big '(10 20 30 40 50))) big)

(define h3 (list double double double))
(define (h3+ . hs) (make-c-struct h3 (apply map + (map (lambda (h) (parse-c-struct h h3)) hs))))
(define (h3s n) (make-c-struct h3 (list n (* 2 n) (* 3 n))))
(show ((rt h3 h3+ (list h3 h3)) (h3s 1.0) (h3s 2.0)) h3)
;; four of them need twelve vector registers: the later ones go on the stack
(define (h3+x a b c d x)
  (make-c-struct h3 (map (lambda (v) (+ v x)) (parse-c-struct (h3+ a b c d) h3))))
(show ((rt h3 h3+x (list h3 h3 h3 h3 double)) (h3s 1.0) (h3s 2.0) (h3s 3.0) (h3s 4.0) 0.5) h3)

(define f3 (list float float float))
(define (f3+ a b) (make-c-struct f3 (map + (parse-c-struct a f3) (parse-c-struct b f3))))
(show ((rt f3 f3+ (list f3 f3)) (make-c-struct f3 '(1.0 2.0 3.0)) (make-c-struct f3 '(0.5 0.25 0.125))) f3)

(define small (list int8 int8 int32))
(define (small+ a b) (make-c-struct small (map + (parse-c-struct a small) (parse-c-struct b small))))
(show ((rt small small+ (list small small)) (make-c-struct small '(1 -2 300)) (make-c-struct small '(4 -5 -600))) small)

(define mixed (list int double))
(define (mixed+ a b) (make-c-struct mixed (map + (parse-c-struct a mixed) (parse-c-struct b mixed))))
(show ((rt mixed mixed+ (list mixed mixed)) (make-c-struct mixed '(1 1.5)) (make-c-struct mixed '(2 2.5))) mixed)

;; seven integer registers taken, so a two-word struct goes on the stack
(define pair (list long long))
(define (pair-sum a b c d e f g p) (apply + a b c d e f g (parse-c-struct p pair)))
(write ((rt long pair-sum (list long long long long long long long pair)) 1 2 3 4 5 6 7 (make-c-struct pair '(100 200)))) (newline)

;; twelve narrow arguments: stack slots packed by size on Apple, 8 bytes elsewhere
(define (sum12 . xs) (apply + xs))
(write (apply (rt int sum12 (make-list 12 int8)) (iota 12 -3))) (newline)
(write (apply (rt double (lambda xs (apply + xs)) (make-list 10 float)) (iota 10 1))) (newline)
(write (apply (rt int16 (lambda xs (apply + xs)) (append (make-list 8 long) (list int8 int16 int32 int8 int16))) (append (make-list 8 1) '(-1 -2 -3 4 5)))) (newline)
