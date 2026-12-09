;; Continuation barriers, rewinding into a dynamic extent, and fluids
;; of a re-entered continuation (continuations.c, dynstack.c).
;; The truth is Guile's evaluator.
(define (t th) (catch #t th (lambda a (write a) (newline))))
(define-syntax-rule (show e) (t (lambda () (write e) (newline))))

;; A barrier stops a continuation captured outside it.
(show (call/cc (lambda (k) (with-continuation-barrier (lambda () (k 1))) 'after)))
;; ... and one captured inside it, once the barrier is left.
(define inner #f)
(show (with-continuation-barrier (lambda () (call/cc (lambda (k) (set! inner k) 'first)))))
(catch #t (lambda () (inner 'again))
  (lambda (key who msg . rest) (write (list key who msg)) (newline)))
;; An error inside the barrier becomes #f; the message goes to the
;; error port.
(show (let ((r 'unset))
        (with-error-to-string
          (lambda () (set! r (with-continuation-barrier (lambda () (error "inside" 1 2))))))
        r))
(show (with-continuation-barrier (lambda () (+ 1 2))))
;; Delimited continuations may not contain a barrier.
(show (call-with-prompt 'p
        (lambda () (with-continuation-barrier (lambda () (abort-to-prompt 'p 1))))
        (lambda (k v) (list 'aborted v (procedure? k)))))
(define saved #f)
(show (call-with-prompt 'p
        (lambda () (with-continuation-barrier (lambda () (+ 1 (abort-to-prompt 'p 1)))))
        (lambda (k v) (set! saved k) v)))
(catch #t (lambda () (saved 10))
  (lambda (key who msg args . rest) (write (list key who msg (car args))) (newline)))

;; Re-entering a continuation runs the winders of the extent it enters.
;; (Each case is one top-level form: what follows a form in the file is
;; part of its continuation only in compiled code.)
(define (rewind-case)
  (define trace '())
  (define (note x) (set! trace (cons x trace)))
  (define k2 #f)
  (define count 0)
  (dynamic-wind
    (lambda () (note 'in))
    (lambda () (call/cc (lambda (k) (set! k2 k))) (note 'body))
    (lambda () (note 'out)))
  (set! count (+ count 1))
  (if (< count 3) (k2 #f))
  (reverse trace))
(show (rewind-case))

;; A parameter keeps, in a re-entered continuation, the value it had
;; when the extent was left.
(define p (make-parameter 0))
(define (parameter-case)
  (define k3 #f)
  (define seen '())
  (define rounds 0)
  (parameterize ((p 1))
    (call/cc (lambda (k) (set! k3 k)))
    (set! seen (cons (p) seen))
    (p (+ (p) 10)))
  (set! rounds (+ rounds 1))
  (if (< rounds 3) (k3 #f))
  (list (reverse seen) (p)))
(show (parameter-case))

;; A fluid bound around a generator made with call/cc.
(define fl (make-fluid 'outside))
(define (make-gen)
  (define return #f)
  (define resume #f)
  (lambda ()
    (call/cc
      (lambda (r)
        (set! return r)
        (if resume
            (resume #f)
            (with-fluids ((fl 'inside))
              (let lp ((i 0))
                (call/cc (lambda (k) (set! resume k) (return (list i (fluid-ref fl)))))
                (lp (+ i 1)))))))))
(define g (make-gen))
(show (list (g) (fluid-ref fl) (g) (fluid-ref fl) (g)))

;; catch inside a rewound extent still catches.
(define (catch-case)
  (define k4 #f)
  (define tries 0)
  (define results '())
  (set! results
        (cons (catch 'boom
                (lambda ()
                  (call/cc (lambda (k) (set! k4 k)))
                  (set! tries (+ tries 1))
                  (if (< tries 3) (throw 'boom tries) 'done))
                (lambda (key n) (list 'caught n)))
              results))
  (if (< tries 3) (k4 #f))
  (list tries (reverse results)))
(show (catch-case))
(show (procedure? (call/cc (lambda (k) k))))
