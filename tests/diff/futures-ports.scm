;; Futures that write to string ports.  A thread that runs another
;; thread's future gives the future's heap away when it ends; it must
;; keep no pointer to the port buffer it wrote last.
(use-modules (ice-9 futures))
(define (text) (call-with-output-string (lambda (p) (display "x" p))))
(define (tree n)
  (if (= n 0)
      (string-length (text))
      (let* ((t (make-future (lambda () (tree (- n 1)))))
             (a (tree (- n 1))))
        (+ a (touch t)))))
(let loop ((i 0) (sum 0))
  (if (< i 600)
      (loop (+ i 1) (+ sum (tree 12)))
      (begin (write sum) (newline))))
