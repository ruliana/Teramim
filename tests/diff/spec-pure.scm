;; #:pure in a spec: the tests say what keeps a function from being proven
;; pure (docs/manual.md, "Specs").
(use-modules (teramim spec) (srfi srfi-1))
(define (small? x) (and (exact-integer? x) (<= 0 x 100)))
(define-generator small? (between 0 100))
(define-syntax-rule (try e) (begin (write e) (newline)))

(define/spec (total (l (list-of small?))) -> exact-integer?
  #:pure
  (fold + 0 (map (lambda (x) (* x x)) l)))
(try (check-spec total))
(try (total '(1 2 3)))

;; Its own storage is no effect.
(define/spec (evens (l (list-of small?))) -> (vector-of small?)
  #:ensures (lambda (v) (and-map even? (vector->list v)))
  #:pure
  (let ((v (make-vector (length (filter even? l)) 0)))
    (let loop ((i 0) (l l))
      (cond ((null? l) v)
            ((even? (car l)) (vector-set! v i (car l)) (loop (+ i 1) (cdr l)))
            (else (loop i (cdr l)))))))
(try (check-spec evens))

(define count 0)
(define (note! x) (set! count (+ count 1)) x)
(define/spec (counted (x small?)) -> small?
  #:pure
  (if (> x 99) (note! x) x))
(try (check-spec counted))

(define/spec (noisy (x small?)) #:requires (< x 50) #:pure
  (if (> x 48) (display "!"))
  x)
(try (check-spec noisy))

(define table (make-hash-table))
(define/spec (stored (x small?)) #:pure (hash-set! table x x))
(try (check-spec stored #:count 5))

(define/spec (applied (f procedure?) (x small?)) #:pure (f x))
(define-generator procedure? (one-of 1+ 1-))
(try (check-spec applied))

;; Asked when the tests run, so a redefinition counts.
(set! note! (lambda (x) x))
(try (check-spec counted))
;; Without the word nothing is said.
(define/spec (quiet (x small?)) (hash-set! table x x))
(try (check-spec quiet))
(try (check-specs #:count 10))
