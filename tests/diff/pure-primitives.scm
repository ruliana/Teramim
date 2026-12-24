;;; The primitives that `%pure?' trusts to have no effect
;;; (docs/architecture.md 10.6).  rvm-only.
;;;
;;; The list is the recorded output: a primitive that gets a PURE or
;;; ALLOCATES flag shows here, to be judged by its name.  Then each one is
;;; called, twice, with every kind of argument it may take: whatever it
;;; answers, the arguments and the global state must print as before, and
;;; the second answer must print as the first.  (Not the `%' ones: they
;;; trust their callers' arguments.)
(use-modules (srfi srfi-1) (srfi srfi-9) (ice-9 atomic) (ice-9 weak-vector)
             (rnrs bytevectors))

(define primitives
  (let lp ((i 0) (acc '()))
    (let ((p (%primitive-ref i)))
      (if p (lp (+ i 1) (if (%pure? p) (cons p acc) acc)) (reverse acc)))))

;; One that reads more than its arguments has a star: `%effect-of' tells.
(for-each (lambda (n) (display n) (newline))
          (sort (map (lambda (p)
                       (string-append (symbol->string (procedure-name p)) (if (%effect-of p #t) " *" "")))
                     primitives)
                string<?))

(define-record-type point (make-point x y) point? (x point-x set-point-x!) (y point-y))

(define (named x) x)
(set-procedure-property! named 'note (list 1 2))
(define table (make-hash-table))
(hash-set! table 'a (list 1 2))
(hash-set! table 1 "one")
(define weak (make-weak-key-hash-table))
(define port (open-input-string "some (text) 12\nmore"))
(read-char port)
(define out (open-output-string))
(write 'x out)

(define pool
  (list 0 1 2 -3 5/2 1.5 #\a #t '() 'sym #:key "" (string-copy "b,a c") (list 3 1 2)
        (list (cons 'a 1) (cons 1 2)) (cons 1 2) (vector 3 1 2) (vector) table weak
        (bytevector-copy #vu8(1 2 3 4 5 6 7 8)) (make-bitvector 9 #t) (char-set #\a #\b)
        (make-fluid 7) (make-atomic-box 8) (make-variable 9) (make-point 1 (list 2)) named car
        port out (seed->random-state 42) (weak-vector 1 2) (make-array 1 2 2) (current-module)))

;; X as text, objects by what they hold; cut off where a store made a cycle.
(define* (show x #:optional (left 6))
  (define (in y) (show y (- left 1)))
  (cond ((= left 0) "...")
        ((module? x) "module")
        ((hash-table? x) (in (sort (map in (hash-map->list cons x)) string<?)))
        ((pair? x)
         (let lp ((x x) (n 50) (acc '()))
           (if (and (pair? x) (> n 0))
               (lp (cdr x) (- n 1) (cons (in (car x)) acc))
               (string-append "(" (string-join (reverse acc)) " . " (if (pair? x) "..." (in x)) ")"))))
        ((vector? x) (in (vector->list x)))
        ((eq? x port) (in (list (port-line x) (port-column x) (peek-char x))))
        ((eq? x out) (get-output-string x))
        ((fluid? x) (in (list 'fluid (fluid-ref x))))
        ((atomic-box? x) (in (list 'box (atomic-box-ref x))))
        ((variable? x) (in (list 'variable (and (variable-bound? x) (variable-ref x)))))
        ((procedure? x) (in (list 'procedure (procedure-name x))))
        ((point? x) (in (list 'point (point-x x) (point-y x))))
        (else (object->string x))))

(define (state)
  (string-append (show pool) (show (procedure-properties named))
                 (number->string (random 1000000 (copy-random-state)))
                 (show (list (current-output-port) (current-input-port) (current-error-port)))
                 (setlocale LC_ALL)))

;; What a call answers, as text without the addresses.
(define (answer p args)
  (define (strip s)
    (let ((i (string-index s #\<))) (if i (string-take s i) s)))
  (catch #t
    (lambda () (call-with-values (lambda () (apply p args)) (lambda vals (strip (show vals)))))
    (lambda (key . rest) (symbol->string key))))

(define seed (seed->random-state 1))
(define (pick) (list-ref pool (random (length pool) seed)))

;; Calls with N arguments: all of them up to two, else 1500 at random.
(define (calls n)
  (case n
    ((0) '(()))
    ((1) (map list pool))
    ((2) (append-map (lambda (a) (map (lambda (b) (list a b)) pool)) pool))
    (else (list-tabulate 1500 (lambda (_) (list-tabulate n (lambda (_) (pick))))))))
(define all-calls (list->vector (map calls (iota 7))))

(define (check p)
  (define (wrong why)
    (format #t "~a ~a~%" (procedure-name p) why)
    #f)
  (let* ((arity (procedure-minimum-arity p))
         (low (first arity))
         (high (if (third arity) (+ low 2) (+ low (second arity))))
         (before (state)))
    (for-each
     (lambda (n)
       (for-each (lambda (args) (false-if-exception (apply p args)))
                 (vector-ref all-calls n)))
     (iota (+ 1 (- (min 6 high) low)) low))
    (cond ((not (string=? before (state))) (wrong "changes its arguments or the state"))
          ((find (lambda (args) (not (string=? (answer p args) (answer p args))))
                 (map (lambda (_) (list-tabulate low (lambda (_) (pick)))) (iota 40)))
           (wrong "answers differently the second time"))
          (else #t))))

(setlocale LC_ALL "C.UTF-8")
(write (list 'without-effects?
             (every check
                      (remove (lambda (p) (string-prefix? "%" (symbol->string (procedure-name p))))
                              primitives))))
(newline)
