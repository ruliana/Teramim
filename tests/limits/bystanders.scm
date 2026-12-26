;; `out-of-memory' is raised in the thread whose data fills the memory:
;; not in a thread that only runs beside it, whichever of them collects.
;; (An idle worker of the futures is such a thread, and has no handler.)
;= out-of-memory
;= out-of-memory
;= out-of-memory
;= done
(use-modules (ice-9 atomic) (ice-9 threads) (rnrs bytevectors))
(define stop? (make-atomic-box #f))
(define bystander
  (call-with-new-thread
   (lambda () (let loop ((n 0)) (if (atomic-box-ref stop?) 'done (loop (+ n 1)))))))
(define kept '())
(define (fill) (set! kept (cons (make-bytevector 1000000 1) kept)) (fill))
(define (show x) (display x) (newline))
(do ((i 0 (+ i 1))) ((= i 3))
  (show (catch #t fill (lambda (key . args) (set! kept '()) key))))
(atomic-box-set! stop? #t)
(show (join-thread bystander))
