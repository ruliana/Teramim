(use-modules (fibers) (fibers channels))
(define n 60000)
(run-fibers
 (lambda ()
   (let ((done (make-channel)))
     (let lp ((i 0)) (when (< i n) (spawn-fiber (lambda () (put-message done i))) (lp (+ i 1))))
     (let lp ((i 0) (acc 0)) (if (< i n) (lp (+ i 1) (+ acc (get-message done))) (begin (display acc) (newline)))))))
