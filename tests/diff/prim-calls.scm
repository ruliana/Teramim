;; Primitives called straight from compiled code: a call site whose
;; callee comes from a top-level binding calls the primitive without the
;; dispatcher once the function is hot.  Results, errors, tail position,
;; rebinding and Scheme slow paths must not change.
(define (len-sum l n)
  (let lp ((i 0) (acc 0))
    (if (= i n) acc (lp (+ i 1) (+ acc (length l))))))
(display (len-sum '(1 2 3) 5000)) (newline)

;; Tail position: the primitive's value is the function's value.
(define (tail-len l) (length l))
(define (drive f x n)
  (let lp ((i 0) (r #f)) (if (= i n) r (lp (+ i 1) (f x)))))
(display (drive tail-len '(a b c d) 5000)) (newline)

;; An error raised by the primitive, non-tail and tail, when hot.
(define (safe f x)
  (catch #t (lambda () (f x)) (lambda (key . args) key)))
(define (nontail-len l) (+ 1 (length l)))
(drive nontail-len '(1) 5000)
(display (safe nontail-len 'x)) (newline)
(display (safe tail-len '(1 . 2))) (newline)

;; Rebinding the top-level name after the caller was compiled.
(define my-op car)
(define (use-op p) (my-op p))
(display (drive use-op '(1 . 2) 5000)) (newline)
(set! my-op cdr)
(display (drive use-op '(1 . 2) 5000)) (newline)
(set! my-op (lambda (p) (list 'closure p)))
(display (use-op '(1 . 2))) (newline)

;; A primitive whose slow path is written in Scheme (a soft port).
(define (emit port n)
  (let lp ((i 0)) (when (< i n) (write-char #\x port) (lp (+ i 1)))))
(define count 0)
(define sp (make-soft-port
            (vector (lambda (c) (set! count (+ count 1)))
                    (lambda (s) (set! count (+ count (string-length s))))
                    (lambda () #t) #f (lambda () #t))
            "w"))
(emit sp 5000)
(force-output sp)
(display count) (newline)

;; Wrong argument counts still raise through the general path.
(define (bad-arity) (catch #t (lambda () (car)) (lambda (key . args) key)))
(drive (lambda (x) (bad-arity)) 0 2000)
(display (bad-arity)) (newline)

;; Truth tests on the three false-or-empty values.
(define (classify x) (list (if x 't 'f) (null? x) (pair? x) (not x)))
(define (classify-all n)
  (let lp ((i 0) (r #f))
    (if (= i n) r (lp (+ i 1) (map classify (list #f #t '() #nil 0 '(1) (if #f #f)))))))
(write (classify-all 3000)) (newline)
