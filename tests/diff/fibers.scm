;; rvm only (expected output in fibers.scm.expected): the Fibers library
;; interface on rvm's fibers (docs/architecture.md 10.7). Stock Guile has
;; no (fibers) module. The output does not depend on the schedule.
(use-modules (fibers) (fibers channels) (fibers operations) (fibers conditions) (fibers timers)
             (ice-9 threads) (ice-9 atomic) (srfi srfi-1))
(define yield-current-fiber (@ (fibers scheduler) yield-current-task))

(define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))

;; A value, several values, and the default parallelism.
(display (run-fibers (lambda () 'hello))) (newline)
(call-with-values (lambda () (run-fibers (lambda () (values 1 2 3)) #:parallelism 2))
  (lambda xs (display xs) (newline)))

;; Producer and consumer over a channel.
(define (pipeline n)
  (let ((ch (make-channel)) (done (make-channel)))
    (spawn-fiber (lambda ()
                   (let loop ((i 0))
                     (when (< i n) (put-message ch i) (loop (+ i 1))))
                   (put-message ch 'end)))
    (spawn-fiber (lambda ()
                   (let loop ((sum 0))
                     (let ((m (get-message ch)))
                       (if (eq? m 'end) (put-message done sum) (loop (+ sum m)))))))
    (get-message done)))
(display (run-fibers (lambda () (pipeline 2000)))) (newline)
(display (run-fibers (lambda () (pipeline 2000)) #:parallelism 1)) (newline)

;; Many fibers, each computing, results gathered in any order.
(display (run-fibers
          (lambda ()
            (let ((ch (make-channel)))
              (for-each (lambda (i) (spawn-fiber (lambda () (put-message ch (list i (fib (+ 10 (modulo i 8))))))))
                        (iota 200))
              (let loop ((k 0) (acc '()))
                (if (= k 200)
                    (apply + (map cadr acc))
                    (loop (+ k 1) (cons (get-message ch) acc))))))))
(newline)

;; A chain of fibers passing a token along.
(define (chain n)
  (let* ((first (make-channel))
         (last (let loop ((i 0) (in first))
                 (if (= i n)
                     in
                     (let ((out (make-channel)))
                       (spawn-fiber (lambda () (put-message out (+ 1 (get-message in)))))
                       (loop (+ i 1) out))))))
    (spawn-fiber (lambda () (put-message first 0)))
    (get-message last)))
(display (run-fibers (lambda () (chain 3000)))) (newline)

;; Choice: exactly one of the operations completes; wrap-operation.
(display (run-fibers
          (lambda ()
            (let ((a (make-channel)) (b (make-channel)) (out (make-channel)))
              (spawn-fiber (lambda () (put-message a 'from-a)))
              (spawn-fiber (lambda ()
                             (let* ((x (perform-operation
                                        (choice-operation
                                         (wrap-operation (get-operation a) (lambda (v) (list 'a v)))
                                         (wrap-operation (get-operation b) (lambda (v) (list 'b v))))))
                                    (y (perform-operation
                                        (choice-operation
                                         (wrap-operation (get-operation a) (lambda (v) (list 'a v)))
                                         (wrap-operation (get-operation b) (lambda (v) (list 'b v)))))))
                               (put-message out (list x y)))))
              (spawn-fiber (lambda () (sleep 0.02) (put-message b 'from-b)))
              (get-message out)))))
(newline)

;; A choice between a put and a get, on both sides.
(display (run-fibers
          (lambda ()
            (let ((c (make-channel)) (out (make-channel)))
              (define (either tag)
                (perform-operation
                 (choice-operation
                  (wrap-operation (put-operation c tag) (lambda () (list tag 'put)))
                  (wrap-operation (get-operation c) (lambda (v) (list tag 'got v))))))
              (spawn-fiber (lambda () (put-message out (either 'x))))
              (spawn-fiber (lambda () (put-message out (either 'y))))
              (let ((r (list (get-message out) (get-message out))))
                ;; One side put and the other got what it put.
                (sort (map (lambda (e) (if (eq? (cadr e) 'put) 'put 'got)) r)
                      (lambda (p q) (string<? (symbol->string p) (symbol->string q)))))))))
(newline)

;; Conditions and timers.
(display (run-fibers
          (lambda ()
            (let ((c (make-condition)) (out (make-channel)))
              (for-each (lambda (i) (spawn-fiber (lambda () (wait c) (put-message out i)))) (iota 5))
              (spawn-fiber (lambda () (sleep 0.01) (signal-condition! c)))
              (let ((got (sort (map (lambda (i) (get-message out)) (iota 5)) <)))
                (list got (signal-condition! c) (begin (wait c) 'again)))))))
(newline)
(display (run-fibers
          (lambda ()
            (let ((ch (make-channel)))
              ;; The timeout wins: nobody puts on ch.
              (perform-operation
               (choice-operation
                (wrap-operation (get-operation ch) (lambda (v) (list 'message v)))
                (wrap-operation (sleep-operation 0.02) (lambda () 'timeout))))))))
(newline)
(let ((t0 (get-internal-real-time)))
  (run-fibers (lambda () (sleep 0.05)))
  (display (>= (- (get-internal-real-time) t0) (* 0.05 internal-time-units-per-second)))
  (newline))

;; Sleeping fibers wake in time order.
(display (run-fibers
          (lambda ()
            (let ((out (make-channel)))
              (for-each (lambda (i) (spawn-fiber (lambda () (sleep (* 0.02 (- 5 i))) (put-message out i)))) (iota 5))
              (map (lambda (i) (get-message out)) (iota 5))))
          #:parallelism 1))
(newline)

;; Dynamic state: a fiber sees the parameters of its spawner, and keeps
;; its own bindings across waits.
(define p (make-parameter 'top))
(display (run-fibers
          (lambda ()
            (let ((ch (make-channel)) (out (make-channel)))
              (parameterize ((p 'spawner))
                (spawn-fiber (lambda ()
                               (let ((before (p)))
                                 (parameterize ((p 'inner))
                                   (get-message ch)
                                   (put-message out (list before (p))))))))
              (put-message ch 'go)
              (list (get-message out) (p))))))
(newline)

;; Errors: an uncaught error ends its fiber only; one in the initial
;; thunk is raised by run-fibers; catch works across waits.
(display (run-fibers
          (lambda ()
            (let ((ch (make-channel)))
              (spawn-fiber (lambda ()
                             (put-message ch (catch 'oops
                                               (lambda () (yield-current-fiber) (throw 'oops 1))
                                               (lambda (key x) (list 'caught key x))))))
              (get-message ch)))))
(newline)
(display (catch 'init-failed
           (lambda () (run-fibers (lambda () (sleep 0.001) (throw 'init-failed 7))))
           (lambda (key x) (list key x))))
(newline)

;; drain?: run-fibers returns when every fiber is done.
(define counter 0)
(define m (make-mutex))
(run-fibers (lambda ()
              (for-each (lambda (i)
                          (spawn-fiber (lambda () (sleep 0.001) (with-mutex m (set! counter (+ counter i))))))
                        (iota 100)))
            #:drain? #t)
(display counter) (newline)
;; ... also those on peer schedulers, sleeping on a peer's timer
;; (docs/guile-bugs.md G37).
(set! counter 0)
(run-fibers (lambda ()
              (for-each (lambda (i)
                          (spawn-fiber (lambda () (sleep 0.02) (with-mutex m (set! counter (+ counter i))))
                                       #:parallel? #t))
                        (iota 100)))
            #:drain? #t #:parallelism 4)
(display counter) (newline)

;; Deep recursion inside a fiber, across a wait.
(display (run-fibers
          (lambda ()
            (let ((ch (make-channel)))
              (spawn-fiber (lambda () (put-message ch 1)))
              (let deep ((k 200000))
                (if (= k 0) (get-message ch) (+ 1 (deep (- k 1)))))))))
(newline)

;; A thread that is not a fiber can use channels too.
(let ((ch (make-channel)) (back (make-channel)))
  (let ((th (call-with-new-thread
             (lambda () (run-fibers (lambda () (put-message back (* 2 (get-message ch)))))))))
    (put-message ch 21)
    (display (get-message back))
    (join-thread th)
    (newline)))

;; Futures inside fibers.
(display (run-fibers
          (lambda ()
            (let ((ch (make-channel)))
              (for-each (lambda (i) (spawn-fiber (lambda () (put-message ch (apply + (par-map fib (iota 15)))))))
                        (iota 8))
              (apply + (map (lambda (i) (get-message ch)) (iota 8)))))))
(newline)

;; Many putters wait on one channel; then many getters.
(display (run-fibers
          (lambda ()
            (let ((ch (make-channel)) (back (make-channel)))
              (for-each (lambda (i) (spawn-fiber (lambda () (put-message ch i)))) (iota 3000))
              (for-each (lambda (i) (spawn-fiber (lambda () (put-message back (get-message ch))))) (iota 3000))
              (apply + (map (lambda (i) (get-message back)) (iota 3000)))))))
(newline)

;; A local queue that never empties does not starve the shared one.
(display (run-fibers
          (lambda ()
            (let ((stop (make-atomic-box #f)) (ch (make-channel)))
              (spawn-fiber (lambda () (let spin () (unless (atomic-box-ref stop) (yield-current-fiber) (spin)))))
              (call-with-new-thread (lambda () (put-message ch 'from-thread)))
              (let ((v (get-message ch)))
                (atomic-box-set! stop #t)
                v)))
          #:parallelism 1))
(newline)

;; A fiber is not preempted while it has a mutex: the next one on the same
;; thread would find it locked by its own thread, and one that another thread
;; steals could not unlock it.
(let ((m (make-mutex)) (n 0))
  (define (spin i) (unless (zero? i) (spin (- i 1))))
  (run-fibers
   (lambda ()
     (do ((i 0 (+ i 1))) ((= i 12))
       (spawn-fiber (lambda ()
                      (do ((j 0 (+ j 1))) ((= j 20))
                        (with-mutex m (let ((k n)) (spin 20000) (set! n (+ k 1))))))
                    #:parallel? #t)))
   #:hz 100000 #:parallelism 4 #:drain? #t)
  (display n)
  (newline))
