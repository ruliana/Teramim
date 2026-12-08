;; dispatch: raising and catching exceptions
(use-modules (srfi srfi-34))
(define (risky i)
  (cond ((= 0 (modulo i 3)) (raise-exception (make-exception-with-message "three")))
        ((= 0 (modulo i 5)) (throw 'five i))
        (else i)))
(define (run n)
  (let lp ((i 1) (s 0))
    (if (> i n) s
        (lp (+ i 1)
            (+ s (catch 'five
                   (lambda ()
                     (with-exception-handler
                      (lambda (e) 1)
                      (lambda () (risky i))
                      #:unwind? #t))
                   (lambda (k v) 2)))))))
(display (run 1000000)) (newline)
(display (let lp ((i 0) (s 0))
           (if (= i 300000) s
               (lp (+ i 1) (+ s (guard (e ((string? e) 1) ((symbol? e) 2))
                                  (raise (if (even? i) "x" 'y))))))))
(newline)
