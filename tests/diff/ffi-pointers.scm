;;; Pointer addresses cover all 64 bits (guile-sqlite3 makes
;;; SQLITE_TRANSIENT as (make-pointer (- (expt 2 64) 1))).
(use-modules (system foreign))

(define (try thunk)
  (catch #t thunk (lambda (key . args) key)))

(for-each
 (lambda (n)
   (write (try (lambda () (pointer-address (make-pointer n)))))
   (newline))
 (list 0 1 (- (expt 2 62) 1) (expt 2 62) (expt 2 63) (- (expt 2 64) 1) (expt 2 64) -1 1.0 'a))
(write (make-pointer (- (expt 2 64) 1)))
(newline)
(write (equal? (make-pointer (expt 2 63)) (make-pointer (expt 2 63))))
(newline)
