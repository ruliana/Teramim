;; The garbage of a thread is collected also while tasks run in parallel.
(use-modules (ice-9 threads))
(define-syntax-rule (wait-until x) (let wait () (unless x (yield) (wait))))
(define parallel #f)
(define done #f)

(define junk #f)
(define thread
  (call-with-new-thread
   (lambda ()
     (wait-until parallel)
     (let ((before (assq-ref (gc-stats) 'gc-times)))
       (do ((i 0 (+ i 1))) ((= i 5000)) (set! junk (make-vector 10000 i))) ; 400 MB
       (set! done #t)
       (- (assq-ref (gc-stats) 'gc-times) before)))))

;; Tasks, which only wait for the thread.
(display (par-map (lambda (x) (set! parallel #t) (wait-until done) x) '(1 2 3 4))) (newline)
(display (>= (join-thread thread) 4)) (newline)
