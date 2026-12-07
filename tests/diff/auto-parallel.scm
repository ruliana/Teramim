;; Automatic parallelism (docs/architecture.md 10.6): `vector-map' over a
;; pure procedure runs as latent forks on rvm. The output must be what the
;; sequential loop prints.
(define vector-map (@ (scheme base) vector-map))

(define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
(define v (list->vector (iota 200)))

;; Pure bodies: numbers, fresh structures, strings.
(display (vector-map (lambda (x) (fib (+ 10 (modulo x 12)))) v)) (newline)
(display (apply + (vector->list (vector-map (lambda (x) (length (iota (* 3 x)))) v)))) (newline)
(display (vector-ref (vector-map (lambda (x) (list x (number->string x) (make-vector 3 x))) v) 150)) (newline)
(display (vector-map (lambda (x) (* x x)) (vector))) (newline)
(display (vector-map (lambda (x) (* x x)) (vector 7))) (newline)

;; Results are fresh per element and keep their identity.
(let ((r (vector-map (lambda (x) (list x)) v)))
  (display (list (eq? (vector-ref r 3) (vector-ref r 3)) (eq? (vector-ref r 3) (vector-ref r 4))))
  (newline))

;; An impure body runs in order.
(define count 0)
(display (vector-map (lambda (x) (set! count (+ count 1)) (list x count)) (vector 'a 'b 'c 'd 'e 'f 'g 'h)))
(newline)

;; The error is the one of the lowest index, also when a later element
;; raises too or never returns.
(display (catch #t
           (lambda () (vector-map (lambda (x) (if (>= x 17) (error "bad element" x) (fib 15))) v))
           (lambda (key . args) (list key (cadddr args)))))
(newline)
(display (catch 'first
           (lambda ()
             (vector-map (lambda (x)
                           (cond ((= x 5) (throw 'first x))
                                 ((= x 190) (let loop () (loop)))
                                 (else (fib 18))))
                         v))
           (lambda (key x) (list key x))))
(newline)

;; A parameter bound around the loop is seen by every element.
(define p (make-parameter 1))
(display (apply + (vector->list (parameterize ((p 10)) (vector-map (lambda (x) (+ (p) (fib 12))) v)))))
(newline)

;; Nested: the inner loop's procedure is pure, the outer one calls
;; vector-map.
(display (vector-map (lambda (i) (apply + (vector->list (vector-map (lambda (j) (* i j)) (vector 1 2 3 4)))))
                     (vector 1 2 3 4 5 6 7 8)))
(newline)

;; Several vectors: the general case.
(display (vector-map + (vector 1 2 3) (vector 10 20 30))) (newline)
