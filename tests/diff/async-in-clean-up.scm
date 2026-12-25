;; An async that throws, while its thread closes a port that was collected
;; open: the errors of the clean-up are dropped, that of the async is not.
(use-modules (ice-9 threads) (ice-9 custom-ports))

(define closing #f)
(define marked #f)
(define (forget-a-port)
  (make-custom-port
   #:id "forgotten" #:close-on-gc? #t
   #:read (lambda (port bv start count) 0)
   #:close (lambda (port)
             (set! closing #t)
             (let wait ((i 0)) (when (and (not marked) (< i 200)) (usleep 1000) (wait (+ i 1))))
             (let spin ((i 0)) (when (< i 100000) (spin (+ i 1))))
             (error "in the clean-up")))
  #t)

(define thread
  (call-with-new-thread
   (lambda ()
     (catch 'stop
       (lambda () (let again () (forget-a-port) (gc) (again)))
       (lambda _ 'stopped)))))
(let wait () (unless closing (yield) (wait)))
(system-async-mark (lambda () (throw 'stop)) thread)
(set! marked #t)
(display (join-thread thread (+ (current-time) 20) 'still-running))
(newline)
