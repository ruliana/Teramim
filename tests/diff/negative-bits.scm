;; Negative numbers of which only some bits are used, then used again. The
;; compiler of Guile makes a large positive one of them (G72). Each line
;; has the compiled answers and whether the procedures themselves agree.
(define-syntax-rule (small? e) (let ((x e)) (and (exact-integer? x) (<= -1000000000 x 1000000000))))
(define-syntax-rule (natural? e) (let ((x e)) (and (exact-integer? x) (<= 0 x 1000000000))))
(define-syntax-rule (table name ok? op)
  (begin
    ;; In place; the vector tells the compiler that `i' fits a machine word.
    (define (name q n out)
      (if (not (ok? q)) (throw 'wrong 'q))
      (let lp ((i 0))
        (if (< i n)
            (begin (vector-set! out i (logand i (op q i))) (lp (+ i 1)))
            (vector->list out))))
    (set! name name)
    (define (plain q n)
      (map (lambda (i) (apply logand (list i (apply (lambda (q i) (op q i)) (list q i))))) (iota n)))
    (for-each
     (lambda (q)
       (when (ok? q)
         (let ((v (catch #t (lambda () (name q 9 (make-vector 9 #f))) (lambda (key . rest) key))))
           (write (list 'name q v (equal? v (plain q 9))))
           (newline))))
     '(-1000000000 -8 -1 0 5 1000000000))))

(table xor small? logxor)
(table xor-less-one small? (lambda (q i) (logxor (- q 1) i)))
(table xor-either small? (lambda (q i) (let ((t (- q 1))) (if (exact-integer? t) (logxor t i) 1))))
(table or small? logior)
(table and-not small? (lambda (q i) (logand q (lognot i))))
(table difference natural? -)
(table difference-less-one natural? (lambda (q i) (- q i 1)))
(table sum small? +)
(table product small? (lambda (q i) (* q i)))
(table and-minus-two small? (lambda (q i) (logand (logxor q i) -2)))


;; The program with which the random tests found it.
(define (nested v w s p q n)
  (if (not (small? q)) (throw 'wrong 'q))
  (let outer ((i 0) (x p) (y q))
    (if (< i n)
        (let inner ((j 1) (x x) (y y))
          (if (< j (+ i 2))
              (inner (+ j 1) (let ((t (+ q j))) (if (exact-integer? t) (ash (logand t 255) 7) 2.0)) (vector-ref w (logand i 7)))
              (begin
                (vector-set! v i (logand (if (small? (char->integer (string-ref s (logand j 7)))) i j)
                                         (let ((t (- q 1))) (if (exact-integer? t) (logxor t i) 1))))
                (outer (+ i 1) x (let ((t (vector-ref w (logand j 7)))) (if (exact-integer? t) (modulo t (+ i 1)) t))))))
        (list x y))))
(set! nested nested)
(let ((v (make-vector 8 #f)))
  (write (catch #t (lambda () (nested v (vector 1 2.0 3 4.5 5 'a 7 8) (string-copy "abcλdefg") 4611686018427387903 -7 40))
                (lambda (key . rest) key)))
  (write v)
  (newline))
