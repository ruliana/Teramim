;; Raw threads (call-with-new-thread), one per processor, each running an
;; allocating function and pushing a fresh list per result onto a shared
;; list under a mutex: GC pressure plus mutable state shared between
;; threads.
(use-modules (ice-9 threads))
(define n (current-processor-count))
(define m (make-mutex))
(define results '())
(define (work k)
  (let loop ((i 0) (acc 0))
    (if (= i 200) (cons acc (iota 50 k))
        (loop (+ i 1) (+ acc (apply + (iota 1000 k)))))))
(define threads
  (map (lambda (t)
         (call-with-new-thread
          (lambda ()
            (let loop ((k t))
              (when (< k 256)
                (let ((r (work k)))
                  (with-mutex m (set! results (cons r results))))
                (loop (+ k n)))))))
       (iota n)))
(for-each join-thread threads)
(display (apply + (map (lambda (r) (+ (car r) (apply + (cdr r)))) results)))
(newline)
