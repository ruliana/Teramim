;; A thread that collects in a loop leaves the others time to run.
(use-modules (ice-9 threads))
(call-with-new-thread
 (lambda () (let loop () (identity (make-list 1000 1)) (gc) (loop))))
(define (work n) (if (= n 0) '() (cons n (work (- n 1)))))
(let lp ((i 0) (s 0))
  (if (< i 100000)
      (lp (+ i 1) (+ s (length (work 20))))
      (begin (write s) (newline))))
