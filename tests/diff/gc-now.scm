;; A collection has run when `(gc)` returns: what was unreachable before it
;; is what a guardian gives right after it.
(define (after-loop)                    ; no call between the collections
  (define guardian (make-guardian))
  (define (fill n) (unless (zero? n) (guardian (list n)) (fill (- n 1))))
  (fill 1000)
  (gc) (gc)
  (let count ((n 0)) (if (guardian) (count (+ n 1)) (> n 900))))
(write (list (after-loop) (after-loop) (after-loop)))
(newline)
(define (times)
  (define (wait n) (unless (zero? n) (wait (- n 1))))
  (wait 1000)
  (let ((before (assq-ref (gc-stats) 'gc-times)))
    (gc) (gc) (gc)
    (>= (- (assq-ref (gc-stats) 'gc-times) before) 3)))
(write (list (times) (times)))
(newline)
