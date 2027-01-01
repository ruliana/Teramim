;; Threads that wait for each other's mutexes: the last one gets an error, as
;; one does that locks its own mutex twice.  (Guile hangs.)
(use-modules (ice-9 threads))
(define (show . x) (write x) (newline))
(define-syntax-rule (or-message e)
  (catch 'misc-error (lambda () e) (lambda (key who message . _) message)))

;; N threads in a circle, each with a mutex of its own, which then lock NEXT.
(define (circle n next)
  (let* ((mutexes (list->vector (map (lambda (_) (make-mutex)) (iota n))))
         (m (make-mutex)) (c (make-condition-variable)) (ready 0)
         (threads
          (map (lambda (i)
                 (call-with-new-thread
                  (lambda ()
                    (or-message
                     (with-mutex (vector-ref mutexes i)
                       (with-mutex m
                         (set! ready (+ ready 1))
                         (broadcast-condition-variable c)
                         (let wait ()
                           (if (< ready n) (begin (wait-condition-variable c m) (wait)))))
                       (next (vector-ref mutexes (modulo (+ i 1) n))))))))
               (iota n))))
    (sort (map (lambda (t) (let ((v (join-thread t))) (if (string? v) v (symbol->string v)))) threads)
          string<?)))
(define (plain m) (with-mutex m 'ok))
(for-each (lambda (n) (show n (circle n plain))) '(2 3 6))
(show 1 (or-message (let ((m (make-mutex))) (with-mutex m (with-mutex m 'ok)))))

;; With a limit the wait ends by itself: no error.
(define (limited m)
  (if (lock-mutex m (+ (current-time) 1)) (unlock-mutex m))
  'no-error)
(show 'limit (circle 2 limited))

;; Threads that lock in one order never wait in a circle, and never get it.
(define order (list->vector (map (lambda (_) (make-mutex)) (iota 5))))
(define (worker seed)
  (lambda ()
    (let lp ((k 0) (x seed))
      (if (= k 3000)
          'ok
          (let ((i (modulo x 4)))
            (with-mutex (vector-ref order i)
              (with-mutex (vector-ref order (+ i 1 (modulo (quotient x 7) (- 4 i)))) k))
            (lp (+ k 1) (modulo (+ (* x 1103515245) 12345) 2147483648)))))))
(show 'in-order
      (map join-thread (map (lambda (i) (let ((f (worker i))) (call-with-new-thread (lambda () (or-message (f)))))) (iota 6))))
