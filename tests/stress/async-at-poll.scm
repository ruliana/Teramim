;; An async that comes while the thread looks whether it is in a guard of
;; `dynamic-wind' must wait for the end of the guard, like any other
;; (tests/diff/async-in-guards.scm; interp/safepoint.rs, `poll_slow').
;; To see it: RVM_SCHEDULE=/100000000=own-gc, which sends every poll down the
;; slow path and collects nothing.  Prints (enter-again 0 0).
(use-modules (ice-9 threads))
(set-current-error-port (%make-void-port "w")) ; threads report each throw

(define (spin n) (let lp ((i 0)) (if (< i n) (lp (+ i 1)))))
(define identity (lambda (x) x))
(set! identity identity)

;; Threads that run BODY over and over, stopped at some moment: how many
;; leave MUTEX locked or COUNT other than 0.
(define-syntax-rule (left-behind stop mutex count body)
  (let lp ((round 0) (bad 0))
    (if (= round 16000)
        bad
        (let* ((mutex (make-mutex)) (count 0) (started #f)
               (thread (call-with-new-thread
                        (lambda ()
                          (catch 'stop
                            (lambda () (set! started #t) (let again () body (again)))
                            (lambda _ 'stopped))))))
          (let wait () (if (not started) (begin (yield) (wait))))
          (spin (random 3000))
          (stop thread)
          (join-thread thread)
          (lp (+ round 1) (if (and (not (mutex-locked? mutex)) (zero? count)) bad (+ bad 1)))))))
(define (interrupt thread) (system-async-mark (lambda () (throw 'stop)) thread))
(define-syntax-rule (check name mutex count body)
  (begin
    (display (list name (left-behind interrupt mutex count body) (left-behind cancel-thread mutex count body)))
    (newline)))

(check 'enter-again m n
       (let ((k #f) (times 0))
         (dynamic-wind (lambda () (set! n (+ n 1)) (identity 1))
                       (lambda () (call/cc (lambda (c) (set! k c))))
                       (lambda () (identity 3) (set! n (- n 1))))
         (set! times (+ times 1))
         (if (< times 3) (k #f))))

