;; Threads that load different modules do not wait for each other, and who
;; loads a module may wait for them.  (Guile has one lock for all modules, and
;; hangs: docs/guile-bugs.md, G67.)
(use-modules (ice-9 threads) (ice-9 atomic))
(add-to-load-path "tests/diff/aux")
(define (get module name) (module-ref (resolve-interface module) name))
(define-syntax-rule (thread e) (call-with-new-thread (lambda () e)))
(define (show . x) (write x) (newline))

(show 'waits-for-a-thread (get '(uses-thread) 'found))

;; A mutex is held around one load, and the other load wants it.
(let* ((shared (get '(shared-mutex) 'shared))
       (wanted (get '(shared-mutex) 'wanted)))
  (lock-mutex shared)
  (let ((other (thread (get '(wants-mutex) 'got))))
    ;; (Another copy of this program may have loaded it.)
    (let wait ((n 500))
      (if (not (or (atomic-box-ref wanted) (zero? n))) (begin (usleep 10000) (wait (- n 1)))))
    (let ((mine (get '(other-small-module) 'small)))
      (unlock-mutex shared)
      (show 'around-a-mutex mine (join-thread other)))))

;; One thread loads a module, and the others see all of it.
(let ((all (map (lambda (_) (thread (get '(slow-module) 'last-name))) (iota 6))))
  (show 'once (map join-thread all) (module-ref (resolve-module '(shared-mutex)) 'loads)))

;; Two that import each other: both end, and both modules are whole then.
(let ((a (thread (get '(circle-a) 'from-a)))
      (b (thread (get '(circle-b) 'from-b))))
  (show 'import-each-other ((join-thread a)) ((join-thread b))))

;; A module that does not load leaves nothing locked.  (Who comes second finds
;; what there is of it, as in Guile.)
(define (try) (catch #t (lambda () (resolve-interface '(broken-module))) (lambda _ #f)) 'ended)
(show 'broken (map join-thread (list (thread (try)) (thread (try)) (thread (try)))) (try))
