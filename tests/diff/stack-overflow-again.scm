;; A procedure that recurses without end inside a `catch' at every level can
;; do so any number of times: the handler lands right below the limit, and
;; the next overflow finds as much room above it as the first. (In a fiber:
;; its stack is an eighth of a thread's.)
(use-modules (fibers))
(define-syntax-rule (try e)
  (catch #t (lambda () e) (lambda (key . rest) (list 'error key))))
(define (deep) (let ((x (try (deep)))) (if (pair? x) 'caught x)))
;; Every `after' thunk runs, also the ones near the limit.
(define in 0)
(define out 0)
(define (wound)
  (dynamic-wind
    (lambda () (set! in (+ in 1)))
    (lambda () (+ 1 (wound)))
    (lambda () (set! out (+ out 1)))))
(run-fibers
 (lambda ()
   (let loop ((i 0))
     (when (< i 8)
       (write (deep)) (newline)
       (loop (+ i 1))))
   (write (try (wound))) (newline)
   (write (- in out)) (newline)))
