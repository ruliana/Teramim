;;; Regexps made from the same pattern share one compiled pattern
;;; (runtime/regex.rs) but stay distinct objects, and match the same from
;;; several threads at once.
(use-modules (ice-9 regex) (ice-9 threads))
(define a (make-regexp "([a-z]+)([0-9]+)"))
(define b (make-regexp "([a-z]+)([0-9]+)"))
(define c (make-regexp "([a-z]+)([0-9]+)" regexp/icase))
(display (list (eq? a b) (equal? a b) (regexp? a) (regexp? b))) (newline)
(display (match:substring (regexp-exec a "xx abc123") 2)) (newline)
(display (match:substring (regexp-exec b "xx def45") 1)) (newline)
(display (regexp-exec a "ABC123")) (newline)
(display (match:substring (regexp-exec c "ABC123") 1)) (newline)
;; Drop one sharer: the other keeps working after a collection.
(set! a #f)
(gc) (gc)
(display (match:substring (regexp-exec b "q9") 0)) (newline)
;; More patterns than the cache holds, then the first one again.
(do ((i 0 (+ i 1))) ((= i 100)) (string-match (string-append "p" (number->string i)) "p1"))
(display (match:start (string-match "([a-z]+)([0-9]+)" "  zz7") 0)) (newline)
;; Four threads match with regexps that share a pattern.
(define (count-matches rx n)
  (let loop ((i 0) (k 0))
    (if (= i n) k
        (loop (+ i 1) (if (regexp-exec rx (string-append "id" (number->string i) " end")) (+ k 1) k)))))
(display (map join-thread
              (map (lambda (_) (call-with-new-thread
                                (lambda () (count-matches (make-regexp "id([0-9]+) end") 20000))))
                   '(1 2 3 4))))
(newline)
