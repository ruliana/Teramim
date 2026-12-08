;; dispatch: generators built on call/cc, and on prompts
(define (make-gen lst)
  (define return #f)
  (define (gen)
    (call/cc (lambda (r)
               (set! return r)
               (for-each (lambda (x) (call/cc (lambda (k) (set! gen (lambda () (k #f))) (return x)))) lst)
               (return 'done))))
  (lambda () (gen)))
(define (sum-gen g)
  (let lp ((s 0)) (let ((x (g))) (if (eq? x 'done) s (lp (+ s x))))))
(define tag (make-prompt-tag))
(define (prompt-gen lst)
  ;; Each step resumes the walk inside a fresh prompt.
  (define resume
    (lambda (_) (for-each (lambda (x) (abort-to-prompt tag x)) lst) 'done))
  (lambda ()
    (call-with-prompt tag
      (lambda () (resume #f))
      (lambda (k x) (set! resume k) x))))
(define l (iota 1000))
(let lp ((i 0) (s 0))
  (if (= i 300) (begin (display s) (newline))
      (lp (+ i 1) (+ s (sum-gen (make-gen l)) (sum-gen (prompt-gen l))))))
