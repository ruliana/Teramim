;;; Memory outside the heap that heap objects own (compiled regexes,
;;; bytevector buffers) asks for collections like heap memory does
;;; (heap::external): dead owners are found and their memory freed, so
;;; resident memory stays bounded however much of it the program churns.
;;; Linux only (/proc).
(use-modules (ice-9 rdelim) (ice-9 regex) (rnrs bytevectors))

(define (rss-kb)
  (call-with-input-file "/proc/self/status"
    (lambda (p)
      (let loop ((l (read-line p)))
        (cond ((eof-object? l) (error "no VmRSS"))
              ((string-prefix? "VmRSS:" l)
               (string->number (car (reverse (string-tokenize l char-set:digit)))))
              (else (loop (read-line p))))))))

(define (check what limit-kb)
  (let ((r (rss-kb)))
    (format #t "~a: ~a KB~%" what r)
    (unless (< r limit-kb)
      (format #t "FAIL: ~a kept ~a KB resident (limit ~a)~%" what r limit-kb)
      (exit 1))))

;; 4 GB of dead 1 MB bytevectors (main before heap::external: 78 MB).
(do ((i 0 (+ i 1))) ((= i 4000))
  (bytevector-u8-set! (make-bytevector (* 1024 1024) 0) 0 1))
(check "bytevectors" 60000)
;; 200,000 distinct patterns, so none shares a compiled pattern (before:
;; 864 MB).
(do ((i 0 (+ i 1))) ((= i 200000))
  (regexp-exec (make-regexp (string-append "a" (number->string i) "[0-9]+")) "a17"))
(check "regexes" 120000)
