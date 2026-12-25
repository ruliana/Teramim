;;; Soak (docs/final-push.md, M12 step 4): one process runs a mix of
;;; everything that allocates for SECONDS and samples its resident set
;;; 30 times.  A leak shows as growth between the middle third of the
;;; samples and the last; flat means the last third's median is within
;;; 10% (or 8 MiB) of the middle third's, plus the known per-thread
;;; record below.
;;; Usage: tera tests/soak/soak.scm [SECONDS]   (default 60)
(use-modules (ice-9 threads) (ice-9 futures) (ice-9 rdelim) (ice-9 match)
             (srfi srfi-1) (fibers) (fibers channels))

(define seconds
  (match (command-line) ((_ s . _) (string->number s)) (_ 60)))

(define (rss-kib)
  (* 4 (call-with-input-file "/proc/self/statm"
         (lambda (p) (read p) (read p)))))

(define (churn n)                       ; lists, vectors, strings, tables
  (let ((t (make-hash-table)))
    (do ((i 0 (+ i 1))) ((= i n))
      (hash-set! t (number->string i 16) (make-vector (modulo i 50) i)))
    (hash-count (const #t) t)))

(define (text n)                        ; ports and strings, non-ASCII too
  (let ((s (call-with-output-string
             (lambda (p) (do ((i 0 (+ i 1))) ((= i n)) (write (list i "λx" 1.5 'sym) p) (newline p))))))
    (call-with-input-string s
      (lambda (p) (let loop ((k 0)) (if (eof-object? (read-line p)) k (loop (+ k 1))))))))

(define (control n)                     ; continuations, exceptions, winds
  (let loop ((i 0) (acc 0))
    (if (= i n)
        acc
        (loop (+ i 1)
              (+ acc
                 (call/cc (lambda (k) (dynamic-wind (lambda () #f) (lambda () (k 1)) (lambda () #f))))
                 (catch #t (lambda () (car i)) (lambda _ 1)))))))

;; Not in the mix: `eval' and `compile' of ever-new forms.  Compiled code is
;; immortal in Teramim (docs/manual.md, "Memory that is never returned"), so
;; those grow by design.

(define (names n)                       ; symbols nobody has seen before
  (do ((i 0 (+ i 1))) ((= i n)) (gensym "name-of-the-soak-")))

(define (parallel n)                    ; forks, futures, raw threads
  (+ (apply + (par-map (lambda (i) (length (iota (+ 100 i)))) (iota n)))
     (touch (future (churn 200)))
     (join-thread (call-with-new-thread (lambda () (text 50))))))

(define (messages n)                    ; fibers
  (run-fibers
   (lambda ()
     (let ((c (make-channel)))
       (do ((i 0 (+ i 1))) ((= i n)) (spawn-fiber (lambda () (put-message c (make-string 100 #\a)))))
       (let loop ((i 0) (sum 0))
         (if (= i n) sum (loop (+ i 1) (+ sum (string-length (get-message c))))))))))

(define (round i)
  (churn 2000) (text 500) (names 1000) (control 500) (parallel 64) (messages 100))

(define start (get-internal-real-time))
(define (elapsed) (/ (- (get-internal-real-time) start) internal-time-units-per-second))

(define samples                         ; ((rss . round) ...)
  (let loop ((i 0) (next (/ seconds 30)) (samples '()))
    (cond ((>= (elapsed) seconds) (reverse samples))
          ((>= (elapsed) next)
           (let ((r (rss-kib)))
             (format #t "~6,1f s  round ~a  rss ~a KiB\n" (exact->inexact (elapsed)) i r)
             (loop i (+ next (/ seconds 30)) (cons (cons r i) samples))))
          (else (round i) (loop (+ i 1) next samples)))))

;; The median, not the peak: compiling a large procedure in the background
;; shows as a spike in whichever third it lands.
(define (median l) (list-ref (sort l (lambda (a b) (< (car a) (car b)))) (quotient (length l) 2)))

;; Known and allowed for: a thread that ends leaves its interrupt record
;; behind (about 0.16 KiB; docs/manual.md, "Memory that is never
;; returned").  A round starts at most 4 threads.
(define per-round-kib 0.7)

(let* ((n (length samples))
       (third (quotient n 3))
       (middle (median (take (drop samples third) third)))
       (last (median (drop samples (* 2 third))))
       (grown (- (car last) (car middle)))
       (allowed (+ (max 8192 (* 0.10 (car middle))) (* per-round-kib (- (cdr last) (cdr middle))))))
  (format #t "soak: ~a s, median rss of the middle third ~a KiB, of the last third ~a KiB: grew ~a KiB, allowed ~a KiB\n"
          seconds (car middle) (car last) grown (inexact->exact (truncate allowed)))
  (exit (if (> grown allowed) 1 0)))
