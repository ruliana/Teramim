;; A program that forgets to close its files: when no descriptor is
;; left, a collection closes the ports that nothing refers to. Ports in
;; use are not closed: with them the error is the system's.
(setrlimit 'nofile 100 100)
(define (open) (open-file "/dev/null" "r"))
(do ((i 0 (+ i 1))) ((= i 1000)) (open))
(display "1000 opened\n")
(define ports '())
(display (catch 'system-error
           (lambda () (let loop () (set! ports (cons (open) ports)) (loop)))
           (lambda args (= (system-error-errno args) EMFILE))))
(newline)
(display (and-map (lambda (p) (eof-object? (read-char p))) ports))
(newline)
(set! ports '())
(display (port? (open)))
(newline)
