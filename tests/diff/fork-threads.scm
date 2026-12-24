;; Two threads that fork at the same time, while others get their
;; procedures compiled: each fork stops the others and none waits for a
;; lock that the fork holds.  (Guile leaves this unspecified, so the
;; output is in the .expected file.)
(use-modules (ice-9 threads))

(define done #f)
(define (busy)
  (let lp ((i 0))
    (unless done
      ;; A fresh procedure each time, which gets hot.
      (let ((f (eval `(lambda (n) (let lp ((n n) (s ,i)) (if (zero? n) s (lp (- n 1) (+ s 1)))))
                     (current-module))))
        (f 1000)
        (lp (+ i 1))))))
(define (fork-and-wait)
  (let ((pid (primitive-fork)))
    (if (zero? pid)
        (primitive-_exit 0)
        (status:exit-val (cdr (waitpid pid))))))

(define helpers (map (lambda (_) (call-with-new-thread busy)) (iota 2)))
(define forkers
  (map (lambda (_)
         (call-with-new-thread
          (lambda () (let lp ((i 0) (s 0)) (if (= i 50) s (lp (+ i 1) (+ s (fork-and-wait))))))))
       (iota 2)))
(display (map join-thread forkers))
(set! done #t)
(for-each join-thread helpers)
(newline)
