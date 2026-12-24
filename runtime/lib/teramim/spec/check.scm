;;; (teramim spec check) -- tries functions made with `define/spec' on
;;; generated inputs, and shrinks an input that breaks a promise.
;;;
;;; A generator is a procedure of DRAW; (draw N) is an integer in [0, N].
;;; All it does follows from the numbers it drew, so a failing input is a
;;; list of numbers, and shrinking works on that list alone: leave some
;;; out, make some smaller, run the generators again.  Every generator is
;;; written so that smaller numbers, and fewer of them, mean a simpler
;;; value.  Nothing else in here knows how to shrink.

(define-module (teramim spec check)
  #:use-module (srfi srfi-1)
  #:use-module (srfi srfi-26)
  #:use-module (ice-9 match)
  #:use-module (rnrs bytevectors)
  #:use-module ((teramim spec) #:select (flonum? single?))
  #:export (check-named check-specs))

(define generators (@@ (teramim spec) generators))
(define (promises) (@@ (teramim spec) promises))

;;; ------------------------------------------------------------------
;;; Generators

(define (give-up) (throw 'discard))

;; An item of a vector of alternatives, the simplest first.
(define (pick draw . alternatives)
  ((list-ref alternatives (draw (1- (length alternatives))))))

(define (in-range draw lo hi)
  ;; From the number closest to 0, mostly near it or near an end.
  (let* ((base (cond ((<= lo 0 hi) 0) ((< 0 lo) lo) (else hi)))
         (up (- hi base)) (down (- base lo)))
    (define (away limit sign)
      (+ base (* sign (pick draw
                            (lambda () (draw (min limit 10)))
                            (lambda () (draw (min limit 1000)))
                            (lambda () (draw limit))
                            (lambda () (- limit (draw (min limit 3))))))))
    (when (< hi lo) (give-up))
    (if (or (zero? down) (and (positive? up) (zero? (draw 1))))
        (away up 1)
        (away down -1))))

;; Any size, and often around the ends of the machine's kinds of numbers.
(define (any-integer draw)
  (pick draw
        (lambda () (in-range draw -100 100))
        (lambda () (in-range draw (- (expt 2 31)) (expt 2 31)))
        (lambda ()
          (let ((n (+ (expt 2 (list-ref '(61 62 63 64 100) (draw 4))) (- (draw 4) 2))))
            (if (zero? (draw 1)) n (- n))))))

(define (any-flonum draw)
  (pick draw
        (lambda () (exact->inexact (in-range draw -100 100)))
        (lambda () (exact->inexact (/ (in-range draw -10000 10000) (expt 2 (draw 10)))))
        (lambda () (/ (exact->inexact (in-range draw -1000000 1000000)) (1+ (draw 1000))))
        (lambda () (list-ref '(-0.0 1e-310 1e-20 9007199254740993.0 1e300 +inf.0 -inf.0 +nan.0) (draw 7)))))

(define (any-fraction draw)
  (/ (in-range draw -100 100) (1+ (draw 20))))

(define (any-char draw)
  (integer->char
   (pick draw
         (lambda () (+ 97 (draw 25)))
         (lambda () (+ 32 (draw 94)))
         (lambda () (draw 31))
         (lambda () (list-ref '(#xe9 #x3bb #x20ac #x1f600 #x301 #xdf) (draw 5))))))

;; Each element follows a number that is not 0: a list gets shorter by
;; leaving numbers out.
(define (some draw element)
  (let loop ((l '()) (room (list-ref '(5 20 100) (draw 2))))
    (if (or (zero? room) (zero? (draw 6)))
        (reverse! l)
        (loop (cons (element) l) (1- room)))))

(define (any-datum draw)
  (pick draw
        (lambda () (any-integer draw))
        (lambda () #f)
        (lambda () '())
        (lambda () (any-flonum draw))
        (lambda () (string->symbol (list->string (list (any-char draw)))))
        (lambda () (list->string (some draw (lambda () (any-char draw)))))
        (lambda () (some draw (lambda () (in-range draw 0 9))))
        (lambda () (any-char draw))))

(define (any-number draw)
  (pick draw (lambda () (any-integer draw)) (lambda () (any-flonum draw)) (lambda () (any-fraction draw))))

(define-syntax-rule (define-known (predicate draw e) ...)
  (begin (hashq-set! generators predicate (lambda () (lambda (draw) e))) ...))
(define-known
  (exact-integer? draw (any-integer draw))
  (integer? draw (pick draw (lambda () (any-integer draw)) (lambda () (exact->inexact (in-range draw -1000 1000)))))
  (rational? draw (pick draw (lambda () (any-integer draw)) (lambda () (any-fraction draw)) (lambda () (/ (in-range draw -1000 1000) 8.0))))
  (real? draw (any-number draw))
  (number? draw (any-number draw))
  (exact? draw (pick draw (lambda () (any-integer draw)) (lambda () (any-fraction draw))))
  (inexact? draw (any-flonum draw))
  (positive? draw (abs (any-number draw)))
  (negative? draw (- (abs (any-number draw))))
  (zero? draw (pick draw (lambda () 0) (lambda () 0.0)))
  (even? draw (* 2 (any-integer draw)))
  (odd? draw (1+ (* 2 (any-integer draw))))
  (boolean? draw (= 1 (draw 1)))
  (char? draw (any-char draw))
  (string? draw (list->string (some draw (lambda () (any-char draw)))))
  (symbol? draw (string->symbol (list->string (cons (integer->char (+ 97 (draw 25))) (some draw (lambda () (any-char draw)))))))
  (keyword? draw (symbol->keyword (string->symbol (string (integer->char (+ 97 (draw 25)))))))
  (null? draw '())
  (pair? draw (cons (any-datum draw) (some draw (lambda () (any-datum draw)))))
  (list? draw (some draw (lambda () (any-datum draw))))
  (vector? draw (list->vector (some draw (lambda () (any-datum draw)))))
  (bytevector? draw (u8-list->bytevector (some draw (lambda () (draw 255))))))
;; (`flonum?' is a macro where it is applied: the procedure is a value of its own.)
(hashq-set! generators flonum? (lambda () any-flonum))
(hashq-set! generators single?
  (lambda () (lambda (draw) (exact->inexact (/ (in-range draw -1000000 1000000) (expt 2 (draw 10)))))))

(define (nearly-meets? s x)
  "Whether X, made for the first of several specs, meets another one, S."
  (match s
    (('and s ...) (every (lambda (s) (nearly-meets? s x)) s))
    (('or s ...) (any (lambda (s) (nearly-meets? s x)) s))
    (('between lo hi) (and (exact-integer? x) (<= lo x hi)))
    (('one-of v ...) (and (memv x v) #t))
    (('list-of s) (and (list? x) (every (lambda (x) (nearly-meets? s x)) x)))
    (('vector-of s) (and (vector? x) (nearly-meets? (list 'list-of s) (vector->list x))))
    ((? procedure? p) (p x))))

(define (generate s draw)
  (match s
    (('between lo hi) (in-range draw lo hi))
    (('one-of v ...) (list-ref v (draw (1- (length v)))))
    (('or s ...) (generate (list-ref s (draw (1- (length s)))) draw))
    (('and s . more)
     (let loop ((tries 20))
       (if (zero? tries) (give-up))
       (let ((x (generate s draw)))
         (if (every (lambda (s) (false-if-exception (nearly-meets? s x))) more) x (loop (1- tries))))))
    (('list-of s) (some draw (lambda () (generate s draw))))
    (('vector-of s) (list->vector (some draw (lambda () (generate s draw)))))
    (('built-by make s ...) (apply make (map-in-order (lambda (s) (generate s draw)) s)))
    ((? procedure? p)
     (match (hashq-ref generators p)
       (#f (error "no generator for this predicate (define-generator makes one):" p))
       (thunk (let ((g (thunk))) (if (procedure? g) (if (hashq-ref generators g) (generate g draw) (g draw)) (generate g draw))))))))

;;; ------------------------------------------------------------------
;;; Trying and shrinking

;; What came of one input: a pair of the arguments and what is wrong with
;; them, or #f, or `discard'.  DRAW decides the input.
(define (try-once promise draw)
  (match promise
    (#(proc specs requires requires-text gives? gives-text ensures ensures-text _)
     (catch 'discard
       (lambda ()
         (let* ((args (map-in-order (lambda (s) (generate (cdr s) draw)) specs))
                (shown (map (lambda (x) (object->string x)) args)))
           (unless (false-if-exception (apply requires args)) (give-up))
           (let* ((failed #f)
                  (result (catch #t
                            (lambda () (apply proc args))
                            (lambda (key . rest)
                              (set! failed (cons key rest))))))
             (define (wrong why) (cons shown why))
             (cond
              (failed
               (wrong (string-append "it raised " (call-with-output-string (lambda (p) (print-exception p #f (car failed) (cdr failed)))))))
              ((not (false-if-exception (gives? result)))
               (wrong (format #f "it gave ~S, which is not ~S\n" result gives-text)))
              ((not (false-if-exception ((apply ensures args) result)))
               (wrong (format #f "it gave ~S, which breaks ~S\n" result ensures-text)))
              (else #f)))))
       (lambda _ 'discard)))))

;; TRY with numbers from LIST (0 when they end), each cut to its range.
(define (replay try numbers)
  (let ((used '()) (left numbers))
    (let ((r (try (lambda (n)
                    (let ((x (if (pair? left) (min n (car left)) 0)))
                      (if (pair? left) (set! left (cdr left)))
                      (set! used (cons x used))
                      x)))))
      (values (and (pair? r) r) (reverse! used)))))

(define (shrink try numbers why)
  (let ((budget 3000))
    ;; Is LIST still a failure?  Then it is the new best.
    (define (better! l)
      (and (positive? budget)
           (begin
             (set! budget (1- budget))
             (call-with-values (lambda () (replay try l))
               (lambda (r used)
                 (and r (simpler? used numbers)
                      (begin (set! numbers used) (set! why r) #t)))))))
    (define (without l at k) (append (take l at) (drop l (min (length l) (+ at k)))))
    (define (with l at x) (append (take l at) (cons x (drop l (1+ at)))))
    (define (delete k)
      (let loop ((at (- (length numbers) k)))
        (when (>= at 0)
          (better! (without numbers (min at (length numbers)) k))
          (loop (1- at)))))
    (define (lower at)
      (when (< at (length numbers))
        (let ((x (list-ref numbers at)))
          (unless (or (zero? x) (better! (with numbers at 0)))
            ;; The smallest that fails, if there is one place where it starts.
            (let loop ((lo 0) (hi x))
              (when (< (1+ lo) hi)
                (let ((mid (quotient (+ lo hi) 2)))
                  (if (and (< at (length numbers)) (better! (with numbers at mid))) (loop lo mid) (loop mid hi)))))))
        (lower (1+ at))))
    (let loop ()
      (let ((before numbers))
        (for-each delete '(8 7 6 5 4 3 2 1))
        (lower 0)
        (unless (equal? before numbers) (loop))))
    why))

;; Fewer numbers, or as many and smaller where they first differ.
(define (simpler? a b)
  (let ((m (length a)) (n (length b)))
    (or (< m n)
        (and (= m n)
             (let loop ((a a) (b b))
               (and (pair? a)
                    (or (< (car a) (car b))
                        (and (= (car a) (car b)) (loop (cdr a) (cdr b))))))))))

;; (Guile proves nothing.)
(define effect-of
  (if (defined? '%effect-of) (module-ref (resolve-module '(guile)) '%effect-of) (const #f)))

;; What keeps PROC from being proven pure, as text: the calls that lead
;; there; #f if it is.
(define (impurity proc)
  (define (name x) (if (procedure? x) (procedure-name x) x))
  (let ((path (effect-of proc)))
    (and path
         (let* ((calls (cons (procedure-name proc) (filter-map name (cdr (drop-right path 1)))))
                (end (last path))
                (hidden? (and (symbol? end) (string-prefix? "%" (symbol->string end)))))
           (string-append
            (string-join (map (cut format #f "~S" <>) calls) " calls ")
            (cond (hidden? "")
                  ((eq? end 'box-set!)
                   (if (null? (cdr calls)) " sets a variable" ", which sets a variable"))
                  ((symbol? end) (format #f " calls ~S" end))
                  ((equal? end "unknown procedure") " calls an unknown procedure")
                  (else (string-append ": " end))))))))

(define* (check-promise name promise #:key (count 100) (seed 1) (port (current-output-port)))
  (define state (seed->random-state seed))
  (define effect (and (vector-ref promise 8) (impurity (vector-ref promise 0))))
  (when effect
    (format port "~A: not proven pure: ~A\n" name effect))
  (define (try draw) (try-once promise draw))
  (let loop ((done 0) (tried 0))
    (cond
     ((= done count)
      (format port "~A: ~A inputs passed\n" name count)
      (not effect))
     ((= tried (* 20 count))
      (format port "~A: only ~A of ~A inputs met the requirements\n" name done tried)
      #f)
     (else
      (let* ((numbers '())
             (r (try (lambda (n)
                       (let ((x (random (1+ n) state)))
                         (set! numbers (cons x numbers))
                         x)))))
        (cond
         ((pair? r)
          (let ((r (shrink try (reverse numbers) r)))
            (format port "~A: failed after ~A inputs, simplest one found:\n  (~A)\n  ~A"
                    name (1+ done) (string-join (cons (symbol->string name) (car r))) (cdr r)))
          #f)
         (else (loop (if r done (1+ done)) (1+ tried)))))))))

(define (promise-of name)
  (or (assq-ref (promises) name)
      (error "no function of this name was made with define/spec:" name)))

(define (check-named name . options)
  "Try the function NAME (a symbol), made with `define/spec', on
generated inputs.  #:count is how many (100), #:seed picks others.
Prints what came of it; #t if nothing broke a promise."
  (apply check-promise name ((promise-of name)) options))

(define (check-specs . options)
  "`check-named' for every function made with `define/spec'."
  (and-map identity
           (map-in-order (lambda (name) (apply check-named name options))
                         (reverse (map car (promises))))))
