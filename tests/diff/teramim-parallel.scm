;; (teramim parallel): the parts of a loop that finishes on several cores.
(use-modules (teramim parallel))

(define (work x)
  (let loop ((i 0) (a x)) (if (< i 2000) (loop (+ i 1) (modulo (+ (* a 31) i) 1009)) a)))
(define-syntax-rule (show e) (begin (write e) (newline)))

(show (map pure? (list work car display (lambda (x) (set! work x)))))

(define n 1000)
(define (chunks f)
  ;; Where the loop in order takes over, and the results before that.
  (define start #f)
  (in-chunks 5000 n
             (lambda (at count)
               (set! start at)
               (lambda (k)
                 (let loop ((i (at k)) (out '()))
                   (if (< i (at (+ k 1))) (loop (+ i 1) (cons (f i) out)) (reverse out)))))
             (lambda (next)
               (let loop ((k 0) (out '()))
                 (let ((r (next k)))
                   (if r (loop (+ k 1) (append out (car r))) (list (start k) out)))))))
(define all (map work (iota n)))
(show (equal? (chunks work) (list n all)))
;; A chunk that raises, before one that never returns.
(let ((r (chunks (lambda (i) (cond ((= i 700) (car i)) ((> i 900) (let l () (l))) (else (work i)))))))
  (show (<= 0 (- 700 (car r)) 500))
  (show (equal? (cadr r) (list-head all (car r)))))
;; Stop early: the rest is not waited for.
(show (in-chunks 5000 n
                 (lambda (at count) (lambda (k) (if (> k 1) (let l () (l)) (at k))))
                 (lambda (next) (list (next 0) (pair? (next 1)) (next 0)))))
;; Entered again through a continuation: the loop in order takes over.
(let ((again #f) (times 0))
  (let ((r (in-chunks 5000 n (lambda (at count) (lambda (k) k))
                      (lambda (next)
                        (call/cc (lambda (k) (set! again k)))
                        (next 0)))))
    (set! times (+ times 1))
    (show r)
    (if (= times 1) (again #f))))

(let ((start (loop-start work 100000)))
  (if start
      (begin
        (work 1) (let wait ((i 0)) (if (< i 100000) (wait (+ i 1))))
        (show (let ((left (loop-left start 1 (lambda () 1000) work))) (and (integer? left) (> left 0))))
        (show (loop-left start 1 (lambda () 1000) display))
        (show (loop-left start 1 (lambda () #f) work)))
      (for-each (lambda (x) (show x)) '(#t in-order in-order))))
