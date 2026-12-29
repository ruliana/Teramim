;; What `./lab gaps` times (gaps.py), on Guile and on tera.
;;
;; A call is an expression in which the names of `kinds' stand for arguments,
;; as in (assoc kstr alstr). Most calls are found here: Guile says which
;; arguments a procedure takes (`find-calls'). Those that need a state, a port
;; or a closure are written down at the end.
(use-modules (srfi srfi-1) (srfi srfi-4) (srfi srfi-9) (srfi srfi-13) (srfi srfi-14) (srfi srfi-26)
             (rnrs bytevectors) ((rnrs base) #:select (exact vector-for-each vector-map)) (oop goops)
             (ice-9 binary-ports) (ice-9 control) ((ice-9 exceptions) #:select (raise-continuable))
             (ice-9 match) (ice-9 rdelim) (ice-9 regex) (ice-9 textual-ports) (ice-9 vlist))

;; ------------------------------------------------------------- arguments

(eval-when (expand load eval)
  ;; Those that programs pass most come first.
  (define usual
    '(i s ls key lstr v c x one lch alstr ali lsym alsym ll kstr plus id lt no snd words num short sa cs
      bv neg nil))
  (define rare '(rat big f64 u8 bits cpx))
  (define kinds (append usual rare))
  ;; Only for the calls at the end.
  (define more-kinds '(h hq hv vl vh rx rxs pt ob arr own own-accents y mid last)))

(define (key-of i)
  (string-append "key" (number->string i)))

(define (argument kind n)
  "An argument of this KIND, with N things in it."
  (define (list-of f) (map f (iota n)))
  (define (letter i) (integer->char (+ 97 (modulo i 25))))
  (define (table set! f)
    (let ((h (make-hash-table)))
      (for-each (lambda (i) (set! h (f i) i)) (iota n))
      h))
  (case kind
    ((i) (quotient n 2)) ((one) 1) ((neg) -7) ((last) (- n 1))
    ((x) 1.5) ((y) -2.25) ((rat) 7/3) ((cpx) 1.5+2.0i)
    ((big) (+ (expt 2 (* 8 n)) 12345)) ((mid) (+ (expt 2 70) n))
    ((ls) (iota n)) ((nil) '())
    ((ll) (list-of (lambda (i) (list i (+ i 1)))))
    ((lch) (list-of letter))
    ((lstr) (list-of key-of))
    ((lsym) (list-of (lambda (i) (string->symbol (key-of i)))))
    ((ali) (list-of (lambda (i) (cons i i))))
    ((alstr) (list-of (lambda (i) (cons (key-of i) i))))
    ((alsym) (list-of (lambda (i) (cons (string->symbol (key-of i)) i))))
    ((key) (string->symbol (key-of (- n 1)))) ((kstr) (key-of (- n 1)))
    ((s own) (list->string (list-of letter))) ((short) "yz")
    ((sa own-accents) (list->string (list-of (lambda (i) (if (= 0 (modulo i 7)) #\é (letter i))))))
    ((words) (string-join (map (lambda (i) (number->string (* 37 i))) (iota (max 1 (quotient n 4)))) " "))
    ((num) (number->string (+ 1000000007 n)))
    ((c) #\z) ((cs) char-set:digit)
    ((v) (list->vector (iota n)))
    ((bv) (u8-list->bytevector (list-of (lambda (i) (+ 97 (modulo i 25))))))
    ((f64) (make-f64vector n 1.5)) ((u8) (make-u8vector n 3)) ((bits) (make-bitvector n #t))
    ((arr) (make-array 1 n 2))
    ((plus) +) ((lt) <) ((id) (lambda (x) x)) ((snd) (lambda (x y) y)) ((no) (lambda (x) #f))
    ((h) (table hash-set! key-of)) ((hv) (table hashv-set! identity))
    ((hq) (table hashq-set! (lambda (i) (string->symbol (key-of i)))))
    ((vl) (list->vlist (iota n))) ((vh) (alist->vhash (argument 'alstr n)))
    ((rx) (make-regexp "([0-9]+) ([0-9]+)$")) ((rxs) (make-regexp "7[0-9]"))
    ((pt) (make-pt 1 2)) ((ob) (make <ob>))))

;; ----------------------------------------------------------------- time

(define sink #f)

(define (nanoseconds run)
  "The least time of a call, when (RUN K) makes K of them."
  (define (time k)
    (let ((start (get-internal-real-time)))
      (run k)
      (- (get-internal-real-time) start)))
  (let more ((k 1))
    (let ((t (time k)))
      (if (< t 1000000)
          (more (* k (max 2 (min 50 (quotient 1500000 (max t 1000))))))
          (/ (round (* 10. (/ (fold (lambda (_ least) (min least (time k))) t (iota 5)) k))) 10)))))

(define (report call weight run-with)
  "Print the CALL, its WEIGHT, and its time with 10 and with 1000 things, or
how it fails. Each line of the input is a turn (`side_by_side')."
  (define (try n)
    (catch #t (lambda () (nanoseconds (run-with n))) (lambda (key . _) key)))
  (read-line)
  (let* ((small (try 10)) (large (try 1000)))
    (format #t "~s\t~a\t~a\t~a\n" call weight small large)
    (force-output)))

(define-syntax timed
  (lambda (x)
    (define (used call)
      (delete-duplicates
       (let walk ((c call))
         (cond ((pair? c) (append (walk (car c)) (walk (cdr c))))
               ((or (memq c kinds) (memq c more-kinds)) (list c))
               (else '())))))
    (syntax-case x ()
      ((_ call)
       (let ((used (used (syntax->datum #'call))))
         ;; (What programs seldom pass counts a twentieth. There are two of each
         ;; argument, in turns: no compiler moves the call out.)
         (with-syntax (((a ...) (map (lambda (kind) (datum->syntax x kind)) used))
                       ((b ...) (generate-temporaries used)))
           #`(report 'call #,(expt .05 (count (cut memq <> rare) used))
                     (lambda (n)
                       (let ((a (argument 'a n)) ... (b (argument 'a n)) ...)
                         (lambda (k)
                           (let loop ((i 0) (a a) ... (b b) ...)
                             (when (< i k)
                               (set! sink call)
                               (loop (+ i 1) b ... a ...)))))))))))))

;; ---------------------------------------------------------------- search

;; What leaves the thunk of `within'. (An alarm may come when that is over.)
(define leave #f)
(sigaction SIGALRM (lambda _ (when leave (leave #f))))
(define (within seconds thunk)
  "What THUNK returns, or #f if it fails or takes longer."
  (call/ec
   (lambda (return)
     (dynamic-wind
       (lambda ()
         (set! leave return)
         (setitimer ITIMER_REAL 0 0 0 (inexact->exact (round (* 1e6 seconds)))))
       (lambda () (catch #t thunk (lambda _ #f)))
       (lambda ()
         (set! leave #f)
         (setitimer ITIMER_REAL 0 0 0 0))))))

(define seed 1)
(define (any-of l)
  (set! seed (modulo (+ (* seed 1103515245) 12345) (ash 1 40)))
  (list-ref l (modulo (ash seed -12) (length l))))

(define rank
  (let ((h (make-hash-table)))
    (for-each (lambda (kind i) (hashq-set! h kind i)) kinds (iota (length kinds)))
    (lambda (tuple) (apply + (map (lambda (kind) (hashq-ref h kind)) tuple)))))

(define (tuples arity)
  "Kinds for ARITY arguments, the usual ones first."
  (define (all l arity)
    (if (= arity 0) '(()) (append-map (lambda (rest) (map (cut cons <> rest) l)) (all l (- arity 1)))))
  (sort (if (< arity 3)
            (all kinds arity)
            (append (all (list-head kinds 10) arity)
                    (map (lambda (_) (map (lambda (_) (any-of kinds)) (iota arity))) (iota 1500))))
        (lambda (a b) (< (rank a) (rank b)))))
(define tuples-of (map (lambda (arity) (cons arity (tuples arity))) '(1 2 3)))

(define (cost f args)
  "What (F . ARGS) takes, or #f: it fails, or takes 10 ms."
  (define (time k)
    (let ((start (get-internal-real-time)))
      (do ((i 0 (+ i 1))) ((= i k)) (apply f args))
      (- (get-internal-real-time) start)))
  (within 0.05
          (lambda ()
            (let more ((k 1))
              (let ((t (time k)))
                (if (< t 20000) (more (* k 4)) (/ (min t (time k) (time k)) k)))))))

(define (find-calls names part parts)
  "Print calls to every PARTSth of NAMES, (MODULE NAME) each. A call is worth
it when it takes another time than those before it: then it does other work."
  (define small (map (lambda (kind) (cons kind (argument kind 10))) kinds))
  (define large (map (lambda (kind) (cons kind (argument kind 1000))) kinds))
  (define seen (make-hash-table))
  (define (search f)
    (match (or (procedure-minimum-arity f) '(0 0 #t))
      ((least optional rest?)
       (append-map
        (lambda (arity)
          (filter (lambda (tuple) (within 0.05 (lambda () (apply f (map (cut assq-ref small <>) tuple)) #t)))
                  (or (assv-ref tuples-of arity) '())))
        ;; (One argument is no work for + or append.)
        (if rest? (list (max least 2)) (iota (+ optional 1) least))))))
  (define (choose f tuples)
    (let next ((tuples (if (> (length tuples) 60)
                           (append (list-head tuples 30) (map (lambda (_) (any-of tuples)) (iota 30)))
                           tuples))
               (kept '()))
      (if (or (null? tuples) (= (length kept) 4))
          (map cdr kept)
          (let ((t (cost f (map (cut assq-ref large <>) (car tuples)))))
            (next (cdr tuples)
                  (if (and t (every (lambda (k) (or (> t (* 1.6 (car k))) (< (* 1.6 t) (car k)))) kept))
                      (cons (cons t (car tuples)) kept)
                      kept))))))
  (define out (current-output-port))
  ;; (Some print.)
  (set-current-output-port (%make-void-port "w"))
  (set-current-error-port (%make-void-port "w"))
  (for-each
   (match-lambda*
     (((module name) index)
      (let ((f (module-ref (resolve-interface module) name #f)))
        (when (and (procedure? f) (not (macro? f)) (not (hashq-ref seen f))
                   (not (memq name '(warn pk peek pke))) (not (string-suffix? "!" (symbol->string name))))
          (hashq-set! seen f #t)
          (when (= (modulo index parts) part)
            (for-each (lambda (tuple)
                        (write (cons (if (equal? module '(guile)) name `(@ ,module ,name)) tuple) out)
                        (newline out))
                      (reverse (choose f (search f)))))))))
   names (iota (length names)))
  (when (= part 0)
    (for-each (lambda (call) (write call out) (newline out)) written-down))
  (force-output out))

;; -------------------------------------------- calls that nobody can find

(define-record-type pt (make-pt x y) pt? (x pt-x set-pt-x!) (y pt-y))
(define-class <ob> () (a #:init-keyword #:a #:init-value 1) (b #:init-value 2))
(define-method (gen (o <ob>)) 1)
(define-method (gen (o <integer>)) 2)
(define par (make-parameter 1))
(define flu (make-fluid 1))
(define (each-of port next)
  (let loop ((n 0)) (if (eof-object? (next port)) n (loop (+ n 1)))))

(define written-down
  '((hash-ref h kstr) (hash-set! h kstr 1) (hashq-ref hq key) (hashq-set! hq key 1) (hashv-ref hv i)
    (hash-fold (lambda (k v r) (+ v r)) 0 h) (hash-count (lambda (k v) #t) h) (hash-map->list cons h)
    (string-append s short) (string-append s s s) (substring s 0 i) (string-join lstr ",") (string-split words #\space)
    (apply string-append lstr) (string->number "3.14159265358979") (symbol->string key) (string->symbol kstr)
    (call-with-output-string (lambda (p) (write ls p))) (call-with-output-string (lambda (p) (display s p)))
    (call-with-output-string (lambda (p) (write alstr p))) (with-output-to-string (lambda () (display ls)))
    (call-with-output-string (lambda (p) (do ((i 0 (+ i 1))) ((= i 100)) (write-char #\a p))))
    (call-with-input-string words read) (call-with-input-string words (lambda (p) (each-of p read-char)))
    (call-with-input-string words (lambda (p) (each-of p read))) (call-with-input-string sa get-string-all)
    (call-with-input-string words read-line) (each-of (open-bytevector-input-port bv) get-u8)
    (call-with-values open-bytevector-output-port (lambda (p get) (put-bytevector p bv) (get)))
    (format #f "~a ~a" i s) (format #f "~s" ls) (object->string ls)
    (sort ls <) (sort ls >) (sort lch char>?) (sort lstr string<?) (sort v <) (stable-sort ls >)
    (apply + ls) (apply max ls) (map id ls) (map snd ls ls) (for-each id ls) (append-map list ls) (filter-map id ls)
    (vector-map id v) (vector-for-each id v) (make-vector i 0) (make-string i #\a) (make-bytevector i 0) (make-list i 0)
    (vector-fill! v 0) (bytevector-fill! bv 0) (string-fill! own #\a)
    (regexp-exec rx words) (regexp-exec rxs words) (string-match "9+" words)
    (regexp-substitute/global #f "7" words 'pre "x" 'post)
    (bytevector-u32-ref bv 0 (endianness little)) (bytevector-ieee-double-ref bv 0 (endianness little))
    (bytevector-u8-set! bv one 5) (f64vector-set! f64 one 2.5)
    (call/cc (lambda (k) (k i))) (call/ec (lambda (k) (k i)))
    (call-with-prompt 'p (lambda () (abort-to-prompt 'p i)) (lambda (k x) x))
    (dynamic-wind (lambda () 1) (lambda () i) (lambda () 1)) (catch 'a (lambda () (throw 'a i)) (lambda (k x) x))
    (with-exception-handler (lambda (e) 1) (lambda () (raise-continuable i)))
    (with-exception-handler (lambda (e) 1) (lambda () (raise-exception i)) #:unwind? #t)
    (catch #t (lambda () i) (lambda (k . x) x)) (false-if-exception (car i))
    (parameterize ((par i)) (par)) (par) (with-fluids ((flu i)) (fluid-ref flu)) (fluid-ref flu) (fluid-set! flu i)
    (make-pt i 2) (pt-x pt) (set-pt-x! pt 5) (pt? pt)
    (slot-ref ob 'a) (slot-set! ob 'a 5) (gen ob) (gen i) (make <ob> #:a i) (is-a? ob <ob>)
    (call-with-values (lambda () (values i 2)) +) (force (delay i))
    (string-ref s one) (string-ref sa last) (string-set! own one #\a) (string-set! own-accents one #\é)
    (vector-ref v one) (vector-set! v one 3) (list-ref ls i) (list-tail ls i) (list-head ls i)
    (vlist-cons i vl) (vlist-ref vl i) (vhash-assoc kstr vh) (vhash-cons kstr 1 vh) (vlist-fold + 0 vl)
    (+ i 5) (- i 5) (* i 5) (quotient i 3) (remainder i 3) (modulo i 3) (modulo neg 5) (= i 5) (< i 5) (< x y) (+ x y) (* x y) (/ x y)
    (expt x i) (expt 3 i) (* big big) (+ big big) (quotient big mid) (exact->inexact rat) (exact (floor x))
    (sqrt i) (gcd i 36) (ash i -1) (ash mid 3) (logand big 255) (number->string i 16) (round x)
    (assoc kstr alstr) (assoc-ref alstr kstr) (assq key alsym) (assq-ref alsym key) (assv last ali)
    (member kstr lstr) (memq key lsym) (memv last ls)
    (array-ref arr one 1) (array-set! arr 5 one 1) (make-array 0 i 2) (array-map! arr + arr arr) (array-for-each id v)
    (string-tokenize words) (string-contains s "zz") (string-index s #\z) (string-index s no) (string-map char-upcase s)
    (string-for-each id s) (string-fold cons '() s) (string-hash s) (hash lstr 1000)
    (equal? ls ls) (equal? s s) (equal? v v) (equal? lstr lstr) (string-pad num 20) (string-pad num 20 #\0)
    (symbol-append key 'x) (gensym) (list 1 2 3 i) (vector 1 2 3 i) (cons* 1 2 ls)
    (let loop ((l ls) (r '())) (if (null? l) r (loop (cdr l) (cons (car l) r)))) (let loop ((n 0)) (if (< n 100) (loop (+ n 1)) n))
    (match ls ((a b . rest) a) (_ #f)) (match ll (((a b) ...) b) (_ #f)) `(a ,i ,@ls b)
    ((case-lambda ((a) a) ((a b) b)) i 2) ((lambda* (a #:optional (b 2)) b) i) ((lambda* (#:key (a 1) (b 2)) b) #:b i)
    ((lambda l (car l)) i 2 3)))
