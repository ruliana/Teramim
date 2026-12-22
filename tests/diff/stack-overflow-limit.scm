;; A stack limit so small that the call of the thunk overflows it still
;; reaches the handler, interpreted or compiled.
(use-modules (system vm vm))
(define (recur) (+ 1 (recur)))
(define (limited words)
  (let ((tag (make-prompt-tag)))
    (call-with-prompt tag
      (lambda ()
        (call-with-stack-overflow-handler words recur (lambda () (abort-to-prompt tag))))
      (lambda (k) 'limit))))
(define (count words)
  (let lp ((i 0) (n 0))
    (if (= i 3000)
        n
        (lp (+ i 1)
            (if (eq? 'limit (catch #t (lambda () (limited words)) (lambda (k . r) k))) (+ n 1) n)))))
(for-each (lambda (w) (write (list w (count w))) (newline)) '(1 10 100 1000))
