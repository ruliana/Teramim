;;; lower-effects.scm -- effects of the high-level primcalls rvm keeps.
;;; Loaded by (rvm lower).  `define-module' of an existing module makes it
;;; current without resetting it, so these forms expand and run inside
;;; it, where its private macros and tables are visible.
;;; An access at a constant index names its field (`param'): stores to
;;; other fields do not clobber it, so CSE forwards each store of a
;;; fresh object to the later read of the same field.
(define-module (language cps effects-analysis))

(define-primitive-effects
    ((car p)                        (&read-field &pair 0)      &type-check)
    ((cdr p)                        (&read-field &pair 1)      &type-check)
    ((set-car! p x)                 (&write-field &pair 0)     &type-check)
    ((set-cdr! p x)                 (&write-field &pair 1)     &type-check)
    ((cons a b)                     (&allocate &pair))
    ((box v)                        (&allocate &box))
    ((%box-ref b)                   (&read-object &box)        &type-check)
    ((%box-set! b v)                (&write-object &box)       &type-check)
    ((box-ref b)                    (&read-object &box)        &type-check)
    ((box-set! b v)                 (&write-object &box)       &type-check)
    ((vector-length v)              &type-check)
    ((vector-ref v i)               (&read-object &vector)     &type-check)
    ((vector-set! v i x)            (&write-object &vector)    &type-check)
    ((allocate-vector)              (&allocate &vector))
    ((make-vector n x)              (&allocate &vector)        &type-check)
    ((make-vector/immediate x)      (&allocate &vector))
    ((allocate-struct vtable)       (&allocate &struct)        &type-check)
    ((struct-vtable s)              &type-check)
    ((struct-ref s i)               (&read-object &struct)     &type-check)
    ((struct-set! s i x)            (&write-object &struct)    &type-check)
    ((string-length s)              &type-check)
    ((string-ref s i)               (&read-object &string)     &type-check)
    ((string-set! s i c)            (&write-object &string)    &type-check)
    ((integer->char i)              &type-check)
    ((char->integer c)              &type-check))

(define-primitive-effects* param
    ((vector-ref/immediate v)       (&read-field &vector param) &type-check)
    ((vector-set!/immediate v x)    (&write-field &vector param) &type-check)
    ((vector-init! v x)             (&write-field &vector param))
    ((struct-init! s x)             (&write-field &struct param))
    ((struct-ref/immediate s)       (&read-field &struct param) &type-check)
    ((struct-set!/immediate s x)    (&write-field &struct param) &type-check))
