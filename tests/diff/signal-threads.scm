;;; Signals go to the threads that run Scheme code ("vm", "scheme-N").
;;; Every other thread (the compiler threads, the heartbeat, the ticker,
;;; boot's prefetch threads) has them blocked, like the main thread: one
;;; that took a signal while another thread reset its disposition to
;;; the default could kill the process (statprof's SIGPROF on macOS).
;;; Reads /proc (Linux); elsewhere it prints the expected answer.
(use-modules (ice-9 rdelim) (ice-9 threads) (ice-9 futures))

(define (read-file f) (call-with-input-file f read-string))

(define (field text name)
  (let loop ((lines (string-split text #\newline)))
    (cond ((null? lines) #f)
          ((string-prefix? name (car lines))
           (string-trim-both (substring (car lines) (string-length name))))
          (else (loop (cdr lines))))))

;; Make the helpers exist: compiled code, a parallel map, a ticker.
(define (spin n) (let loop ((i 0) (s 0)) (if (= i n) s (loop (+ i 1) (+ s i)))))
(spin 3000000)
(par-map (lambda (x) (spin 10000)) (iota 16))
(touch (future (spin 1000)))

(define task-dir "/proc/self/task")
(define (scheme-thread? name)
  (or (string=? name "vm") (string-prefix? "scheme-" name)))

(display
 (if (not (file-exists? task-dir))
     'ok
     (let* ((main (field (read-file "/proc/self/status") "SigBlk:"))
            (dir (opendir task-dir))
            (bad (let loop ((bad '()))
                   (let ((e (readdir dir)))
                     (cond ((eof-object? e) bad)
                           ((member e '("." "..")) (loop bad))
                           (else
                            (let* ((d (string-append task-dir "/" e))
                                   (name (string-trim-right (read-file (string-append d "/comm"))))
                                   (blk (field (read-file (string-append d "/status")) "SigBlk:")))
                              (loop (if (or (scheme-thread? name) (equal? blk main))
                                        bad
                                        (cons name bad))))))))))
       (closedir dir)
       (if (and (null? bad) (not (string=? main "0000000000000000")))
           'ok
           (list 'signals-unblocked-in bad)))))
(newline)
