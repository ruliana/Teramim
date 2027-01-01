;; What an async throws while a name is looked up is not lost, also where a
;; module autoloads another one.  (Guile: docs/guile-bugs.md, G73.)
(use-modules (ice-9 threads))
(set-current-error-port (%make-void-port "w")) ; threads report each throw
(current-warning-port (%make-void-port "w"))

(define (spin n) (let lp ((i 0)) (if (< i n) (lp (+ i 1)))))
;; How many of 300 threads that look up NAME in MODULE go on after the throw.
(define (lost module)
  (let lp ((round 0) (lost 0))
    (if (= round 300)
        lost
        (let* ((state 'before)
               (sent? #f)
               (thread (call-with-new-thread
                        (lambda ()
                          (catch 'stop
                            (lambda ()
                              (set! state 'looking)
                              (let again ((left 1000))
                                (module-variable module 'not-there)
                                (if (> left 0)
                                    (again (if sent? (- left 1) left))
                                    (set! state 'lost))))
                            (lambda _ (set! state 'stopped)))))))
          (let wait () (if (eq? state 'before) (begin (yield) (wait))))
          (spin (random 3000))
          (system-async-mark (lambda () (throw 'stop)) thread)
          (set! sent? #t)
          (join-thread thread)
          (lp (+ round 1) (if (eq? state 'lost) (+ lost 1) lost))))))

(define autoloads (make-fresh-user-module))
(module-autoload! autoloads '(ice-9 q) '(make-q))
(display (list 'autoload (lost autoloads) 'guile-user (lost (resolve-module '(guile-user)))))
(newline)
;; The names it offers are there.
(display (procedure? (module-ref autoloads 'make-q)))
(newline)
;; What is not a list of names offers nothing, and other names are found.
(define odd (make-fresh-user-module))
(module-autoload! odd '(ice-9 q) 63)
(display (list (module-variable odd 'not-there) (procedure? (module-ref odd 'car))))
(newline)
