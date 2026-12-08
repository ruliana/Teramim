;; data: association lists and list operations
(define keys (map (lambda (i) (string->symbol (string-append "k" (number->string i)))) (iota 200)))
(define al (map cons keys (iota 200)))
(define sal (map (lambda (p) (cons (symbol->string (car p)) (cdr p))) al))
(define (run)
  (let lp ((r 0) (s 0))
    (if (= r 200000) s
        (let ((k (list-ref keys (modulo (* r 13) 200))))
          (lp (+ r 1)
              (+ s (cdr (assq k al))
                 (cdr (assoc (symbol->string k) sal))
                 (length (alist-delete k (list-head al 20) eq?))))))))
(use-modules (srfi srfi-1))
(display (run)) (newline)
