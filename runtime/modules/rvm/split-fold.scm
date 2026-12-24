;;; split-fold.scm -- (fold (lambda (x acc) BODY) INIT LIST) for several
;;; cores (docs/architecture.md 10.6).
;;;
;;; A fold cannot run its calls out of order: each needs the result of the
;;; one before.  Often most of BODY does not: in (+ (price x) acc) only
;;; the sum does.  This pass cuts BODY in two:
;;;
;;;   early, of x:         what BODY always computes without looking at acc
;;;   late, of x, s, acc:  the rest, S being what early returned
;;;
;;; and calls (%fold/auto fold f early late INIT LIST), in the kernel.
;;; It folds with F, the lambda as written, and goes over to early (in
;;; parallel) and late (in order) when the fold turns out long and F pure.
;;; The late parts run in the order of the list, so F need not be
;;; associative, and a sum of floating-point numbers stays the same.
;;;
;;; What runs after a test that looks at acc is late: BODY may not get
;;; there.  So is what costs less than handing it over: early keeps only
;;; what calls a procedure.
(define-module (rvm split-fold)
  #:use-module (language tree-il)
  #:use-module (ice-9 match)
  #:use-module ((srfi srfi-1) #:select (append-map))
  #:use-module (srfi srfi-11)
  #:export (split-folds))

(define (split-folds exp)
  (post-order
   (lambda (e)
     (match e
       (($ <call> src (? fold? fold)
           ((and f ($ <lambda> _ _ ($ <lambda-case> _ (_ _) #f #f #f () (x acc) body #f)))
            init l))
        (or (split-fold src fold f x acc body init l) e))
       (_ e)))
   exp))

(define (fold? e)
  (match e
    (($ <toplevel-ref> _ _ 'fold) #t)
    (($ <module-ref> _ _ 'fold _) #t)
    (_ #f)))

(define (split-fold src fold f x acc body init l)
  (and (not (tree-il-any stateful? body))
       (let ((s (gensym "s ")))
         (call-with-values (lambda () (split body (list acc)))
           (lambda (early late)
             (and early
                  (make-call src (make-module-ref src '(guile) '%fold/auto #f)
                             (list fold f
                                   (fresh (procedure '(x) (list x) early))
                                   (fresh (procedure '(x s acc) (list x s acc) (late (ref s))))
                                   init l))))))))

(define (procedure names syms body)
  (make-lambda #f '() (make-lambda-case #f names #f #f #f '() syms body #f)))

(define (stateful? e)
  (or (lexical-set? e) (toplevel-set? e) (module-set? e) (toplevel-define? e)
      (prompt? e) (abort? e)))

(define (ref sym) (make-lexical-ref #f 's sym))
(define (prim name . args) (make-primcall #f name args))

;; Is (OK? E) true of any expression in E?
(define (tree-il-any ok? e)
  (tree-il-fold (lambda (e found) (or found (ok? e)))
                (lambda (e found) found)
                #f e))

(define (mentions? e syms)
  (tree-il-any (match-lambda
                 (($ <lexical-ref> _ _ sym) (memq sym syms))
                 (_ #f))
               e))

(define (calls? e)
  (match e
    ((? lambda?) #f)
    (_ (tree-il-any (match-lambda
                      ((? call?) #t)
                      (($ <primcall> _ 'apply) #t)
                      (_ #f))
                    e))))

;; E in two: the expression for its early part (#f: none), and a procedure
;; from an expression for the value of that part to the late one.  LATE:
;; the variables that depend on the accumulator.
(define (split e late)
  (define (parts es rebuild)
    ;; All of ES run whenever E does.
    (split-all es late (lambda (early rest)
                         (values early (lambda (s) (rebuild (rest s)))))))
  (cond
   ((not (mentions? e late))
    (if (calls? e)
        (values e (lambda (s) s))
        (values #f (lambda (s) e))))
   (else
    (match e
      (($ <call> src proc args)
       (parts (cons proc args)
              (match-lambda ((proc . args) (make-call src proc args)))))
      (($ <primcall> src name args)
       (parts args (lambda (args) (make-primcall src name args))))
      (($ <seq> src head tail)
       (parts (list head tail)
              (match-lambda ((head tail) (make-seq src head tail)))))
      (($ <conditional> src test then else)
       (if (mentions? test late)
           (parts (list test)
                  (match-lambda ((test) (make-conditional src test then else))))
           (let-values (((early1 late1) (split then late))
                        ((early2 late2) (split else late)))
             (define early
               (make-conditional src test (or early1 (nothing)) (or early2 (nothing))))
             (cond
              ;; The late part needs the answer too: run the test twice, or
              ;; hand it over.
              ((not (calls? test))
               (values (and (or early1 early2) early)
                       (lambda (s) (make-conditional src test (late1 s) (late2 s)))))
              ((or early1 early2)
               (values (make-conditional
                        src test
                        (prim 'cons (make-const #f #t) (or early1 (nothing)))
                        (prim 'cons (make-const #f #f) (or early2 (nothing))))
                       (lambda (s)
                         (let ((rest (prim 'cdr s)))
                           (make-conditional src (prim 'car s) (late1 rest) (late2 rest))))))
              (else
               (values test
                       (lambda (s) (make-conditional src s (late1 #f) (late2 #f)))))))))
      (($ <let> src names syms vals body)
       (let* ((late? (map (lambda (val) (mentions? val late)) vals))
              (now (lambda (l) (append-map (lambda (x late?) (if late? '() (list x))) l late?)))
              (then (append-map (lambda (sym late?) (if late? (list sym) '())) syms late?)))
         ;; The early part binds the variables that do not depend on the
         ;; accumulator, and hands over the ones that cost a call.
         (let-values (((earlies lates) (split-each vals late))
                      ((early-body late-body) (split body (append then late))))
           (together
            (append (map (lambda (early sym late?) (if (and early (not late?)) (ref sym) early))
                         earlies syms late?)
                    (list early-body))
            (append lates (list late-body))
            (lambda (early rest)
              (values (and early
                           (if (null? (now syms))
                               early
                               (make-let src (now names) (now syms) (now vals) early)))
                      (lambda (s)
                        (let* ((parts (reverse (rest s))))
                          (make-let src names syms (reverse (cdr parts)) (car parts))))))))))
      (_ (values #f (lambda (s) e)))))))

(define (nothing) (make-const #f #f))

(define (split-each es late)
  (let lp ((es es) (earlies '()) (lates '()))
    (if (null? es)
        (values (reverse earlies) (reverse lates))
        (let-values (((early rest) (split (car es) late)))
          (lp (cdr es) (cons early earlies) (cons rest lates))))))

(define (split-all es late k)
  (let-values (((earlies lates) (split-each es late)))
    (together earlies lates k)))

;; One early part of several, a pair for each but the last, and from its
;; value the list of the late parts.
(define (together earlies lates k)
  (k (let lp ((l (filter identity earlies)))
       (cond ((null? l) #f)
             ((null? (cdr l)) (car l))
             (else (prim 'cons (car l) (lp (cdr l))))))
     (lambda (s)
       (let lp ((earlies earlies) (lates lates) (s s))
         (cond ((null? lates) '())
               ((not (car earlies))
                (cons ((car lates) #f) (lp (cdr earlies) (cdr lates) s)))
               ((or-map identity (cdr earlies))
                (cons ((car lates) (prim 'car s))
                      (lp (cdr earlies) (cdr lates) (prim 'cdr s))))
               (else
                (cons ((car lates) s) (lp (cdr earlies) (cdr lates) #f))))))))

;; A copy of E with variables of its own: a variable of tree-il is bound
;; in one place.
(define (fresh e)
  (define names (make-hash-table))
  (define (new sym) (hashq-ref names sym sym))
  (define (bind syms)
    (for-each (lambda (sym) (hashq-set! names sym (gensym "f "))) syms)
    (map new syms))
  (pre-order
   (lambda (e)
     (match e
       (($ <lexical-ref> src name sym) (make-lexical-ref src name (new sym)))
       (($ <let> src names syms vals body)
        (make-let src names (bind syms) vals body))
       (($ <letrec> src in-order? names syms vals body)
        (make-letrec src in-order? names (bind syms) vals body))
       (($ <fix> src names syms vals body)
        (make-fix src names (bind syms) vals body))
       (($ <lambda-case> src req opt rest kw inits syms body alternate)
        (let ((syms (bind syms)))
          (make-lambda-case src req opt rest
                            (match kw
                              ((allow-other? (key name sym) ...)
                               (cons allow-other?
                                     (map (lambda (k n s) (list k n (new s))) key name sym)))
                              (_ kw))
                            inits syms body alternate)))
       (_ e)))
   e))
