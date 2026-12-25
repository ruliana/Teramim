;; Objects that are alive at the first collection are not traced again
;; while the heap is small: what is stored into them later must live, and
;; what they alone hold must still be found dead.
(use-modules (srfi srfi-9) (ice-9 threads) (ice-9 atomic))
(define-record-type <box> (make-box a b) box? (a box-a set-box-a!) (b box-b set-box-b!))

(define vec (make-vector 50 #f))
(define lst (iota 50))
(define rec (make-box #f #f))
(define tab (make-hash-table))
(define weak-key (make-weak-key-hash-table))
(define weak-value (make-weak-value-hash-table))
(define fluid (make-fluid #f))
(define cell (make-atomic-box #f))
(define (counter) (let ((kept '())) (lambda (x) (if x (set! kept (cons x (if (pair? kept) (list (car kept)) '())))) kept)))
(define keep (counter))
(define str (make-string 10 #\a))
;; Garbage enough for some collections, in a small heap.
(define sink #f)
(define (churn n)
  (do ((i 0 (+ i 1))) ((= i n)) (set! sink (make-vector 20 i)) (set! sink (list i sink))))

(churn 60000)                           ; everything above is old now

(define (fresh i) (list i (number->string i) (make-vector 3 i)))
(define (store! i)
  (vector-set! vec (modulo i 50) (fresh i))
  (set-car! (list-tail lst (modulo i 50)) (fresh i))
  (set-box-a! rec (fresh i))
  (set-box-b! rec (box-a rec))
  (hash-set! tab (modulo i 200) (fresh i))
  (hashq-set! weak-key vec (fresh i))
  (hash-set! weak-value 'here (vector-ref vec (modulo i 50)))
  (fluid-set! fluid (fresh i))
  (atomic-box-set! cell (fresh i))
  (keep (fresh i))
  (string-set! str (modulo i 10) (integer->char (+ 955 (modulo i 10)))))
(define (check i)
  (list (vector-ref vec (modulo i 50)) (list-ref lst (modulo i 50)) (box-a rec) (eq? (box-a rec) (box-b rec))
        (hash-ref tab (modulo i 200)) (hashq-ref weak-key vec) (hash-ref weak-value 'here)
        (fluid-ref fluid) (atomic-box-ref cell) (keep #f) str))
(do ((i 0 (+ i 1))) ((= i 300)) (store! i) (churn 500))
(write (check 299)) (newline)
(write (map (lambda (i) (car (vector-ref vec i))) (iota 50))) (newline)
(write (apply + (map (lambda (i) (car (hash-ref tab i))) (iota 200)))) (newline)

;; Appending to an old list, whose head goes: the rest may be collected.
(define stream (list 0))
(churn 60000)
(let loop ((i 1) (tail stream))
  (set! stream tail)
  (when (< i 200000)
    (set-cdr! tail (list i))
    (loop (+ i 1) (cdr tail))))
(write stream) (newline)

;; An old object that dies: `(gc)' finds it.
(define g (make-guardian))
(define old (vector 'guarded 1))
(g old)
(churn 60000)
(set! old #f)
(define (dead) (gc) (or (g) (begin (churn 1000) (dead))))
(write (dead)) (newline)

;; The same stores while other threads and futures allocate.
(define results
  (par-map (lambda (k) (do ((i 0 (+ i 1))) ((= i 200) k)
                         (vector-set! vec k (fresh (+ k i))) (churn 50)))
           (iota 8)))
(write results) (newline)
(write (map (lambda (k) (vector-ref vec k)) (iota 8))) (newline)
