;; Several closures of the same code in one hot call chain, as in a
;; pipeline of two `mapping' steps: the JIT inlines each, and stops at
;; true recursion.
(define (mapping f) (lambda (next) (lambda (acc x) (next acc (f x)))))
(define (filtering p) (lambda (next) (lambda (acc x) (if (p x) (next acc x) acc))))
(define (compose . steps) (lambda (next) (fold-right (lambda (s n) (s n)) next steps)))
(use-modules (srfi srfi-1))
(define (run step l)
  (let loop ((l l) (acc 0))
    (if (null? l) acc (loop (cdr l) (step acc (car l))))))
(define-syntax-rule (try e) (begin (write e) (newline)))
(define small (iota 200))
(define (often step) (let loop ((i 0) (r 0)) (if (= i 300) r (loop (+ i 1) (run step small)))))

(define three ((compose (mapping 1+) (mapping (lambda (x) (* x x))) (mapping 1-)) +))
(try (often three))
(define seven ((compose (mapping 1+) (filtering odd?) (mapping (lambda (x) (* 3 x))) (filtering (lambda (x) (> x 9)))
                        (mapping 1-) (mapping -) (mapping (lambda (x) (+ x 0.5))))
               +))
(try (often seven))

;; A type the hot code has not seen, deep in the chain: it goes on in the
;; right closure, with the values that closure had.
(try (run three '(1 2 1/2 3.5 100000000000000000000)))
(try (run seven '(2 4 6 100000000000000000000)))
(try (catch #t (lambda () (run three '(1 2 x))) (lambda (key who . _) (list key who))))
(try (often three))

;; A step replaced while hot.
(define f 1+)
(define late ((compose (mapping (lambda (x) (f x))) (mapping (lambda (x) (f (* 2 x))))) +))
(try (often late))
(set! f 1-)
(try (often late))

;; Closures that call themselves, and each other, through the same code.
(define (link next) (lambda (n acc) (if (= n 0) acc ((next) (- n 1) (+ acc n)))))
(define a (link (lambda () b)))
(define b (link (lambda () a)))
(try (let loop ((i 0) (r 0)) (if (= i 2000) r (loop (+ i 1) (a 50 0)))))
(define self (link (lambda () self)))
(try (let loop ((i 0) (r 0)) (if (= i 2000) r (loop (+ i 1) (self 50 0)))))

;; A continuation taken in the second of two equal steps.
(define k #f)
(define count 0)
(define caught ((compose (mapping 1+) (mapping (lambda (x) (if (eqv? x 150) (call/cc (lambda (c) (set! k c) x)) x)))) +))
(let ((r (often caught)))
  (set! count (+ count 1))
  (when (< count 3) (k (* count 1000)))
  (try (list count r)))
