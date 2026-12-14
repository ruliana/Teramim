;; Stacks, frames and what a procedure says about itself (M10): the
;; frames of a pre-unwind handler name the procedures that were running,
;; compiled or in the JIT, and a primitive that raised has a frame too.
(use-modules (system vm frame) (system vm program) (ice-9 session))

(define (names-of stack)
  (let lp ((i 0) (acc '()))
    (if (< i (stack-length stack))
        (let ((n (frame-procedure-name (stack-ref stack i))))
          (lp (+ i 1) (if (memq n '(inner middle outer car vector-ref)) (cons n acc) acc)))
        (reverse acc))))

(define (inner x) (list (car x)))
(define (middle x) (cons 'm (inner x)))
(define (outer x) (cons 'o (middle x)))
;; No inlining: the frames are the point.
(set! inner inner) (set! middle middle) (set! outer outer)

(define (trace-of thunk)
  (call-with-prompt 'done
    (lambda ()
      (with-throw-handler #t thunk
        (lambda (key . args)
          (abort-to-prompt 'done key (names-of (make-stack #t))))))
    (lambda (k key names) (list key names))))

(write (trace-of (lambda () (outer 5)))) (newline)
;; The same once the JIT has the three procedures.
(let lp ((i 0)) (if (< i 20000) (begin (outer '(1)) (lp (+ i 1)))))
(write (trace-of (lambda () (outer 5)))) (newline)

;; Arguments of the frames.
(define (args-of thunk name)
  (call-with-prompt 'done
    (lambda ()
      (with-throw-handler #t thunk
        (lambda (key . args)
          (let ((s (make-stack #t)))
            (let lp ((i 0))
              (cond ((= i (stack-length s)) (abort-to-prompt 'done #f))
                    ((eq? (frame-procedure-name (stack-ref s i)) name)
                     (abort-to-prompt 'done (frame-arguments (stack-ref s i))))
                    (else (lp (+ i 1)))))))))
    (lambda (k v) v)))
(write (args-of (lambda () (outer 5)) 'middle)) (newline)
(write (args-of (lambda () (outer 5)) 'car)) (newline)

;; Stack cuts and ids.
(define tag (make-prompt-tag "t"))
(write (call-with-prompt tag
         (lambda () (cons 1 (stack-length (make-stack #t 0 tag))))
         (lambda args args)))
(newline)
(write (stack? (make-stack #t))) (newline)
(write (frame? (stack-ref (make-stack #t) 0))) (newline)

;; Names, arities and printing.
(define (plain a b) a)
(define* (opt a #:optional b #:key c d #:rest r) a)
(define cl (case-lambda ((a) 1) ((a b) 2) ((a . rest) 3)))
(define cl* (case-lambda* ((a #:key x) 'key) ((a b c) 'three)))
(for-each
 (lambda (p)
   (write (list (procedure-name p) (procedure-minimum-arity p) (procedure-arguments p)
                (program-arguments-alists p)))
   (newline)
   (write p) (newline))
 (list plain opt cl cl* car))
(write (procedure-documentation (lambda (x) "doc" x))) (newline)
(write (procedure-property plain 'name)) (newline)
(write (program-lambda-list opt)) (newline)

;; Keyword argument errors, and clause choice by positional count.
(define (try thunk)
  (catch #t thunk (lambda (key . args) (list key (cadr args) (cadddr args)))))
(write (try (lambda () (opt 1 2 #:e 3)))) (newline)
(write (try (lambda () (opt 1 2 #:c)))) (newline)
(define* (strict a #:key c) a)
(write (try (lambda () (strict 1 2)))) (newline)
(write (list (cl* 1 #:x 2) (cl* 1 2 3))) (newline)
(write (catch #t (lambda () (cl* 1 2)) (lambda (key . args) key))) (newline)
