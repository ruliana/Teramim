;;; (system vm frame) for Teramim: the variables and the call of a frame.
;;;
;;; The interface of Guile's module of this name (module/system/vm/
;;; frame.scm, LGPL), which finds the variables of a frame by analysing
;;; Guile bytecode.  Here a variable is where the debug tables of the
;;; function put it ((system vm debug)), and it has a value when the
;;; frame's stack map lists its slot (runtime/kernel.scm, frames).

(define-module (system vm frame)
  #:use-module (system vm program)
  #:use-module (system vm debug)
  #:use-module (srfi srfi-9)
  #:export (binding-index
            binding-name
            binding-slot
            binding-representation

            frame-bindings
            frame-lookup-binding
            binding-ref
            binding-set!

            frame-call-representation
            frame-return-values
            frame-environment
            frame-object-binding
            frame-object-name))

;; frame-num-locals, frame-local-ref, frame-local-set!,
;; frame-return-values
(eval-when (expand compile load eval)
  (load-extension (string-append "libguile-" (effective-version))
                  "scm_init_frames_builtins"))

(define-record-type <binding>
  (make-binding frame idx name slot representation)
  binding?
  (frame binding-frame)
  (idx binding-index)
  (name binding-name)
  (slot binding-slot)
  (representation binding-representation))

(define (live-slots frame)
  (%frame-live-slots (struct-ref frame 0) (struct-ref frame 1)))

(define* (frame-bindings frame #:optional top-frame?)
  "The variables of @var{frame} that have a value where it stopped."
  (filter (lambda (b) (given? (binding-ref b))) (slot-bindings frame)))

;; Whether V is a value: the slot of an optional argument that the call
;; left out holds none.
(define given?
  (let ((none (list #f)))
    (lambda* (#:optional (v none)) (not (eq? v none)))))

(define (slot-bindings frame)
  (let ((live (live-slots frame)))
    (let lp ((l (find-program-bindings (%frame-code-address frame)))
             (i 0))
      (cond ((null? l) '())
            ((memv (cdar l) live)
             (cons (make-binding frame i (caar l) (cdar l) 'scm)
                   (lp (cdr l) (1+ i))))
            (else (lp (cdr l) i))))))

(define (frame-lookup-binding frame var)
  (let lp ((bindings (frame-bindings frame)))
    (cond ((null? bindings) #f)
          ((eq? (binding-name (car bindings)) var) (car bindings))
          (else (lp (cdr bindings))))))

(define (binding-ref binding)
  (frame-local-ref (binding-frame binding)
                   (binding-slot binding)
                   (binding-representation binding)))

(define (binding-set! binding val)
  (frame-local-set! (binding-frame binding)
                    (binding-slot binding)
                    val
                    (binding-representation binding)))

(define* (frame-call-representation frame #:key top-frame?)
  "The call that made @var{frame}, as a list: the procedure's name and
its arguments.  An argument whose slot holds something else by now is
@code{_}."
  (let* ((ip (%frame-code-address frame))
         (name (or (frame-procedure-name frame) '_))
         (arity (find-program-arity ip)))
    (cond
     (arity
      ;; Parameters are bound to slots 1, 2, ... in order; a keyword
      ;; parameter to the slot its arity says.
      (let ((bindings (slot-bindings frame)))
        (define (arg name slot)
          (let lp ((l bindings))
            (cond ((null? l) '_)
                  ((= (binding-slot (car l)) slot)
                   (if (eq? (binding-name (car l)) name)
                       (binding-ref (car l))
                       '_))
                  (else (lp (cdr l))))))
        (define (positional names slot)
          (if (null? names)
              '()
              (cons (arg (car names) slot)
                    (positional (cdr names) (1+ slot)))))
        (let* ((req (arity-required arity))
               (opt (arity-optional arity))
               (rest (arity-rest arity))
               (rest-slot (+ 1 (length req) (length opt))))
          (cons name
                (append
                 (positional (append req opt) 1)
                 (let lp ((kw (arity-keyword-args arity)))
                   (if (null? kw)
                       '()
                       (cons* (caar kw)
                              (arg (keyword->symbol (caar kw)) (cdar kw))
                              (lp (cdr kw)))))
                 (if rest (arg rest rest-slot) '()))))))
     (else
      ;; A primitive, or a function that never bound its arguments:
      ;; they are the frame's locals after the procedure.
      (cons name
            (let lp ((i 1))
              (if (< i (frame-num-locals frame))
                  (cons (frame-local-ref frame i 'scm) (lp (1+ i)))
                  '())))))))

(define (frame-environment frame)
  (map (lambda (binding)
         (cons (binding-name binding) (binding-ref binding)))
       (frame-bindings frame)))

(define (frame-object-binding frame obj)
  (let lp ((bs (frame-bindings frame)))
    (cond ((null? bs) #f)
          ((eq? obj (binding-ref (car bs))) (car bs))
          (else (lp (cdr bs))))))

(define (frame-object-name frame obj)
  (cond ((frame-object-binding frame obj) => binding-name)
        (else #f)))
