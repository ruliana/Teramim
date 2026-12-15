;; Four threads increment one counter under one mutex; a producer and a
;; consumer hand 20,000 items over through a condition variable.
(use-modules (ice-9 threads))
(define m (make-mutex))
(define counter 0)
(define ts (map (lambda (k)
                  (call-with-new-thread
                   (lambda ()
                     (let lp ((i 0))
                       (when (< i 50000)
                         (lock-mutex m) (set! counter (+ counter 1)) (unlock-mutex m)
                         (lp (+ i 1)))))))
                (iota 4)))
(for-each join-thread ts)
(display counter) (newline)

(define rm (make-recursive-mutex))
(with-mutex rm (with-mutex rm (display (mutex-level rm)) (newline)))
(display (mutex-locked? rm)) (newline)

(define q '())
(define qm (make-mutex))
(define cv (make-condition-variable))
(define n 20000)
(define consumer
  (call-with-new-thread
   (lambda ()
     (let lp ((got 0) (sum 0))
       (if (= got n)
           sum
           (begin
             (lock-mutex qm)
             (let wait () (when (null? q) (wait-condition-variable cv qm) (wait)))
             (let ((x (car q)))
               (set! q (cdr q))
               (unlock-mutex qm)
               (lp (+ got 1) (+ sum x)))))))))
(let lp ((i 0))
  (when (< i n)
    (lock-mutex qm) (set! q (cons i q)) (signal-condition-variable cv) (unlock-mutex qm)
    (lp (+ i 1))))
(display (join-thread consumer)) (newline)
