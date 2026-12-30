;; Threads that share a guardian: it gives each object back once, to one of
;; them, and loses none. (Two threads got the same scheduler of Fibers and
;; closed its descriptors twice: "Bad file descriptor".)
(use-modules (ice-9 threads))
(define threads 4)
(define each 5000)
(define (in-threads thunk)
  (map join-thread
       (map (lambda (_) (call-with-new-thread thunk)) (iota threads))))

(define guardian (make-guardian))
(define (register)
  (do ((i 0 (+ i 1))) ((= i each)) (guardian (list i))))
(define (take)
  (let lp ((got '()))
    (let ((x (guardian)))
      (if x (lp (cons x got)) got))))

(in-threads register)
(gc)
(define got (apply append (in-threads take)))
(define different
  (let ((seen (make-hash-table)))
    (for-each (lambda (x) (hashq-set! seen x #t)) got)
    (hash-count (const #t) seen)))
(display (= (length got) different)) (newline)
;; A stack may still hold a few.
(display (> different (* threads (- each 20)))) (newline)
