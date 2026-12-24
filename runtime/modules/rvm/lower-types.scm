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
;; an index operand), rvm's own inferrer or none, as in 3.0.9.  `cons'
;; is defined again below.
(for-each (lambda (op) (hashq-remove! *type-inferrers* op))
          '(allocate-vector struct-ref struct-set! cons))

;; Fresh objects: their type, and a vector's exact length, so that
;; type-fold turns `vector-length' of one into a constant.
(define-type-inferrer (cons a b result)
  (define! result &pair -inf.0 +inf.0))
(define-type-inferrer/param (allocate-vector size result)
  (define! result &mutable-vector size size))
(define-type-inferrer/param (make-vector/immediate size init result)
  (define! result &mutable-vector size size))

;; Accesses whose type checks inference proves: the check cannot fail,
;; so DCE may drop an unused access and the object it reads.
(define-simple-type-checker (car &pair))
(define-simple-type-checker (cdr &pair))
(define-type-checker (vector-length v)
  (check-type v &vector 0 (scm-size-max)))
(define-type-checker (vector-ref v idx)
  (and (check-type v &vector 0 (scm-size-max))
       (check-type idx &fixnum 0 (1- (&min v)))))
(define-type-checker/param (vector-ref/immediate idx v)
  (and (check-type v &vector 0 (scm-size-max))
       (< idx (&min v))))

;; A range is made of integers and infinities: `constant-type' rounds
;; those of a fraction or a flonum outwards, and the inferrers of `ash',
;; `logand' and the like compute on them as integers.  Guile takes the
;; constant itself in the first three (docs/guile-bugs.md, G45); take its
;; range, as `add' and `sub' do.  Its `fneg' makes the range inexact.
(for-each (lambda (op) (hashq-remove! *type-inferrers* op))
          '(add/immediate sub/immediate load-f64 fneg))
(define-type-inferrer/param (add/immediate param a result)
  (let ((b (constant-type-entry param)))
    (define-binary-result! (&type a) (type-entry-type b) result #t
      (+ (&min a) (type-entry-min b))
      (+ (&max a) (type-entry-max b)))))
(define-type-inferrer/param (sub/immediate param a result)
  (let ((b (constant-type-entry param)))
    (define-binary-result! (&type a) (type-entry-type b) result #t
      (- (&min a) (type-entry-max b))
      (- (&max a) (type-entry-min b)))))
(define-type-inferrer/param (load-f64 param result)
  (let ((b (constant-type-entry param)))
    (define! result &f64 (type-entry-min b) (type-entry-max b))))
(define-type-inferrer (fneg a result)
  (define! result &f64 (- (&max a)) (- (&min a))))

;; Guile's take the root of a range's upper end, and fail to compile when
;; that is negative (docs/guile-bugs.md, G58): the range of a branch that
;; is not taken, such as (if (>= t 0) (sqrt t)) while t is known to be -1.
(for-each (lambda (op) (hashq-remove! *type-inferrers* op)) '(sqrt fsqrt))
(define (sqrt-max max)
  (if (or (inf? max) (negative? max))
      +inf.0
      (call-with-values (lambda () (exact-integer-sqrt max))
        (lambda (s r) (if (zero? r) s (+ s 1))))))
(define-type-inferrer (sqrt x result)
  (let ((type (&type x)))
    (if (and (zero? (logand type &complex)) (>= (&min x) 0))
        (define! result (logior type &flonum)
          (exact-integer-sqrt (&min x)) (sqrt-max (&max x)))
        (define! result (logior type &flonum &complex) -inf.0 +inf.0))))
(define-type-inferrer (fsqrt x result)
  (define! result &f64
    (exact-integer-sqrt (max (&min x) 0)) (sqrt-max (&max x))))
