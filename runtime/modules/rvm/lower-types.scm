;;; lower-types.scm -- type inference for the high-level primcalls rvm keeps.
;;; Loaded by (rvm lower).  `define-module' of an existing module makes it
;;; current without resetting it, so these forms expand and run inside
;;; it, where its private macros and tables are visible.
(define-module (language cps types))

;; (target-max-size-t/scm) can be a fraction ((2^48-1)/8 in 3.0.9); an
;; index or length range must stay integral (ash on it throws).
(define (scm-size-max) (floor (target-max-size-t/scm)))
(define-syntax-rule (&size-max x) (min (&max x) (scm-size-max)))
(define-syntax-rule (&index-max v) (1- (&size-max v)))
;; These replace Guile's inferrers of the same names, where it has them
;; (3.0.12 refuses a second registration).
(for-each (lambda (op) (hashq-remove! *type-inferrers* op))
          '(vector-ref vector-set! vector-length make-vector string-ref
            string-set! string-length car cdr))
(define-type-inferrer (vector-ref v idx result)
  (restrict! v &vector (1+ (&min/0 idx)) (scm-size-max))
  (restrict! idx &fixnum 0 (&index-max v))
  (define! result &all-types -inf.0 +inf.0))
(define-type-inferrer (vector-set! v idx val)
  (restrict! v &mutable-vector (1+ (&min/0 idx)) (scm-size-max))
  (restrict! idx &fixnum 0 (&index-max v)))
(define-type-inferrer (vector-length v result)
  (restrict! v &vector 0 (scm-size-max))
  (define! result &fixnum (&min/0 v) (&size-max v)))
(define-type-inferrer (make-vector n init result)
  (restrict! n &fixnum 0 (scm-size-max))
  (define! result &mutable-vector (&min/0 n) (&size-max n)))
(define-type-inferrer (string-ref s idx result)
  (restrict! s &string (1+ (&min/0 idx)) (scm-size-max))
  (restrict! idx &fixnum 0 (&index-max s))
  (define! result &char 0 #x10ffff))
(define-type-inferrer (string-set! s idx c)
  (restrict! s &string (1+ (&min/0 idx)) (scm-size-max))
  (restrict! idx &fixnum 0 (&index-max s))
  (restrict! c &char 0 #x10ffff))
(define-type-inferrer (string-length s result)
  (restrict! s &string 0 (scm-size-max))
  (define! result &fixnum (&min/0 s) (&size-max s)))
(define-type-inferrer (car p result)
  (restrict! p &pair -inf.0 +inf.0)
  (define! result &all-types -inf.0 +inf.0))
(define-type-inferrer (cdr p result)
  (restrict! p &pair -inf.0 +inf.0)
  (define! result &all-types -inf.0 +inf.0))

;; Guile 3.0.10 added inferrers for its own high-level primcalls.  Where
;; rvm's primcall of the same name takes other operands (allocate-vector
;; with a size operand or an immediate; struct-ref and struct-set! with
;; an index operand), there is no inferrer, as in 3.0.9: the result is
;; any type.
(for-each (lambda (op) (hashq-remove! *type-inferrers* op))
          '(allocate-vector struct-ref struct-set!))
