;; Futures, touch, par-map, parallel and letpar (ice-9 futures, ice-9
;; threads) on the task scheduler: results, multiple values, errors
;; and shared mutation, with schedule-independent output.
(use-modules (ice-9 futures) (ice-9 threads) (srfi srfi-1))

(define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))

;; A tree of nested futures.
(define (pfib n d)
  (if (= d 0) (fib n)
      (let ((a (future (pfib (- n 1) (- d 1))))
            (b (pfib (- n 2) (- d 1))))
        (+ (touch a) b))))
(display (pfib 27 8)) (newline)

;; par-map keeps order; allocation in the bodies.
(display (par-map (lambda (i) (length (iota (* 100 i)))) (iota 40))) (newline)
(display (apply + (par-map (lambda (i) (apply + (map (lambda (x) (* x x)) (iota 2000 i)))) (iota 200))))
(newline)
(display (par-map + '(1 2 3) '(10 20 30))) (newline)

;; A future touched twice, and one touched by another future.
(let* ((f (future (list 'a (fib 20))))
       (g (future (cons 'g (touch f)))))
  (display (touch f)) (display (touch g)) (display (eq? (touch f) (touch f))) (newline))

;; Multiple values.
(call-with-values (lambda () (touch (future (values 1 2 3))))
  (lambda xs (display xs) (newline)))

;; An error in a future is raised by touch, every time.
(let ((f (future (begin (fib 15) (error "boom" 42)))))
  (display (catch #t (lambda () (touch f)) (lambda (key . args) (list 'caught key))))
  (display (catch #t (lambda () (touch f)) (lambda (key . args) (list 'again key))))
  (newline))
(display (catch 'my-key
           (lambda () (par-map (lambda (i) (if (= i 7) (throw 'my-key i) (fib 18))) (iota 20)))
           (lambda (key i) (list key i))))
(newline)

;; parallel and letpar.
(call-with-values (lambda () (parallel (fib 22) (fib 21) (string-append "a" "b")))
  (lambda xs (display xs) (newline)))
(letpar ((a (fib 20)) (b (iota 5))) (display (list a b)) (newline))

;; Shared mutation under a mutex; a shared vector written by the bodies.
(define m (make-mutex))
(define total 0)
(define v (make-vector 64 #f))
(par-for-each (lambda (i)
                (vector-set! v i (list i (number->string (fib (+ 10 (modulo i 7))))))
                (with-mutex m (set! total (+ total i))))
              (iota 64))
(display total) (newline)
(display (every (lambda (i) (equal? (vector-ref v i) (list i (number->string (fib (+ 10 (modulo i 7)))))))
                (iota 64)))
(newline)

;; A hash table filled from parallel bodies, read back afterwards.
(define h (make-hash-table))
(par-for-each (lambda (i) (with-mutex m (hash-set! h i (make-string (modulo i 5) #\x)))) (iota 300))
(display (hash-count (const #t) h))
(display (fold + 0 (hash-map->list (lambda (k v) (string-length v)) h)))
(newline)

;; Deep chain of futures (the join recursion is on the VM stack).
(define (chain n) (if (= n 0) 0 (+ 1 (touch (future (chain (- n 1)))))))
(display (chain 20000)) (newline)

;; Futures that are never touched do not stop the program.
(define leftovers (map (lambda (i) (future (fib 10))) (iota 100)))
(display "done") (newline)
