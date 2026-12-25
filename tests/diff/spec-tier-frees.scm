;; Compiled code keeps no procedure alive that a hot call once saw: a
;; closure can hold all the data of a finished job.
(define (fold-with f acc lst)
  (let loop ((acc acc) (lst lst))
    (if (null? lst) acc (loop (f acc (car lst)) (cdr lst)))))

(define xs (iota 5000))
(define guardian (make-guardian))
(define (watched f) (guardian f) f)

;; One hot loop per job, each with a closure over data of its own.
(define-syntax-rule (define-job name (acc x data) body)
  (define (name n)
    (let ((data (make-vector 1000 n)))
      (define f (watched (lambda (acc x) body)))
      (let loop ((lst xs) (acc 0))
        (if (null? lst)
            (fold-with f acc xs)
            (loop (cdr lst) (f acc (car lst))))))))
(define-job job-a (acc x data) (+ acc (vector-ref data 0)))
(define-job job-b (acc x data) (- acc (vector-ref data 1)))
(define-job job-c (acc x data) (max acc (* x (vector-ref data 2))))

(define (rounds n)
  (let loop ((i 0) (out '()))
    (if (= i n) (reverse out) (loop (+ i 1) (cons (list (job-a i) (job-b i) (job-c i)) out)))))
(write (rounds 20)) (newline)

(define (clear n) (if (zero? n) 0 (+ 1 (clear (- n 1))))) ; stale stack slots
(clear 1000)
(gc) (gc)
(define freed (let count ((n 0)) (if (guardian) (count (+ n 1)) n)))
(write (>= freed 59)) (newline)

;; The same loops still work with new closures.
(write (rounds 4)) (newline)
