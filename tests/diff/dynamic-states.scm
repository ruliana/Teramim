;; with-dynamic-state in compiled code: entering, leaving in each way,
;; coming back in, and a wrong argument.
(use-modules (ice-9 control))
(define f (make-fluid 1))
(define s (with-fluids ((f 2)) (current-dynamic-state)))
(define (in state thunk) (with-dynamic-state state thunk))
(define (show . xs) (write xs) (newline))

(show 'known (with-dynamic-state s (lambda () (fluid-ref f))) (fluid-ref f))
(show 'passed (in s (lambda () (fluid-ref f))) (fluid-ref f))
(show 'values (call-with-values (lambda () (in s (lambda () (values 1 (fluid-ref f))))) list))

;; Set inside: gone outside, and the snapshot keeps its value.
(show 'set (in s (lambda () (fluid-set! f 5) (fluid-ref f))) (fluid-ref f)
      (in s (lambda () (fluid-ref f))))

;; Out by an exception and by an escape.
(show 'error (catch 'oops (lambda () (in s (lambda () (throw 'oops)))) (lambda _ (fluid-ref f))))
(show 'escape (let/ec k (in s (lambda () (k (fluid-ref f))))) (fluid-ref f))

;; Out and in again through a prompt.
(define tag (make-prompt-tag))
(define k
  (call-with-prompt tag
    (lambda () (in s (lambda () (abort-to-prompt tag) (fluid-ref f))))
    (lambda (k) k)))
(show 'suspended (fluid-ref f))
(show 'resumed (k) (fluid-ref f))

(define (many n acc)
  (if (= n 0) acc (many (- n 1) (+ acc (in s (lambda () (fluid-ref f)))))))
(show 'many (many 20000 0) (fluid-ref f))

(show 'wrong (catch #t (lambda () (in 'x (lambda () 1))) (lambda (key . _) key)))
