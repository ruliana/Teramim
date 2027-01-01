;;; Functions of libguile that libraries written in Scheme call through the
;;; FFI: Guile-Git and guile-lzlib tell the collector about memory that C
;;; allocated, Guix and the Shepherd turn automatic finalization off around a
;;; fork.
(use-modules (system foreign))

(define register-allocation
  (pointer->procedure void
                      (dynamic-pointer "scm_gc_register_allocation" (dynamic-link))
                      (list size_t)))

(define collections (assq-ref (gc-stats) 'gc-times))
(do ((i 0 (1+ i))) ((= i 1000))
  (register-allocation (expt 2 20)))
(write (< collections (assq-ref (gc-stats) 'gc-times)))
(newline)

(define enable-finalization!
  (pointer->procedure int
                      (dynamic-func "scm_set_automatic_finalization_enabled" (dynamic-link))
                      (list int)))
(write (map enable-finalization! '(0 0 1 1)))
(newline)

;; What neither has is an error that can be caught.
(write (catch #t
         (lambda () (dynamic-func "scm_no_such_function" (dynamic-link)))
         (lambda (key . args) key)))
(newline)
