;; A future publishes a pair that it stored before into an object of an outer
;; heap. Another future stores fresh data behind that pair, and collects.
(use-modules (ice-9 futures))
(define published (make-vector 1 #f))
(define collected? #f)
(define (wait-until ready?) (let loop () (if (not (ready?)) (begin (usleep 10) (loop)))))

;; F in a fork that another thread takes.
(define (fork f)
  (let* ((started? #f) (future (make-future (lambda () (set! started? #t) (f)))))
    (%task-beat!)
    (wait-until (lambda () started?))
    future))

;; INNER and OUTER are in the heap of this future. After the fork it goes on
;; in a heap below, where (list INNER) is.
(define (publisher)
  (let* ((inner (list 1 2))
         (outer (make-vector 1 #f))
         (waiting (fork (lambda () (wait-until (lambda () collected?))))))
    (vector-set! outer 0 (list inner))
    (vector-set! published 0 outer)
    (touch waiting)
    (equal? inner '(1 "made" "by" "another"))))

(define (garbage n) (let loop ((i 0) (all '())) (if (< i n) (loop (+ i 1) (cons (make-vector 10 i) all)) (length all))))
(define (writer)
  (wait-until (lambda () (vector-ref published 0)))
  (set-cdr! (car (vector-ref (vector-ref published 0) 0)) (map string-copy '("made" "by" "another")))
  (garbage 100000)
  (set! collected? #t))

(let* ((second (fork writer)) (first (fork publisher)))
  (display (touch first))
  (newline)
  (touch second))
