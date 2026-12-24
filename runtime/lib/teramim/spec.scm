;;; (teramim spec) -- write what a function promises, once.
;;;
;;;   (define/spec (midpoint (a index?) (b index?)) -> index?
;;;     #:requires (<= a b)
;;;     #:ensures (lambda (m) (<= a m b))
;;;     (+ a (quotient (- b a) 2)))
;;;
;;;   (check-specs)       ; tries every such function on generated inputs
;;;
;;; (`-> SPEC' may be left out.)  #:pure, on its own, promises that a call
;;; has no effects.  The tests say so if Teramim cannot prove it, and what
;;; is in the way.
;;;
;;; A spec is a predicate, or a form over specs: (between LO HI) for exact
;;; integers, (or SPEC ...), (and SPEC ...), (one-of VALUE ...),
;;; (list-of SPEC), (vector-of SPEC).  `define-spec' names one.
;;;
;;; What a call checks and what a test checks differ in one point.  A call
;;; checks everything that takes constant time: arguments, #:requires, and
;;; the result.  The compiler sees these checks, so what follows them is
;;; compiled for the types they leave, and a check it can prove is no code
;;; at all.  The elements of a list or a vector and #:ensures are checked
;;; by the tests only (teramim spec check).
;;;
;;; Plain Scheme: the module works on Guile too.

(define-module (teramim spec)
  #:use-module ((system syntax) #:select (syntax-local-binding))
  #:use-module (srfi srfi-9)
  #:use-module ((srfi srfi-9 gnu) #:select (set-record-type-printer!))
  #:use-module (rnrs bytevectors)
  #:export (define/spec define-spec define-record/spec define-packed
            define-generator
            between one-of list-of vector-of built-by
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
(define-form built-by)

(define-syntax spec-value
  (syntax-rules (and or between one-of list-of vector-of built-by)
    ((_ (and s ...)) (list 'and (spec-value s) ...))
    ((_ (or s ...)) (list 'or (spec-value s) ...))
    ((_ (between lo hi)) (list 'between lo hi))
    ((_ (one-of v ...)) (list 'one-of v ...))
    ((_ (list-of s)) (list 'list-of (spec-value s)))
    ((_ (vector-of s)) (list 'vector-of (spec-value s)))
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
    (syntax-case stx (and or between one-of list-of vector-of full outer)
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
      ((_ how predicate x)
       (let ((s (behind #'predicate 'spec)))
         (if s #`(meets? how #,s x) #'(predicate x)))))))

;; (define-spec NAME SPEC): NAME is a predicate for all of SPEC, and
;; stands for SPEC where a spec is wanted.
(define-syntax define-spec
  (lambda (stx)
    (syntax-case stx ()
      ((_ name s)
       (with-syntax ((predicate (derived "" #'name "-predicate")) (dots #'(... ...)))
         #'(begin
             (define (predicate x) (meets? full s x))
             (define-syntax name
               (let ((t (lambda (stx)
                          (syntax-case stx ()
                            ((_ x) #'(let ((v x)) (meets? full s v)))
                            ((_ x dots) #'(predicate x dots))
                            (_ #'predicate)))))
                 (set-procedure-property! t 'spec #'s)
                 t))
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
      ((_ who what s x)
       (with-syntax ((message (string-append (syntax->datum #'what) " is not " (as-text #'s) ": ~S")))
         #'(if (not (meets? outer s x))
               (throw 'spec-error 'who message (list x) #f)))))))

(define-syntax define/spec
  (lambda (stx)
    (define (parts body requires ensures pure?)
      (syntax-case body ()
        ((#:requires e . rest) (parts #'rest #'e ensures pure?))
        ((#:ensures e . rest) (parts #'rest requires #'e pure?))
        ((#:pure . rest) (parts #'rest requires ensures #t))
        (_ (list requires ensures pure? body))))
    (define (arrow? x) (and (identifier? x) (eq? (syntax->datum x) '->)))
    (define (expand name args specs result body)
      (with-syntax ((name name) ((arg ...) args) ((s ...) specs) (worker (derived "" name "-checked"))
                    ((requires ensures pure? body) (parts body #'#t #'(lambda (given) #t) #f))
                    ((label ...) (map (lambda (a) (string-append "argument " (symbol->string (syntax->datum a)))) args)))
        (with-syntax ((failed (string-append (as-text #'requires) " does not hold for ~S"))
                      (call (if result
                                #`(let ((r (worker arg ...)))
                                    (check name "the result" #,result r)
                                    r)
                                #'(worker arg ...)))
                      (result (or result #'(and))))
          #'(begin
              ;; Checks what it is given.  The body calls this one, under
              ;; the function's name: a call in tail position stays one.
              (define worker
                (let ((name (lambda (arg ...)
                              (check name label s arg) ...
                              (if (not requires) (throw 'spec-error 'name failed (list (list arg ...)) #f))
                              (let ((name worker)) (let () . body)))))
                  name))
              ;; Checks what it gives, where it is called: the caller is
              ;; then compiled for it.
              (define-inlinable (name arg ...) call)
              (promise! 'name
                        (lambda ()
                          (vector worker (list (cons 'arg (spec-value s)) ...)
                                  (lambda (arg ...) requires) 'requires
                                  (lambda (x) (meets? full result x)) 'result
                                  (lambda (arg ...) ensures) 'ensures
                                  pure?)))))))
    (syntax-case stx ()
      ((_ (name (arg s) ...) arrow result . body)
       (arrow? #'arrow)
       (expand #'name #'(arg ...) #'(s ...) #'result #'body))
      ((_ (name (arg s) ...) . body)
       (expand #'name #'(arg ...) #'(s ...) #f #'body)))))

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

;; Predicate -> thunk of a spec to generate from, or a generator (a
;; procedure of `draw', see (teramim spec check)).
(define generators (make-weak-key-hash-table))
(define (generate! predicate thunk)
  (hashq-set! generators predicate thunk))

;; (define-generator PREDICATE SPEC): make values for PREDICATE as for
;; SPEC, most often (built-by CONSTRUCTOR SPEC ...).
(define-syntax-rule (define-generator predicate s)
  (generate! predicate (lambda () (spec-value s))))

;; Function name -> thunk of what `define/spec' says of it, newest first.
(define promises '())
(define (promise! name thunk)
  (set! promises (assq-set! promises name thunk)))

;; The tests' code is loaded when a test runs.
(define-syntax-rule (define-later name)
  (define (name . args) (apply (module-ref (resolve-interface '(teramim spec check)) 'name) args)))
(define-later check-named)
;; (check-spec FUNCTION #:count N #:seed N)
(define-syntax-rule (check-spec name option ...) (check-named 'name option ...))
(define-later check-specs)
