;; An async that throws (`cancel-thread' does) never lands in the middle of a
;; guard of `dynamic-wind': what the first one does, the second undoes.
;; Only where a guard waits is it let in.  (Guile: docs/guile-bugs.md, G65.)
(use-modules (ice-9 threads))
(set-current-error-port (%make-void-port "w")) ; threads report each throw

(define (spin n) (let lp ((i 0)) (if (< i n) (lp (+ i 1)))))
(define identity (lambda (x) x))
(set! identity identity)

;; Threads that run BODY over and over, stopped at some moment: how many
;; leave MUTEX locked or COUNT other than 0.
(define-syntax-rule (left-behind stop mutex count body)
  (let lp ((round 0) (bad 0))
    (if (= round 300)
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

(check 'with-mutex m n (with-mutex m (getpid)))
(check 'module-reference m n
       (dynamic-wind (lambda () ((@ (ice-9 threads) lock-mutex) m))
                     (lambda () (getpid))
                     (lambda () ((@ (ice-9 threads) unlock-mutex) m))))
(check 'calls-in-guards m n
       (dynamic-wind (lambda () (set! n (identity (+ n 1))) (identity 1))
                     (lambda () (identity 2))
                     (lambda () (identity 3) (spin 20) (set! n (identity (- n 1))))))
(check 'procedures m n
       (apply dynamic-wind (list (lambda () (identity 1) (set! n (+ n 1)) (identity 1))
                                 (lambda () (identity 2))
                                 (lambda () (identity 3) (set! n (- n 1))))))
(check 'exit-by-a-throw m n
       (catch 'out
         (lambda ()
           (dynamic-wind (lambda () (set! n (+ n 1)) (identity 1))
                         (lambda () (throw 'out))
                         (lambda () (identity 3) (set! n (- n 1)))))
         (lambda _ #f)))
(check 'enter-again m n
       (let ((k #f) (times 0))
         (dynamic-wind (lambda () (set! n (+ n 1)) (identity 1))
                       (lambda () (call/cc (lambda (c) (set! k c))))
                       (lambda () (identity 3) (set! n (- n 1))))
         (set! times (+ times 1))
         (if (< times 3) (k #f))))

;; A guard that waits can be interrupted.
(define (stopped-in guard)
  (let* ((state 'before)
         (thread (call-with-new-thread
                  (lambda ()
                    (catch 'stop
                      (lambda () (dynamic-wind guard (lambda () (set! state 'inside)) (lambda () (set! state 'after))))
                      (lambda _ state))))))
    (usleep 50000)
    (interrupt thread)
    (join-thread thread (+ (current-time) 20) 'still-waiting)))
(define held (make-mutex))
(lock-mutex held)
(display (list (stopped-in (lambda () (lock-mutex held)))
               (stopped-in (lambda () (sleep 100)))
               (stopped-in (lambda () (wait-condition-variable (make-condition-variable) (let ((m (make-mutex))) (lock-mutex m) m))))))
(newline)

;; What waited runs right after the guard, inside what it guards.
(define events '())
(define (note x) (set! events (cons x events)))
(define self (current-thread))
(define (mark)
  (define marked #f)
  (call-with-new-thread (lambda () (system-async-mark (lambda () (note 'async)) self) (set! marked #t)))
  (let wait () (if (not marked) (begin (yield) (wait)))))
(dynamic-wind (lambda () (note 'in) (mark) (spin 1000) (note 'in-done))
              (lambda () (spin 1000) (note 'body))
              (lambda () (note 'out) (mark) (spin 1000) (note 'out-done)))
(spin 1000)
(display (reverse events))
(newline)
