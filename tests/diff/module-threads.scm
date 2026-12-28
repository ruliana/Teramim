;; The first use of a name of a loaded module does not wait for a module that
;; another thread loads: that load may wait for this thread, and in a guard of
;; `dynamic-wind' a wait lets asyncs in.  (Guile waits: docs/guile-bugs.md, G67.)
(use-modules (ice-9 threads))
(add-to-load-path "tests/diff/aux")

(let ((m (resolve-interface '(starts-threads))))
  (display (map (lambda (name) (module-ref m name)) '(answer answers sums)))
  (newline))

;; THUNK runs while this thread loads, as far as others can tell.
(define (loading thunk) ((@@ (guile) call-with-module-autoload-lock) thunk))

(define (left-locked? make-body)
  (let* ((m (make-mutex)) (state (make-vector 2 #f))
         (thread (call-with-new-thread
                  (lambda () (catch 'stop (make-body m state) (lambda _ 'stopped))))))
    (let wait () (if (not (vector-ref state 0)) (begin (yield) (wait))))
    (loading (lambda ()
               (vector-set! state 1 #t)
               (usleep 50000)
               (system-async-mark (lambda () (throw 'stop)) thread)
               (usleep 50000)))
    (join-thread thread)
    (mutex-locked? m)))
(define-syntax-rule (body m state)
  (lambda ()
    (with-mutex m
      (vector-set! state 0 #t)
      (let wait () (if (not (vector-ref state 1)) (begin (yield) (wait)))))))
(display (list 'compiled (left-locked? (lambda (m state) (body m state)))
               'evaluated (left-locked?
                           (primitive-eval
                            '(lambda (m state)
                               (lambda ()
                                 (with-mutex m
                                   (vector-set! state 0 #t)
                                   (let wait () (if (not (vector-ref state 1)) (begin (yield) (wait)))))))))))
(newline)
;; Whatever a program says that it loads, a name is still found, and a module
;; with a number in its name.
(autoload-in-progress! #(1) #\a)
(define-module* '(numbered 1))
(display (join-thread (call-with-new-thread
                       (lambda ()
                         (primitive-eval '(with-mutex (make-mutex)
                                            (module-name (resolve-module '(numbered 1)))))))))
(newline)
