;; A stack overflow leaves both stacks of its thread used up to the limit:
;; the memory goes back when the recursion is over.
;= stack-overflow #t
;= stack-overflow #t
(use-modules (ice-9 rdelim) (ice-9 threads))
(define (resident-kb)
  (call-with-input-file "/proc/self/status"
    (lambda (port)
      (let loop ((line (read-line port)))
        (if (string-prefix? "VmRSS:" line)
            (string->number (cadr (string-tokenize line)))
            (loop (read-line port)))))))
(define (deep n) (+ 1 (deep (+ n 1))))
(define (check)
  (let ((before (resident-kb)))
    (display (catch #t (lambda () (deep 0)) (lambda (key . _) key)))
    (sleep 1)
    (gc)
    (display " ")
    (display (< (- (resident-kb) before) 50000))
    (newline)))
(check)
(join-thread (call-with-new-thread check))
