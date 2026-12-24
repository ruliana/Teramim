;; Forks end, and their heaps join a global one, while other forks store new
;; objects into what these have published. Each such object must live. Two
;; threads make one fork at a time, so a fork's heap is right below a global
;; heap (tests/stress/par-seeds.sh).
(use-modules (ice-9 futures) (ice-9 threads))
(define shared (make-vector 8 #f))
(define stop? #f)

;; F in a fork that a worker takes: the thread waits until it runs.
(define (in-fork f)
  (let* ((started #f) (fork (make-future (lambda () (set! started #t) (f)))))
    (let wait ((i 0)) (if (and (not started) (< i 100000)) (wait (+ i 1))))
    (touch fork)))

(define (publish) (set! shared (make-vector 8 #f)))
(define (store)
  (let loop ((j 0) (kept '()))
    (if (= j 400)
        (and-map (lambda (x) (eqv? (car x) (cadr x))) kept)
        (let ((x (list j j)))
          (vector-set! shared (modulo j 8) x)
          (make-vector 10 j)
          (loop (+ j 1) (if (= 0 (modulo j 50)) (cons x kept) kept))))))
;; Whether what the others stored is still what it was.
(define (whole? v)
  (let loop ((i 0))
    (or (= i 8)
        (let ((x (vector-ref v i)))
          (and (or (not x) (and (pair? x) (pair? (cdr x)) (eqv? (car x) (cadr x)))) (loop (+ i 1)))))))

(define publisher
  (call-with-new-thread
   (lambda () (let loop ((good #t)) (if stop? good (begin (in-fork publish) (loop (and (whole? shared) good))))))))
(define good (let loop ((i 0) (good #t)) (if (= i 100) good (loop (+ i 1) (and (in-fork store) good)))))
(set! stop? #t)
(display (and (join-thread publisher) good))
(newline)
