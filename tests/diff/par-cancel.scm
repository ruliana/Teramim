;;; A pure vector-map whose element 1 raises after a while and whose
;;; elements above 500 never finish. Sequentially (Guile) element 1
;;; raises before the others start. In parallel (element 0 takes long
;;; enough for that) the never-finishing elements are already running on
;;; workers when element 1 raises: the cancel must interrupt them (an
;;; async to each worker), not wait for them, and the workers must go idle.
(import (rnrs base))

(define (f i)
  (cond ((< i 2) (let wait ((k 0)) (if (< k 30000000) (wait (+ k 1)) (if (= i 0) i (car i)))))
        ((> i 500) (let spin ((k 0)) (spin (+ k 1))))
        (else i)))

(display (catch #t
           (lambda () (vector-map f (list->vector (iota 1000))))
           (lambda (key . args) key)))
(newline)

(define (cpu)
  (exact->inexact (/ (tms:utime (times)) internal-time-units-per-second)))
(define c0 (cpu))
(sleep 1)
(display (if (< (- (cpu) c0) 0.5) "workers idle" "workers still busy"))
(newline)
