;; rvm only (expected output in system-base-types.scm.expected): Guile's
;; (system base types) decodes libguile's object layout by reading
;; memory, which segfaulted on Teramim objects (Guile's types.test).
;; Its interface is here; scm->object raises.
(use-modules (system base types) (system foreign))
(for-each
 (lambda (obj)
   (display (catch 'misc-error
              (lambda () (scm->object (object-address obj)))
              (lambda (key who fmt args . _) (apply format #f fmt args))))
   (newline))
 (list 42 "string" '(1 2) (vector 1 2 3) (make-pointer 123)))
;; A back-end of the caller's own is used as given.
(let ((b (memory-backend (lambda (address) (* 2 address)) #f #f)))
  (display (list (memory-backend? b) (dereference-word b 21) (type-number->name b 'smob 1)
                 (= %word-size (sizeof '*)))))
(newline)
