;;; A weak table keeps what it holds strongly until the collection after the
;;; one that found the other side dead.  Libraries count on it for objects
;;; of C that use one another: Guile-Git's commits are freed before their
;;; repository.  The objects here are C streams to one file; the finalizer,
;;; `fclose', writes what each has in its buffer.
(use-modules (system foreign) (ice-9 threads) (ice-9 textual-ports))

(define (c-function name . arguments)
  (pointer->procedure '* (dynamic-func name (dynamic-link)) arguments))
(define fopen (c-function "fopen" '* '*))
(define fputs (c-function "fputs" '* '*))
(define fclose (dynamic-func "fclose" (dynamic-link)))

(define file (let* ((port (mkstemp "/tmp/finalizer-owner-XXXXXX")) (name (port-filename port)))
               (close-port port)
               name))
(define (c-object name)
  (let ((stream (fopen (string->pointer file) (string->pointer "a"))))
    (fputs (string->pointer name) stream)
    (set-pointer-finalizer! stream fclose)
    stream))

(define-wrapped-pointer-type <repository> repository? wrap-repository unwrap-repository
  (lambda (r port) (display "#<repository>" port)))
(define-wrapped-pointer-type <commit> commit? wrap-commit unwrap-commit
  (lambda (c port) (display "#<commit>" port)))
(define owners (make-weak-key-hash-table))

;; In a thread of its own, whose stack is gone afterwards: Guile's collector
;; takes what looks like an address there for one.
(join-thread
 (call-with-new-thread
  (lambda ()
    (let* ((repository (wrap-repository (c-object "repository\n")))
           (commit (wrap-commit (c-object "commit\n"))))
      (hashq-set! owners commit repository)
      #t))))

(define (finalized) (call-with-input-file file get-string-all))
(let lp ((i 0))
  (when (and (< i 200) (< (string-length (finalized)) 18))
    (gc)
    (usleep 10000)                      ; Guile's finalizers have a thread
    (lp (1+ i))))
(display (finalized))
(write (hash-count (const #t) owners))
(newline)
(delete-file file)
