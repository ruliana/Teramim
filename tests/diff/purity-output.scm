;;; `%pure?' of code that writes text to a string (docs/architecture.md
;;; 10.6).  rvm-only.  Apart from purity.scm because that loads GOOPS,
;;; and what printing calls then depends on the program's classes.
(use-modules (srfi srfi-9))

(define wrong 0)
(define (expect answer f text)
  (unless (eq? answer (%pure? f))
    (set! wrong (+ wrong 1))
    (format #t "~a: ~s ~s~%" (if answer "needless no" "WRONG YES") text (%effect-of f))))
(define-syntax yes (syntax-rules () ((_ e ...) (begin (expect #t e 'e) ...))))
(define-syntax no (syntax-rules () ((_ e ...) (begin (expect #f e 'e) ...))))
(define count 0)

;;; A string port of its own is one more object; what prints records may
;;; do anything.
(define (label x) (format #f "<~a>" x))
(yes label (lambda (x) (simple-format #f "~a ~s~%" x x)) (lambda (x) (object->string x))
     (lambda (x) (call-with-output-string (lambda (port) (write x port) (newline port))))
     (lambda (x) (if (pair? x) (car x) (error (format #f "not a pair: ~s" x)))))
(no (lambda (x) (format #t "~a" x)) (lambda (x) (simple-format #t "~a" x)) (lambda (p x) (simple-format p "~a" x))
    (lambda (x) (format (current-output-port) "~a" x))
    (lambda (x) (call-with-output-string (lambda (port) (write x))))
    (lambda (x) (call-with-output-string (lambda (port) (write x (current-error-port)))))
    (lambda (x) (object->string x (lambda (x port) (display x))))
    (lambda (port) (newline port)) (lambda (port) (close-port port)))
(define-record-type loud (make-loud) loud?)
((@ (srfi srfi-9 gnu) set-record-type-printer!) loud (lambda (x port) (display "#<loud>" port)))
(yes label)
((@ (srfi srfi-9 gnu) set-record-type-printer!) loud (lambda (x port) (set! count (+ count 1)) (display count port)))
(no label (lambda (x) (object->string x)))
((@ (srfi srfi-9 gnu) set-record-type-printer!) loud #f)
(yes label)

;;; The whole of `format' has the effects of the simple one.
(use-modules (ice-9 format))
(yes (lambda (x) (format #f "~5,2f ~a" x x)))
(no (lambda (x) (format #t "~5,2f" x)) (lambda (x) (format x "~a" 1)))
;;; With GOOPS the methods of `write' decide, and what computes a slot.
(use-modules (oop goops))
(yes label)
(define-class <quiet> () (n #:allocation #:virtual #:slot-ref (lambda (o) 1) #:slot-set! (lambda (o v) v)))
(yes label (lambda (o) (slot-ref o 'n)))
(define-class <counting> ()
  (n #:allocation #:virtual #:slot-ref (lambda (o) (set! count (+ count 1)) count) #:slot-set! (lambda (o v) v)))
(no label (lambda (o) (slot-ref o 'n)) (lambda (o) (slot-bound? o 'n)))

(write (list 'wrong wrong))
(newline)
