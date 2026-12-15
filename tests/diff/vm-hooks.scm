;; VM hooks (M10): apply and return hooks, call tracing, traps and
;; coverage.  Guile fires hooks only in its debug engine.
(use-modules (system vm vm) (system vm frame) (system vm trace)
             (system vm traps) (system vm trap-state) (system vm coverage)
             (system vm program))
(set-vm-engine! 'debug)

(define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
(define (f x) (car x))
(define (g x) (cons 1 (f x)))
(define (count n acc) (if (= n 0) acc (count (- n 1) (+ acc 1))))
;; No inlining: the calls are the point.
(set! fib fib) (set! f f) (set! g g) (set! count count)

(define (with-hooks thunk)
  (call-with-vm
   (lambda ()
     (dynamic-wind
       (lambda () (set-vm-trace-level! (+ (vm-trace-level) 1)))
       thunk
       (lambda () (set-vm-trace-level! (- (vm-trace-level) 1)))))))

;; Every call applies once and returns once; in a chain of tail calls
;; each call applies and only the last one returns.
(define applies 0)
(define returns 0)
(define (ours? frame) (memq (frame-procedure-name frame) '(fib f g count)))
(define (on-apply frame) (if (ours? frame) (set! applies (+ applies 1))))
(define (on-return frame) (if (ours? frame) (set! returns (+ returns 1))))
(define (counted thunk)
  (set! applies 0) (set! returns 0)
  (vm-add-apply-hook! on-apply)
  (vm-add-return-hook! on-return)
  (let ((v (with-hooks thunk)))
    (vm-remove-apply-hook! on-apply)
    (vm-remove-return-hook! on-return)
    (list v applies returns)))
(write (counted (lambda () (list (fib 10))))) (newline)
(write (counted (lambda () (list (g (list 1)))))) (newline)
(write (counted (lambda () (list (count 100 0))))) (newline)
;; Hooks are off again: nothing counts, and the code is as fast as ever.
(set! applies 0)
(fib 20)
(write applies) (newline)

;; What a hook sees: the arguments at a call, the values at a return.
(define seen '())
(define (see-apply frame)
  (if (memq (frame-procedure-name frame) '(f g))
      (set! seen (cons (frame-call-representation frame #:top-frame? #t) seen))))
(define (see-return frame)
  (set! seen (cons (frame-return-values frame) seen)))
(define t1 (trap-at-procedure-call g see-apply))
(define t2 (trap-at-procedure-call f see-apply))
(with-hooks (lambda () (g (list 7))))
(t1) (t2)
(write (reverse seen)) (newline)

;; A trap for when a frame finishes.
(set! seen '())
(define (finish-trap frame)
  (if (eq? (frame-procedure-name frame) 'f)
      (trap-frame-finish frame
                         (lambda (frame) (set! seen (cons (list 'finished (frame-return-values frame)) seen)))
                         (lambda (frame) (set! seen (cons 'aborted seen))))))
(vm-add-apply-hook! finish-trap)
(with-hooks (lambda () (g (list 5))))
(with-hooks (lambda () (catch #t (lambda () (g 5)) (lambda args 'caught))))
(vm-remove-apply-hook! finish-trap)
(write (reverse seen)) (newline)

;; Call tracing.
(call-with-vm (lambda () (call-with-trace (lambda () (g (list 1))))))

;; Coverage: how often a procedure ran.
(call-with-values
    (lambda ()
      (call-with-vm
       (lambda ()
         (with-code-coverage (lambda () (fib 5) (g (list 1)) (g (list 2)))))))
  (lambda (data . results)
    (write (list (procedure-execution-count data fib)
                 (procedure-execution-count data g)
                 (procedure-execution-count data f)
                 (procedure-execution-count data count)))
    (newline)))
