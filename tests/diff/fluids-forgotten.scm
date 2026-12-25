;; A fluid that the program dropped does not keep the value it was set to,
;; and one that something still refers to keeps it through collections.
(use-modules (ice-9 threads) (ice-9 futures))

(define (collected set)                 ; how many of 1000 values
  (define guardian (make-guardian))
  (define (times n)
    (unless (zero? n)
      (let ((value (list n)))
        (guardian value)
        (set value))
      (times (- n 1))))
  (times 1000)
  (gc) (gc) (gc)
  (let loop ((n 0))
    (if (guardian) (loop (+ n 1)) n)))
;; Guile's collector takes some words for references by chance: 20 tries.
(define (forgotten? set)
  (let try ((n 20))
    (and (> n 0) (or (> (collected set) 500) (try (- n 1))))))
(define (report name set) (display name) (display ": ") (write (forgotten? set)) (newline))

(report "bound" (lambda (x) (let ((f (make-fluid 1))) (with-fluids ((f x)) (fluid-ref f)))))
(report "set" (lambda (x) (let ((f (make-fluid 1))) (fluid-set! f x))))
(report "a parameter" (lambda (x) (let ((p (make-parameter 1))) (p x))))

(define fluids (map (lambda (i) (make-fluid 'default)) (iota 1000)))
(for-each (lambda (f i) (fluid-set! f (list i))) fluids (iota 1000))
(define locals (map (lambda (i) (make-thread-local-fluid 'default)) (iota 100)))
(for-each (lambda (f i) (fluid-set! f (list i))) locals (iota 100))
(define (all-there? fluids) (equal? (map fluid-ref fluids) (map list (iota (length fluids)))))
(define (garbage) (let loop ((i 0)) (when (< i 300000) (make-list 10 i) (loop (+ i 1)))) (gc))
(garbage)
(write (list (all-there? fluids) (all-there? locals)))
(newline)

;; What a dynamic state holds outlives the thread's own value.
(define state
  (let ((f (make-fluid 'default)))
    (fluid-set! f (list 'kept))
    (cons f (current-dynamic-state))))
(fluid-set! (car state) 'other)
(garbage)
(write (with-dynamic-state (cdr state) (lambda () (fluid-ref (car state)))))
(newline)

;; Threads and futures start with the values, but not the thread's own.
(define (own) (length (filter (lambda (f) (not (eq? (fluid-ref f) 'default))) locals)))
(write (join-thread (call-with-new-thread (lambda () (garbage) (list (all-there? fluids) (own))))))
(newline)
(define (in-future) (touch (future (begin (garbage) (all-there? fluids)))))
(write (in-future)) (newline)
