;; GOOPS loaded and used inside a future that another thread runs.  What
;; the runtime keeps for every thread (the generics behind `equal?`, the
;; classes, call-site caches) must outlive the future's own heap.
(use-modules (ice-9 futures))
(define (in-future file)
  (let ((f (make-future
            (lambda ()
              (with-output-to-string
                (lambda ()
                  (save-module-excursion
                    (lambda ()
                      (set-current-module (make-fresh-user-module))
                      (load file)))))))))
    (usleep 100000)                     ; a worker takes it
    (touch f)))
(define texts (map in-future '("equal-instances.scm" "spec-tier.scm" "equal-instances.scm")))
(gc)
(write (map (lambda (t) (> (string-length t) 0)) texts)) (newline)
(write (string=? (car texts) (caddr texts))) (newline)
