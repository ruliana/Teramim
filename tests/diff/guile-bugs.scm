;;; Confirmed Guile bugs that Teramim fixes (docs/guile-bugs.md).  The
;;; expected output is written by hand: stock Guile fails these.
(use-modules (ice-9 threads) (rnrs bytevectors))

(define (caught thunk)
  (catch #t thunk (lambda (key . args) (cons key args))))

;; G4: `error' throws the evaluator's arguments in compiled code too.
(write (caught (lambda () (error "bad" 1)))) (newline)
(write (caught (lambda () (error "bad ~a" 1)))) (newline)
(write (caught (lambda () (error 'sym "bad" 1)))) (newline)
(write (caught (lambda () (error "bad")))) (newline)

;; G5: folding `floor' of `floor' of a negative flonum constant.
(write (floor (floor -256.0))) (newline)

;; G10: a call to a `case-lambda' with no clause, inside a procedure.
(define (no-clause) ((case-lambda) 1))
(write (car (caught no-clause))) (newline)

;; G13: after `join-thread' the thread has exited.
(write (let lp ((i 0) (early 0))
         (if (= i 500)
             early
             (let ((thread (call-with-new-thread (lambda () i))))
               (join-thread thread)
               (lp (+ i 1) (if (thread-exited? thread) early (+ early 1)))))))
(newline)
(write (join-thread (call-with-new-thread (lambda () (sleep 1) 'late)) 0 'timed-out))
(newline)

;; G19: one past the largest value of a 20-byte signed integer.
(write (car (caught (lambda ()
                      (bytevector-sint-set! (make-bytevector 20) 0 (expt 2 159)
                                            (endianness big) 20)
                      'no-error))))
(newline)
