;;; Copyright (C) 2026 the Teramim authors
;;; SPDX-License-Identifier: LGPL-3.0-or-later OR MIT
;;;
;;; (teramim spec) -- write what a function promises, once.
;;;
;;;   (define/spec (midpoint (a index?) (b index?)) -> index?
;;;     #:requires (<= a b)
;;;     #:ensures (lambda (m) (<= a m b))
;;;     (+ a (quotient (- b a) 2)))
;;;
;;;   (check-specs)       ; tries every such function on generated inputs
;;;
;;; (`-> SPEC' may be left out.)  #:raises says how else a call may end:
;;; the key of an exception, or a predicate for it.  #:error PROC makes
;;; PROC raise what a broken promise raises: it gets the function's name, a
;;; format string and one argument for it.  #:pure, on its own, promises that a call
;;; has no effects.  The tests say so if Teramim cannot prove it, and what
;;; is in the way.
;;;
;;; Arguments are written as for `lambda*', each with its spec, and with a
;;; default after that: #:optional (n index? 0), #:key (port port?),
;;; #:rest (l (list-of string?)).  One without a spec is anything.  A
;;; function of several shapes is (define/spec NAME (case-lambda ((ARG ...)
;;; -> SPEC BODY ...) ...)).
;;;
;;; A spec is a predicate, or a form over specs: (between LO HI) for exact
;;; integers, (or SPEC ...), (and SPEC ...), (one-of VALUE ...),
;;; (list-of SPEC), (vector-of SPEC), (pair-of SPEC SPEC).  `define-spec'
;;; names one, which may use its own name for the parts of a list, a
;;; vector or a pair.
;;;
;;; What a call checks and what a test checks differ in one point.  A call
;;; checks everything that takes constant time: arguments, #:requires, and
;;; the result.  The compiler sees these checks, so what follows them is
;;; compiled for the types they leave, and a check it can prove is no code
;;; at all.  What is in a list, a vector or a pair, and #:ensures, are
;;; checked by the tests only (teramim spec check).
;;;
;;; Plain Scheme: the module works on Guile too.

(define-module (teramim spec)
  #:use-module ((system syntax) #:select (syntax-local-binding))
  #:use-module (srfi srfi-9)
  #:use-module ((srfi srfi-9 gnu) #:select (set-record-type-printer!))
  #:use-module (rnrs bytevectors)
  #:use-module ((ice-9 threads) #:select (make-mutex with-mutex))
  #:export (define/spec define-spec define-record/spec define-packed
            define-generator
            between one-of list-of vector-of pair-of built-by
            flonum? single? check-spec check-specs))

(define-inlinable (flonum? x)
  (and (real? x) (inexact? x)))
;; Any flonum, but a packed vector keeps it in 4 bytes, rounded.
(define-inlinable (single? x)
  (flonum? x))

;;; ------------------------------------------------------------------
;;; Specs

;; As values, for the tests: a predicate, or a list (KIND ARGUMENT ...).
(define-syntax-rule (define-form name)
  (define-syntax-rule (name arg (... ...)) (spec-value (name arg (... ...)))))
(define-form between)
(define-form one-of)
(define-form list-of)
(define-form vector-of)
(define-form pair-of)
(define-form built-by)

(define-syntax spec-value
  (syntax-rules (and or between one-of list-of vector-of pair-of built-by)
    ((_ (and s ...)) (list 'and (spec-value s) ...))
    ((_ (or s ...)) (list 'or (spec-value s) ...))
    ((_ (between lo hi)) (list 'between lo hi))
    ((_ (one-of v ...)) (list 'one-of v ...))
    ((_ (list-of s)) (list 'list-of (spec-value s)))
    ((_ (vector-of s)) (list 'vector-of (spec-value s)))
    ((_ (pair-of a d)) (list 'pair-of (spec-value a) (spec-value d)))
    ((_ (built-by make s ...)) (list 'built-by make (spec-value s) ...))
    ((_ predicate) predicate)))

;; Names of specs and records are macros; what stands behind a name is a
;; property of its macro.
(eval-when (expand load eval)
  (define (behind id key)
    (and (identifier? id)
         (call-with-values (lambda () (syntax-local-binding id))
           (lambda (type value)
             (let ((t (if (pair? value) (cdr value) value)))
               (and (eq? type 'macro) (procedure? t) (procedure-property t key)))))))
  ;; Code as a part of a message.
  (define (as-text x)
    (string-join (string-split (object->string (syntax->datum x)) #\~) "~~"))
  ;; What a macro defines at top level needs a name of its own.
  (define (derived before id after)
    (datum->syntax id (symbol-append (string->symbol before) (syntax->datum id) (string->symbol after)))))

;; Whether X (an identifier) meets a spec: all of it (`full'), or what
;; takes constant time to see (`outer').
(define-syntax meets?
  (lambda (stx)
    (syntax-case stx (and or between one-of list-of vector-of pair-of full outer)
      ((_ how (and s ...) x) #'(and (meets? how s x) ...))
      ((_ how (or s ...) x) #'(or (meets? how s x) ...))
      ((_ how (between lo hi) x) #'(and (exact-integer? x) (<= lo x) (<= x hi)))
      ((_ how (one-of v ...) x) #'(or (eqv? x v) ...))
      ((_ outer (list-of s) x) #'(or (pair? x) (null? x)))
      ((_ full (list-of s) x) #'(and (list? x) (and-map (lambda (e) (meets? full s e)) x)))
      ((_ outer (vector-of s) x) #'(vector? x))
      ((_ full (vector-of s) x)
       #'(and (vector? x)
              (let loop ((i 0))
                (or (= i (vector-length x))
                    (and (let ((e (vector-ref x i))) (meets? full s e)) (loop (+ i 1)))))))
      ((_ outer (pair-of a d) x) #'(pair? x))
      ((_ full (pair-of a d) x)
       #'(and (pair? x) (let ((x1 (car x)) (x2 (cdr x))) (and (meets? full a x1) (meets? full d x2)))))
      ;; A name: a call, since a spec may have its own name within it.
      ((_ full predicate x) #'(let ((p predicate)) (p x)))
      ((_ outer predicate x)
       (let ((s (behind #'predicate 'spec)))
         (if s #`(meets? outer #,s x) #'(predicate x)))))))

;; (define-spec NAME SPEC): NAME is a predicate for all of SPEC, and
;; stands for SPEC where a spec is wanted.
(define-syntax define-spec
  (lambda (stx)
    (syntax-case stx ()
      ((_ name s)
       (with-syntax ((predicate (derived "" #'name "-predicate")) (dots #'(... ...)))
         #'(begin
             (define-syntax name
               (let ((t (lambda (stx)
                          (syntax-case stx ()
                            ((_ x) #'(let ((v x)) (meets? full s v)))
                            ((_ x dots) #'(predicate x dots))
                            (_ #'predicate)))))
                 (set-procedure-property! t 'spec #'s)
                 t))
             (define (predicate x) (meets? full s x))
             (generate! predicate (lambda () (spec-value s)))))))))

;;; ------------------------------------------------------------------
;;; Functions

;; (`throw' is the call the compiler knows not to return: only then does
;; the code after a check profit from it.)
;; And with one value to print, the compiler has a single instruction for
;; it: a loop with such checks can still have them moved out of it.
(define-syntax check
  (lambda (stx)
    (syntax-case stx ()
      ((_ who what s x) #'(check who what s x #f))
      ((_ who what s x own)
       (with-syntax ((message (string-append (syntax->datum #'what) " is not " (as-text #'s) ": ~S")))
         #'(if (not (meets? outer s x))
               (fail own who message x)))))))
(define-syntax fail
  (syntax-rules ()
    ((_ #f who message x) (throw 'spec-error 'who message (list x) #f))
    ((_ own who message x) (begin (own 'who message x) (fail #f who message x)))))

(eval-when (expand load eval)
  (define (marker? x name) (and (identifier? x) (eq? (syntax->datum x) name)))
  ;; The parameters in FORMALS, (KIND NAME SPEC) each: KIND is
  ;; `required', `optional', `rest' or the keyword.
  (define (parameters formals)
    (let loop ((l formals) (kind 'required))
      (define (one id spec default more)
        (cons (list (if (eq? kind 'key) (symbol->keyword (syntax->datum id)) kind)
                    id
                    ;; Without a default, one that is not given is #f.
                    (if (or default (memq kind '(required rest))) spec #`(or (one-of #f) #,spec)))
              (loop more kind)))
      (syntax-case l ()
        (() '())
        ((#:optional . more) (loop #'more 'optional))
        ((#:key . more) (loop #'more 'key))
        ((#:rest . more) (loop #'more 'rest))
        ((#:allow-other-keys . more) (loop #'more kind))
        (((id s) . more) (one #'id #'s #f #'more))
        (((id s e) . more) (memq kind '(optional key)) (one #'id #'s #'e #'more))
        ((id . more) (identifier? #'id) (one #'id #'(and) #f #'more))
        (id (identifier? #'id) (list (list 'rest #'id #'(list-of (and))))))))
  ;; FORMALS as `lambda*' takes them.
  (define (without-specs formals)
    (syntax-case formals ()
      (((id s e) . more) #`((id e) . #,(without-specs #'more)))
      (((id s) . more) #`(id . #,(without-specs #'more)))
      ((x . more) #`(x . #,(without-specs #'more)))
      (x #'x)))
  ;; What a body starts with: (DOC REQUIRES ENSURES RAISES ERROR PURE? BODY).
  (define (parts body)
    (let loop ((body body) (doc #f) (requires #'#t) (ensures #'(lambda (given) #t)) (raises #f) (own #f) (pure? #f))
      (syntax-case body ()
        ((#:requires e . rest) (loop #'rest doc #'e ensures raises own pure?))
        ((#:ensures e . rest) (loop #'rest doc requires #'e raises own pure?))
        ((#:raises e . rest) (loop #'rest doc requires ensures #'e own pure?))
        ((#:error e . rest) (loop #'rest doc requires ensures raises #'e pure?))
        ((#:pure . rest) (loop #'rest doc requires ensures raises own #t))
        ((text e . rest) (string? (syntax->datum #'text)) (loop #'(e . rest) #'text requires ensures raises own pure?))
        (_ (list doc requires ensures raises own pure? body))))))

;; A function is one clause, or those of its `case-lambda'.
(define-syntax define/spec
  (lambda (stx)
    ;; Of a clause: its docstring or #f; as a clause of `case-lambda*', a
    ;; call that checks the result, and one that does not; the definition
    ;; of its worker; and what the tests need.
    (define (within name) (derived "" name "-within"))
    (define (clause name number formals result body)
      (let ((params (parameters formals)))
        (with-syntax ((name name) (formals (without-specs formals))
                      ((kind ...) (map (lambda (p) (datum->syntax name (car p))) params)) ((arg ...) (map cadr params)) ((s ...) (map caddr params))
                      (worker (derived "" name (if (= number 1) "-checked" (format #f "-checked-~a" number))))
                      ((doc requires ensures raises own pure? body) (parts body)))
          (with-syntax ((failed (string-append (as-text #'requires) " does not hold for ~S"))
                        ((label ...) (map (lambda (p) (string-append "argument " (symbol->string (syntax->datum (cadr p))))) params))
                        (call (if result
                                  #`(let ((r (worker arg ...)))
                                      (check name "the result" #,result r own)
                                      r)
                                  #'(worker arg ...)))
                        (result (or result #'(and))))
            (list (syntax->datum #'doc)
                  #'(formals call)
                  #'(formals (worker arg ...))
                  ;; Checks what it is given.
                  #`(define worker
                      (let ((name (lambda (arg ...)
                                    (check name label s arg own) ...
                                    (if (not requires) (fail own name failed (list arg ...)))
                                    (let ((name #,(within #'name))) (let () . body)))))
                        name))
                  #'(vector (case-lambda* (formals (worker arg ...))) (list (cons 'kind (spec-value s)) ...)
                            (lambda* formals requires) 'requires
                            (lambda (x) (meets? full result x)) 'result
                            (lambda* formals ensures) 'ensures
                            raises pure? worker))))))
    (define (expand name clauses)
      (define (each n) (map (lambda (c) (list-ref c n)) clauses))
      #`(begin
          ;; The body calls this one, under the function's name: a call in
          ;; tail position stays one.
          (define #,(within name) (let ((#,name (case-lambda* #,@(each 2)))) #,name))
          #,@(each 3)
          ;; Checks what it gives.  It is small, so the compiler puts it
          ;; where it is called, and compiles the caller for the result.
          (define #,name (case-lambda* #,@(each 1)))
          #,@(let ((doc (or-map car clauses)))
               (if doc #`((set-procedure-property! #,name 'documentation #,doc)) '()))
          (promise! '#,name (lambda () (list #,@(each 4))))))
    (define (clauses name l)
      (let loop ((l l) (number 1))
        (syntax-case l ()
          (() '())
          (((formals arrow result . body) . more)
           (marker? #'arrow '->)
           (cons (clause name number #'formals #'result #'body) (loop #'more (1+ number))))
          (((formals . body) . more)
           (cons (clause name number #'formals #f #'body) (loop #'more (1+ number)))))))
    (syntax-case stx ()
      ((_ (name . formals) . body)
       (expand #'name (clauses #'name #'((formals . body)))))
      ((_ name (case c ...))
       (and (identifier? #'name) (marker? #'case 'case-lambda))
       (expand #'name (clauses #'name #'(c ...)))))))

;;; ------------------------------------------------------------------
;;; Records and packed vectors

;; (define-record/spec point (x flonum?) (y flonum?)): make-point, which
;; checks its arguments, point?, point-x and point-y.  The fields do not
;; change, so a copy of a record is as good as the record.
(define-syntax define-record/spec
  (lambda (stx)
    (syntax-case stx ()
      ((_ name (field s) ...)
       (with-syntax ((make (derived "make-" #'name "")) (build (derived "make-" #'name "-unchecked"))
                     (predicate (derived "" #'name "?")) (is? (derived "" #'name "-predicate"))
                     ((get ...) (map (lambda (f) (derived (string-append (symbol->string (syntax->datum #'name)) "-") f "")) #'(field ...)))
                     ((label ...) (map (lambda (f) (string-append "field " (symbol->string (syntax->datum f)))) #'(field ...)))
                     (dots #'(... ...)))
         #'(begin
             (define-record-type name (build field ...) is? (field get) ...)
             (define-inlinable (make field ...)
               (check make label s field) ...
               (build field ...))
             (define-syntax predicate
               (let ((t (lambda (stx)
                          (syntax-case stx ()
                            ((_ x dots) #'(is? x dots))
                            (_ #'is?)))))
                 (set-procedure-property! t 'record #'(build (get s) ...))
                 t))
             (generate! is? (lambda () (spec-value (built-by make s ...))))))))))

;; How a value of a spec lies in a bytevector: (SIZE ALIGNMENT LOAD
;; STORE).  LOAD makes the expression that reads one at an offset, STORE
;; the one that writes one; #f when a spec has no layout.
(eval-when (expand load eval)
  (define (plain size ref set)
    (list size size
          (lambda (bv at) #`(#,ref #,bv #,at))
          (lambda (bv at x) #`(#,set #,bv #,at #,x))))
  (define (round-up n k) (* k (quotient (+ n k -1) k)))
  (define (record-layout build fields)
    (let loop ((fields fields) (at 0) (align 1) (parts '()))
      (syntax-case fields ()
        (() (let ((parts (reverse parts)))
              (list (round-up at align) align
                    (lambda (bv at)
                      #`(#,build #,@(map (lambda (p) ((list-ref (cddr p) 2) bv #`(+ #,at #,(car p)))) parts)))
                    (lambda (bv at x)
                      #`(begin #,@(map (lambda (p) ((list-ref (cddr p) 3) bv #`(+ #,at #,(car p)) #`(#,(cadr p) #,x))) parts))))))
        (((get s) . rest)
         (let ((l (layout #'s)))
           (and l
                (let ((at (round-up at (cadr l))))
                  (loop #'rest (+ at (car l)) (max align (cadr l)) (cons (cons* at #'get l) parts)))))))))
  (define (layout s)
    (syntax-case s (between)
      ((between lo hi)
       (let ((lo (syntax->datum #'lo)) (hi (syntax->datum #'hi)))
         (and (exact-integer? lo) (exact-integer? hi)
              (cond
               ((<= 0 lo hi #xff) (plain 1 #'bytevector-u8-ref #'bytevector-u8-set!))
               ((<= -128 lo hi 127) (plain 1 #'bytevector-s8-ref #'bytevector-s8-set!))
               ((<= 0 lo hi #xffff) (plain 2 #'bytevector-u16-native-ref #'bytevector-u16-native-set!))
               ((<= #x-8000 lo hi #x7fff) (plain 2 #'bytevector-s16-native-ref #'bytevector-s16-native-set!))
               ((<= 0 lo hi #xffffffff) (plain 4 #'bytevector-u32-native-ref #'bytevector-u32-native-set!))
               ((<= #x-80000000 lo hi #x7fffffff) (plain 4 #'bytevector-s32-native-ref #'bytevector-s32-native-set!))
               ((<= 0 lo hi #xffffffffffffffff) (plain 8 #'bytevector-u64-native-ref #'bytevector-u64-native-set!))
               ((<= #x-8000000000000000 lo hi #x7fffffffffffffff) (plain 8 #'bytevector-s64-native-ref #'bytevector-s64-native-set!))
               (else #f)))))
      (id
       (identifier? #'id)
       (cond
        ((behind #'id 'record) => (lambda (r) (syntax-case r () ((build . fields) (record-layout #'build #'fields)))))
        ((behind #'id 'spec) => layout)
        ((free-identifier=? #'id #'flonum?) (plain 8 #'bytevector-ieee-double-native-ref #'bytevector-ieee-double-native-set!))
        ((free-identifier=? #'id #'single?) (plain 4 #'bytevector-ieee-single-native-ref #'bytevector-ieee-single-native-set!))
        ((free-identifier=? #'id #'boolean?)
         (list 1 1
               (lambda (bv at) #`(eqv? 1 (bytevector-u8-ref #,bv #,at)))
               (lambda (bv at x) #`(bytevector-u8-set! #,bv #,at (if #,x 1 0)))))
        ((free-identifier=? #'id #'char?)
         (list 4 4
               (lambda (bv at) #`(integer->char (bytevector-u32-native-ref #,bv #,at)))
               (lambda (bv at x) #`(bytevector-u32-native-set! #,bv #,at (char->integer #,x)))))
        (else #f)))
      (_ #f))))

;; (define-packed points point?): vectors of points, with the fields side
;; by side in memory and nothing else: make-points, points?,
;; points-length, points-ref, points-set!, list->points, points->list.
;; A record that `points-ref' makes and that goes no farther than its
;; accessors is never allocated.
(define-syntax define-packed
  (lambda (stx)
    (syntax-case stx ()
      ((_ name s)
       (let ((l (layout #'s)))
         (unless l
           (syntax-violation 'define-packed "a packed vector holds flonum?, single?, boolean?, char?, (between LOW HIGH) with numbers of up to 64 bits, and records of these" stx #'s))
         (with-syntax ((size (car l))
                       (load ((caddr l) #'bytes #'at)) (store ((cadddr l) #'bytes #'at #'x))
                       (make (derived "make-" #'name "")) (is? (derived "" #'name "?")) (len (derived "" #'name "-length"))
                       (build (derived "make-" #'name "-unchecked")) (get-length (derived "" #'name "-count")) (get-bytes (derived "" #'name "-bytes"))
                       (ref (derived "" #'name "-ref")) (set (derived "" #'name "-set!"))
                       (from-list (derived "list->" #'name "")) (to-list (derived "" #'name "->list")))
           #'(begin
               (define-record-type name (build length bytes) is? (length get-length) (bytes get-bytes))
               ;; Always so, but the test tells the compiler: an index
               ;; below it is then a machine word.
               (define-inlinable (len v)
                 (let ((n (get-length v)))
                   (check len "the length" (between 0 #xffffffffff) n)
                   n))
               (set-record-type-printer! name (lambda (v port) (format port "#<~A of ~A ~S>" 'name (len v) 's)))
               (define-inlinable (ref v i)
                 (let ((n (len v)) (bytes (get-bytes v)))
                   (if (not (and (exact-integer? i) (<= 0 i) (< i n)))
                       (throw 'out-of-range 'ref "Argument 2 out of range: ~S" (list i) (list i)))
                   (let ((at (* size i))) load)))
               (define-inlinable (set v i x)
                 (let ((n (len v)) (bytes (get-bytes v)))
                   (check set "the element" s x)
                   (if (not (and (exact-integer? i) (<= 0 i) (< i n)))
                       (throw 'out-of-range 'set "Argument 2 out of range: ~S" (list i) (list i)))
                   (let ((at (* size i))) store)))
               (define (make n x)
                 (check make "the length" (between 0 #xffffffffff) n)
                 (let ((v (build n (make-bytevector (* size n)))))
                   (let loop ((i 0)) (if (< i n) (begin (set v i x) (loop (+ i 1))) v))))
               (define (from-list l)
                 (let ((v (build (length l) (make-bytevector (* size (length l))))))
                   (let loop ((i 0) (l l)) (if (pair? l) (begin (set v i (car l)) (loop (+ i 1) (cdr l))) v))))
               (define (to-list v)
                 (let loop ((i (- (len v) 1)) (l '())) (if (< i 0) l (loop (- i 1) (cons (ref v i) l)))))
               (generate! is? (lambda () (spec-value (built-by from-list (list-of s))))))))))))

(set-exception-printer! 'spec-error
  (lambda (port key args default)
    (format port "In procedure ~A: " (car args))
    (apply format port (cadr args) (caddr args))))

;;; ------------------------------------------------------------------
;;; For the tests

;; Predicate -> thunk of a spec to generate from.
(define generators (make-weak-key-hash-table))
(define (generate! predicate thunk)
  (hashq-set! generators predicate thunk))

;; (define-generator PREDICATE SPEC): make values for PREDICATE as for
;; SPEC, most often (built-by CONSTRUCTOR SPEC ...).
(define-syntax-rule (define-generator predicate s)
  (generate! predicate (lambda () (spec-value s))))

;; (MODULE . FUNCTION), names -> thunk of what `define/spec' says of it,
;; newest first.
(define promises '())
(define promises-lock (make-mutex))     ; threads may load modules
(define (promise! name thunk)
  (let ((key (cons (module-name (current-module)) name)))
    (with-mutex promises-lock
      (set! promises (assoc-set! promises key thunk)))))

;; The tests' code is loaded when a test runs.
(define-syntax-rule (define-later name)
  (define (name . args) (apply (module-ref (resolve-interface '(teramim spec check)) 'name) args)))
(define-later check-named)
;; (check-spec FUNCTION #:count N #:seed N)
(define-syntax-rule (check-spec name option ...) (check-named 'name option ...))
(define-later check-specs)
