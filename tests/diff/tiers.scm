;; Code that is compiled plain first and with its calls inlined once it
;; stays hot changes while frames of it are live: a loop goes on in the
;; new code with every variable as it was, a recursion returns into the
;; old code, and threads in the old code all leave it.
(use-modules (ice-9 threads) (ice-9 control) (srfi srfi-1))

(define (step x y) (if (odd? x) (+ y x) (- y 1)))
(define-syntax-rule (show e) (begin (write e) (newline)))

;; One frame, one long loop, with values of every kind live.
(define (long n f)
  (let ((v (vector 0 0)) (s (string-copy "abc")) (d 0.5))
    (let loop ((i 0) (acc 0) (fl 0.0))
      (if (= i n)
          (list acc fl v s d)
          (begin
            (vector-set! v (logand i 1) i)
            (loop (+ i 1) (f i acc) (+ fl d)))))))
(show (long 400000 step))
(show (long 1000 (lambda (i acc) (cons i '()))))
(show (long 300000 (lambda (i acc) (logxor i acc))))

;; Nested loops: the inner one gets hot first.
(define (nest n m)
  (let outer ((i 0) (t 0))
    (if (= i n) t
        (outer (+ i 1)
               (let inner ((j 0) (t t))
                 (if (= j m) t (inner (+ j 1) (step j t))))))))
(show (nest 700 700))

;; A recursion with many frames of the old code below the change.
(define (down n k) (if (= n 0) (k 0) (+ 1 (down (- n 1) k))))
(show (down 250000 (lambda (x) x)))
(show (let ((r (call/ec (lambda (k) (down 150000 k))))) r))
(define (tree n) (if (< n 2) (list n) (append-reverse (tree (- n 1)) (tree (- n 2)))))
(show (length (tree 22)))

;; Errors and escapes out of the loop, before and after.
(define (until n f)
  (let loop ((i 0) (acc '()))
    (if (= i n) (length acc)
        (loop (+ i 1) (if (= 0 (modulo (f i) 50000)) (cons i acc) acc)))))
(show (until 250000 (lambda (i) i)))
(show (catch 'here (lambda () (until 250000 (lambda (i) (if (= i 180000) (throw 'here i) i))))
        (lambda (k i) (list k i))))
(show (until 250000 1+))

;; Several threads in the same loop.
(define (work seed)
  (let loop ((i 0) (acc seed))
    (if (= i 300000) acc (loop (+ i 1) (logand #xffffff (step i acc))))))
(show (map join-thread (map (lambda (s) (call-with-new-thread (lambda () (work s)))) (iota 4))))

;; A procedure that stays hot while what it calls changes.
(define (apply-n f n) (let loop ((i 0) (x 0)) (if (= i n) x (loop (+ i 1) (f x)))))
(show (map (lambda (f) (apply-n f 120000))
           (list 1+ (lambda (x) (+ x 2)) (lambda (x) (- x 1)) (let ((k 3)) (lambda (x) (+ x k))) 1+)))
