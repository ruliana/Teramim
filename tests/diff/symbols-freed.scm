;; Symbols a program makes are collected when nothing holds them; those
;; something holds keep their identity (eq?) through collections.
(use-modules (ice-9 threads) (srfi srfi-1))

(define (name i) (string-append "made-" (number->string i)))
(define (churn from n)
  (do ((i from (+ i 1))) ((= i (+ from n)))
    (string->symbol (name i))))

;; Held in a list, a table, a closure, a keyword and a weak table.
(define held (map (lambda (i) (string->symbol (name i))) (iota 2000 0 7)))
(define table (make-hash-table))
(for-each (lambda (s i) (hashq-set! table s i)) held (iota 2000))
(define word (symbol->keyword (string->symbol "made-word")))
(define weak (make-weak-key-hash-table))
(for-each (lambda (s) (hashq-set! weak s (symbol->string s))) held)

(churn 0 50000)
(gc)
(churn 50000 50000)
(gc)

(display (every (lambda (s i) (eq? s (string->symbol (name i)))) held (iota 2000 0 7)))
(display (every (lambda (i) (eqv? (hashq-ref table (string->symbol (name (* 7 i)))) i)) (iota 2000)))
(display (every (lambda (s) (equal? (hashq-ref weak s) (symbol->string s))) held))
(display (eq? word (symbol->keyword (string->symbol "made-word"))))
(display (eq? (keyword->symbol word) (string->symbol "made-word")))
(newline)

;; A name that comes back after its symbol died is a new, single symbol.
(define again (string->symbol "made-1"))
(gc)
(display (eq? again (string->symbol (string #\m #\a #\d #\e #\- #\1))))
(display (symbol-interned? again))
(display (symbol-interned? (make-symbol "made-1")))
(display (eq? 'quoted (string->symbol (string-append "quo" "ted"))))
(display (eq? (symbol-append 'made- 'x) (string->symbol "made-x")))
(newline)

;; A name read from text, then used by compiled code.
(define reader-made (call-with-input-string "(fresh-name . 1)" read))
(define f (eval '(lambda (x) (eq? x 'fresh-name)) (current-module)))
(gc)
(display (f (car reader-made)))
(module-define! (current-module) (string->symbol "made-variable") 42)
(set! reader-made #f)
(gc)
(display (module-ref (current-module) (string->symbol "made-variable")))
(newline)

;; Threads agree on the symbol of a name while others are collected.
(define rounds
  (map (lambda (r)
         (let ((lists (par-map (lambda (k)
                                 (churn (* 10000 k) 3000)
                                 (map (lambda (i) (string->symbol (name (+ i (* r 100000))))) (iota 500)))
                               (iota 4))))
           (gc)
           (every (lambda (l) (every eq? l (car lists))) (cdr lists))))
       (iota 5)))
(display rounds)
(newline)

;; Generated names: uninterned ones stay apart, long and empty ones work.
(display (eq? (make-symbol "a") (make-symbol "a")))
(display (eq? (gensym) (gensym)))
(display (string-length (symbol->string (string->symbol (make-string 100000 #\λ)))))
(write (string->symbol ""))
(newline)
