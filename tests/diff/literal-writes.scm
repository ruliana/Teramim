;; Nothing writes to a literal: not a string, a bytevector, a bitvector or
;; a vector, whichever procedure tries. A string literal that was written
;; to kept its new text in memory that the collector then gave away.
(use-modules (ice-9 arrays) (ice-9 rdelim) (ice-9 textual-ports) (rnrs bytevectors) (srfi srfi-4))

(define (str) "abc")
(define (bytes) #vu8(1 2 3 4))
(define (shorts) #s16(1 2 3))
(define (doubles) #f64(1.0 2.0))
(define (bits) #*10110)
(define (vec) #(1 2 3))
(define (table) #2((1 2) (3 4)))

(define (report name thunk)
  (write (list name (catch #t (lambda () (thunk) 'written) (lambda (key . rest) key))))
  (newline))
(define-syntax-rule (tries e ...) (begin (report 'e (lambda () e)) ...))

(tries
 (array-set! (str) #\λ 0) (array-fill! (str) #\λ) (array-copy! (string-copy "λλλ") (str))
 (array-map! (str) (lambda (c) #\λ) "xyz") (array-index-map! (str) (lambda (i) #\λ))
 (array-cell-set! (str) #\λ 0)
 (array-set! (make-shared-array (str) (lambda (i) (list (- 2 i))) 3) #\λ 0)
 (string-set! (str) 0 #\λ) (string-fill! (str) #\λ) (string-copy! (str) 0 "λ")
 (string-upcase! (str)) (string-reverse! (str))
 (get-string-n! (open-input-string "λλλ") (str) 0 3)
 (read-string! (str) (open-input-string "λλλ"))
 (read-delimited! "x" (str) (open-input-string "λλλ")))
(tries
 (array-set! (bytes) 9 0) (array-fill! (bytes) 9) (array-map! (bytes) (lambda (x) 9) #vu8(1 1 1 1))
 (array-copy! (make-bytevector 4 9) (bytes)) (bytevector-u8-set! (bytes) 0 9) (bytevector-fill! (bytes) 9)
 (bytevector-copy! #vu8(9) 0 (bytes) 0 1)
 (array-set! (shorts) 9 0) (array-fill! (shorts) 9) (s16vector-set! (shorts) 0 9)
 (array-set! (doubles) 9.0 0) (array-fill! (doubles) 9.0) (f64vector-set! (doubles) 0 9.0))
(tries
 (array-set! (bits) #f 0) (array-fill! (bits) #t) (bitvector-set-bit! (bits) 1) (bitvector-clear-bit! (bits) 0)
 (bitvector-set-all-bits! (bits)) (bitvector-clear-all-bits! (bits)) (bitvector-flip-all-bits! (bits))
 (bitvector-set-bits! (bits) (bits)) (bitvector-clear-bits! (bits) (bits)))
(tries
 (array-set! (vec) 9 0) (array-fill! (vec) 9) (vector-set! (vec) 0 9) (vector-fill! (vec) 9) (sort! (vec) >)
 (array-set! (table) 9 0 0) (array-fill! (table) 9))

;; An empty one has nothing to write.
(array-fill! "" #\x)
(array-fill! #vu8() 1)
(get-string-n! (open-input-string "zz") "" 0 0)

(gc)
(write (list (str) (bytes) (shorts) (doubles) (bits) (vec) (table)))
(newline)

;; What a program makes itself takes everything.
(let ((s (string-copy (str))) (b (bytevector-copy (bytes))) (v (list->bitvector '(#t #f))))
  (array-set! s #\λ 0)
  (array-fill! b 9)
  (array-set! v #t 1)
  (get-string-n! (open-input-string "λ") s 1 1)
  (gc)
  (write (list s b v))
  (newline))
