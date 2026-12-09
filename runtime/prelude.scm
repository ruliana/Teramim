;;; prelude.scm -- procedures that take Scheme callbacks are written in
;;; Scheme so no Rust frame sits between Scheme frames.

(define (map f l . ls)
  (if (null? ls)
      (let lp ((l l))
        (if (null? l) '() (let ((x (f (car l)))) (cons x (lp (cdr l))))))
      (let lp ((ls (cons l ls)))
        (if (memq '() ls)
            '()
            (let ((x (apply f (let cars ((ls ls)) (if (null? ls) '() (cons (car (car ls)) (cars (cdr ls))))))))
              (cons x (lp (let cdrs ((ls ls)) (if (null? ls) '() (cons (cdr (car ls)) (cdrs (cdr ls))))))))))))

(define (for-each f l . ls)
  (if (null? ls)
      (let lp ((l l))
        (if (null? l) (if #f #f) (begin (f (car l)) (lp (cdr l)))))
      (let lp ((ls (cons l ls)))
        (if (memq '() ls)
            (if #f #f)
            (begin
              (apply f (let cars ((ls ls)) (if (null? ls) '() (cons (car (car ls)) (cars (cdr ls))))))
              (lp (let cdrs ((ls ls)) (if (null? ls) '() (cons (cdr (car ls)) (cdrs (cdr ls)))))))))))

;; First-class call-with-values.  The body refers to Guile's primitive
;; explicitly, which the compiler open-codes; a plain reference would be
;; this very definition once the whole program is one compilation unit.
(define (call-with-values producer consumer)
  ((@ (guile) call-with-values) producer (lambda args (apply consumer args))))


;;; ------------------------------------------------------------------
;;; Control (M2.2). The VM's control primitives only move stack words and
;;; dynamic-stack entries; everything that calls Scheme (winders,
;;; unwinders, handlers) is here. Names with % are internal.

;; A resumed capture point runs on the reinstated stack: enter the
;; continuation's dynamic-stack entries again, each after its winder (a
;; winder that throws is inside the entries entered before it).
(define (%finish-resume r)
  (let* ((k (%resumed-continuation r)) (n (%cont-entries k)))
    (let lp ((i (%resumed-start r)))
      (if (< i n)
          (begin
            (let ((w (%cont-winder k i)))
              (if w (w)))
            (%cont-push! r i)
            (lp (+ i 1)))))
    (apply values (%resumed-values r))))

;; Pop dynamic-stack entries down to DEPTH, running unwinders.
(define (%unwind-to-depth depth)
  (let lp ()
    (if (> (%dynstack-depth) depth)
        (let ((u (%dynstack-pop!)))
          (if u (u))
          (lp)))))

(define (abort-to-prompt tag . args)
  (let ((idx (%prompt-index tag)))
    (if (not idx)
        (throw 'misc-error "abort-to-prompt" "Abort to unknown prompt" '() #f))
    (let ((k (if (%prompt-escape? idx) #f (%capture-delimited idx))))
      (if (%resumed? k)
          (%finish-resume k)
          (begin
            (%unwind-to-depth (+ idx 1))
            (apply %abort idx k args))))))

(define (call-with-current-continuation f)
  (let ((k (%capture-full)))
    (if (%resumed? k)
        (%finish-resume k)
        (f k))))
(define call/cc call-with-current-continuation)

;; Applying a continuation object.  Full continuations unwind to the
;; common dynamic-stack prefix first.
(define (%continuation-apply k . vals)
  (let ((common (%cont-common k)))
    (if common (%unwind-to-depth common))
    (%resume k (%make-resumed vals k (or common 0)))))

(define %default-prompt-tag (make-prompt-tag 'default))
(define (default-prompt-tag) %default-prompt-tag)

(define (make-parameter init . conv)
  (let* ((converter (if (pair? conv) (car conv) (lambda (x) x)))
         (fluid (make-fluid (converter init))))
    (%make-parameter
     (case-lambda
       (() (fluid-ref fluid))
       ((x) (fluid-set! fluid (converter x))))
     fluid
     converter)))
(define (parameter? x) (%parameter? x))

;;; Exceptions. Handlers live in a fluid, innermost first. An entry is
;;; #(handler proc #f), #(unwind tag #t) or #(catch tag key).
(define %exception-handlers (make-fluid '()))
;; While a handler runs: the handlers outside it. As in Guile, a raise
;; inside a handler goes to these, even past handlers installed inside it.
(define %active-exception-handlers (make-fluid #f))

(define (%kw-arg opts kw)
  (let lp ((o opts))
    (cond ((or (null? o) (null? (cdr o))) #f)
          ((eq? (car o) kw) (cadr o))
          (else (lp (cddr o))))))

(define (raise-exception obj . opts)
  (let ((continuable? (%kw-arg opts #:continuable?)))
    (let lp ((hs (or (fluid-ref %active-exception-handlers)
                     (fluid-ref %exception-handlers))))
      (if (null? hs)
          ;; Uncaught: like Guile's top level, unwind (running
          ;; unwinders) before reporting and exiting.
          (begin (%unwind-to-depth 0) (%exit-uncaught obj))
          (let* ((h (car hs)) (kind (vector-ref h 0)))
            (cond
             ((eq? kind 'catch)
              (let ((key (vector-ref h 2)))
                (if (or (eq? key #t) (eq? key (%exn-key obj)))
                    (abort-to-prompt (vector-ref h 1) obj)
                    (lp (cdr hs)))))
             ((eq? kind 'unwind)
              (abort-to-prompt (vector-ref h 1) obj))
             (else
              (with-fluids ((%active-exception-handlers (cdr hs)))
                (if continuable?
                    ((vector-ref h 1) obj)
                    (begin
                      ((vector-ref h 1) obj)
                      (raise-exception
                       (%make-throw 'non-continuable
                                    (list #f "Exception handler returned for a non-continuable exception" '() #f)))))))))))))

(define (raise-continuable obj) (raise-exception obj #:continuable? #t))

(define (with-exception-handler handler thunk . opts)
  (if (%kw-arg opts #:unwind?)
      (let ((tag (make-prompt-tag 'handler)))
        (call-with-prompt tag
          (lambda ()
            (with-fluids ((%exception-handlers
                           (cons (vector 'unwind tag #t) (fluid-ref %exception-handlers))))
              (thunk)))
          (lambda (k exn) (handler exn))))
      (with-fluids ((%exception-handlers
                     (cons (vector 'handler handler #f) (fluid-ref %exception-handlers))))
        (thunk))))

(define (catch key thunk handler . pre-unwind)
  (let ((tag (make-prompt-tag 'catch)))
    (call-with-prompt tag
      (lambda ()
        (with-fluids ((%exception-handlers
                       (cons (vector 'catch tag key) (fluid-ref %exception-handlers))))
          (thunk)))
      (lambda (k exn) (apply handler (%exn-key exn) (%exn-args exn))))))

(define (throw key . args) (raise-exception (%make-throw key args)))
(define (error msg . args)
  (raise-exception
   (%make-throw 'misc-error
                (list #f
                      (let lp ((a args) (s "~A"))
                        (if (null? a) s (lp (cdr a) (string-append s " ~S"))))
                      (cons msg args)
                      #f))))
