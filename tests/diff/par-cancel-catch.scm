;;; As par-cancel.scm, for a function that catches everything itself: the
;;; cancel of a chunk must end it all the same, whatever handlers, unwind
;;; guards and prompts it has around it (docs/architecture.md 10.5).
(import (rnrs base))

(define (spin k) (spin (+ k 1)))
(define (stubborn i)
  (case (modulo i 5)
    ((0) (catch #t (lambda () (spin 0)) (lambda args (stubborn i))))
    ((1) (with-exception-handler (lambda (e) (stubborn i)) (lambda () (spin 0)) #:unwind? #t))
    ((2) (false-if-exception (spin 0)) (stubborn i))
    ((3) (with-throw-handler #t (lambda () (spin 0)) (lambda args (stubborn i))))
    (else (let ((tag (make-prompt-tag)))
            (call-with-prompt tag
              (lambda () (catch #t (lambda () (spin 0)) (lambda args (abort-to-prompt tag))))
              (lambda (k) (stubborn i)))))))
(define (f i)
  (cond ((< i 2) (let wait ((k 0)) (if (< k 3000000) (wait (+ k 1)) (if (= i 0) i (car i)))))
        ((> i 500) (stubborn i))
        (else i)))

(define (go)
  (catch #t
    (lambda () (vector-map f (list->vector (iota 1000))))
    (lambda (key . args) key)))
(display (go))
(newline)
(display (go))
(newline)

(define (cpu)
  (exact->inexact (/ (tms:utime (times)) internal-time-units-per-second)))
(define c0 (cpu))
(sleep 1)
(display (if (< (- (cpu) c0) 0.5) "workers idle" "workers still busy"))
(newline)
