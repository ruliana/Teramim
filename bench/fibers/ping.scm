(use-modules (fibers) (fibers channels))
(define n 200000)
(run-fibers
 (lambda ()
   (let ((a (make-channel)) (b (make-channel)))
     (spawn-fiber (lambda () (let lp ((i 0)) (when (< i n) (put-message b (+ 1 (get-message a))) (lp (+ i 1))))))
     (let lp ((i 0) (acc 0))
       (if (< i n) (begin (put-message a i) (lp (+ i 1) (+ acc (get-message b))))
           (begin (display acc) (newline)))))))
