;; Automatic parallelism of `map' (docs/architecture.md 10.6): a long loop
;; over a pure procedure finishes in parallel on Teramim. The output must
;; be what the loop in order prints.
(use-modules ((srfi srfi-1) #:prefix s1:) (ice-9 control) (ice-9 exceptions))

(define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
(define (work x) (fib (+ 12 (modulo x 7))))
(define l (iota 300))

(define (check map name)
  (display name) (newline)
  (display (map work l)) (newline)
  (display (map (lambda (x) (list x (number->string x))) l)) (newline)
  (display (map (lambda (x y) (+ (work x) y)) l (reverse l))) (newline)
  (display (map (lambda (x y z) (+ (work x) y z)) l l l)) (newline)
  (display (map work '())) (display (map work '(3))) (display (map work '(3 4))) (newline)
  ;; Few elements, each of them long.
  (display (map fib '(20 21 19 20 3))) (newline)
  ;; The list that comes back is new, whatever its length.
  (let ((r (map work l)))
    (set-cdr! (list-tail r 298) (list 'end))
    (display (list (length r) (list-tail r 297))) (newline))
  ;; The error is the first one, also when a later element raises too or
  ;; never returns; a handler sees it once, before the stack unwinds.
  (display (catch 'first
             (lambda ()
               (map (lambda (x)
                      (cond ((= x 170) (throw 'first x))
                            ((= x 171) (throw 'second x))
                            ((= x 190) (let loop () (loop)))
                            (else (work x))))
                    l))
             (lambda (key x) (list key x))
             (lambda (key x) (display "handler ") (display x) (newline))))
  (newline)
  ;; A handler that returns a value for the element.
  (display (with-exception-handler
               (lambda (e) (display (list 'instead-of e)) (- e))
             (lambda ()
               (map (lambda (x) (if (memv x '(100 250)) (raise-continuable x) (work x))) l))))
  (newline)
  ;; Effects happen in order, once.
  (let ((seen '()))
    (map (lambda (x) (work x) (set! seen (cons x seen)) x) l)
    (display (equal? seen (reverse l))) (newline))
  ;; A continuation taken inside is entered again: the first list stays.
  (let* ((k #f) (count 0)
         (r (map (lambda (x) (if (= x 200) (call/cc (lambda (c) (set! k c) x)) (work x))) l)))
    (set! count (+ count 1))
    (display (list count (list-ref r 199) (list-ref r 200) (list-ref r 201)))
    (if (< count 3) (k (* 1000 count))))
  (newline)
  (display (call/ec (lambda (out) (map (lambda (x) (if (= x 222) (out 'left) (work x))) l)))) (newline)
  ;; Dynamic state, and loops inside loops.
  (let ((p (make-parameter 1)))
    (display (apply + (parameterize ((p 10)) (map (lambda (x) (+ (p) (work x))) l))))
    (newline))
  (display (map (lambda (i) (apply + (map (lambda (j) (+ i (work j))) (list-head l 60)))) (iota 12))) (newline)
  ;; What is no list, and no procedure.
  (for-each
   (lambda (thunk)
     (display (catch #t thunk (lambda (key . args) (cons key (cadr args))))) (newline))
   (list (lambda () (map work 5))
         (lambda () (map work '(1 2 . 3)))
         (lambda () (map 5 '(1 2)))
         (lambda () (map (lambda (x y) x) l)))))

(check map "map")
(check s1:map "srfi-1 map")
(display (catch #t (lambda () (map work l '(1 2))) (lambda (key . args) key))) (newline)
(display (s1:map (lambda (x y) (+ (work x) y)) l '(1 2 3))) (newline)
(display (procedure-name map)) (newline)
(display (procedure-minimum-arity map)) (newline)

;; What a signal handler throws while the loop runs is not lost.
(display (catch 'alarm
           (lambda ()
             (sigaction SIGALRM (lambda (sig) (throw 'alarm 'rang)))
             (setitimer ITIMER_REAL 0 0 0 50000)
             (let loop ((n 0))
               (map work l)
               (loop (+ n 1))))
           (lambda args args)))
(newline)
