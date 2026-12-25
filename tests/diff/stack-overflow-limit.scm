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

;; While the handler runs, the limit is the one from before: it may go deep.
;; An unwinder that overflows after it has the small limit again, not the
;; rest of the stack.
(define (deep n) (if (= n 0) 0 (+ 1 (deep (- n 1)))))
(define (depth-in-unwinder words)
  (define most 0)
  (define (down n) (set! most (max most n)) (+ 1 (down (+ n 1))))
  (catch 'done
    (lambda ()
      (call-with-stack-overflow-handler words
        (lambda () (dynamic-wind (lambda () #t) recur (lambda () (down 0))))
        (lambda () (throw 'done (deep 100000)))))
    (lambda (key n) (list n (< most 100000)))))
(for-each (lambda (w) (write (list w (depth-in-unwinder w))) (newline)) '(1 100 10000))
