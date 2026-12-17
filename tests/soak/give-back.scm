;;; After a burst of live data dies, the collector gives its blocks back
;;; to the system (docs/memory-plan.md, H3): resident memory falls to a
;;; fraction of the peak. Linux only (/proc; macOS frees lazily).
(use-modules (ice-9 rdelim))

(define (rss-kb)
  (call-with-input-file "/proc/self/status"
    (lambda (p)
      (let loop ((l (read-line p)))
        (cond ((eof-object? l) (error "no VmRSS"))
              ((string-prefix? "VmRSS:" l)
               (string->number (car (reverse (string-tokenize l char-set:digit)))))
              (else (loop (read-line p))))))))

(define big (let loop ((i 0) (acc '()))
              (if (= i 10000000) acc (loop (+ i 1) (cons i acc)))))
(define peak (rss-kb))
(set! big #f)
;; Allocate short-lived data for three seconds (blocks go back once
;; they have been free for a second).
(define stop (+ (get-internal-real-time) (* 3 internal-time-units-per-second)))
(define kept
  (let loop ((i 0) (acc '()))
    (if (or (< (modulo i 1000000) 999999) (< (get-internal-real-time) stop))
        (loop (+ i 1) (if (= 0 (modulo i 1000)) '() (cons i acc)))
        (length acc))))
(define after (rss-kb))
(format #t "peak ~a KB, after ~a KB~%" peak after)
(unless (< (* 3 after) peak)
  (format #t "FAIL: the dead burst's memory was not given back~%")
  (exit 1))
