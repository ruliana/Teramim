;;; (teramim memoize) -- a procedure that remembers what it returned, and
;;; says so if that may be wrong (docs/manual.md, "Remembering results").

(define-module (teramim memoize)
  #:use-module (ice-9 atomic)
  #:use-module (rnrs bytevectors)
  #:use-module (teramim purity)
  #:export (memoize define/memoize))

(define (memoize f)
  "A procedure that returns what F returns, and calls F only once for equal
arguments.  The first call warns if F may do more than that, or may return
something else another time."
  (define results (make-hash-table))    ; key -> list of values
  (define (call . args)
    (let ((key (key-of args)))
      (cond ((not (plain? key)) (apply f args))
            ((hash-ref results key) => (lambda (found) (apply values found)))
            (else
             (call-with-values (lambda () (apply f args))
               (lambda found
                 (hash-set! results (copy key) found)
                 (apply values found)))))))
  ;; (Several threads may be in the first call at once: one of them asks.)
  (define asked (make-atomic-box #f))
  (define run
    (lambda args
      (set! run call)
      (let ((why (and (not (atomic-box-swap! asked #t)) (inconstancy f))))
        (when why
          (format (current-warning-port)
                  ";;; WARNING: memoize: not proven to return the same each time: ~A\n" why)))
      (apply call args)))
  (define memoized (lambda args (apply run args)))
  (set-procedure-property! memoized 'name (procedure-name f))
  (set-procedure-property! memoized 'documentation (procedure-documentation f))
  ;; To others, a call of it has the effects of a call of F: so a recursive
  ;; F is proven constant, and `map' runs it in parallel.
  (stand-in memoized (lambda args (apply f args))))

;; (define/memoize (NAME . FORMALS) BODY ...): as `define*', but remembers.
;; In BODY, NAME is the one that remembers; the `let' only names F.
(define-syntax-rule (define/memoize (name . formals) body ...)
  (define name (memoize (let ((name (lambda* formals body ...))) name))))

(define stand-in
  (if (defined? '%stand-in!)
      (module-ref (resolve-module '(guile)) '%stand-in!)
      (lambda (proc model) proc)))

;; One argument stands for itself, unless it looks like several.
(define (key-of args)
  (if (and (pair? args) (null? (cdr args)) (not (pair? (car args))) (not (null? (car args))))
      (car args)
      args))

;; Is X data that `equal?' compares by what it holds, and that `copy' can
;; keep from changing?  Of records, tables and ports only the caller knows
;; when two are the same; data of more than MANY parts costs more to
;; compare than it is likely to save, and may be circular.
(define many 10000)
(define (plain? x)
  (let walk ((x x) (room many) (k (lambda (room) #t)))
    (cond ((zero? room) #f)
          ((pair? x) (walk (car x) (- room 1) (lambda (room) (walk (cdr x) room k))))
          ((vector? x)
           (let next ((i 0) (room room))
             (cond ((= i (vector-length x)) (k room))
                   ((zero? room) #f)
                   (else (walk (vector-ref x i) (- room 1) (lambda (room) (next (+ i 1) room)))))))
          ((or (number? x) (symbol? x) (string? x) (char? x) (boolean? x) (null? x)
               (keyword? x) (procedure? x) (bytevector? x) (unspecified? x) (eof-object? x))
           (k room))
          (else #f))))

;; Its pairs, vectors and strings are the caller's, who may change them.
(define (copy x)
  (cond ((pair? x) (cons (copy (car x)) (copy (cdr x))))
        ((vector? x) (list->vector (map copy (vector->list x))))
        ((string? x) (string-copy x))
        ((bytevector? x) (bytevector-copy x))
        (else x)))
