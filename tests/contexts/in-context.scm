;; tera in-context.scm CONTEXT FILE: runs FILE's program with its output
;; in a string, in a context, and prints the string and a form feed.
;;
;; load    the program loads here, and nothing else
;; thread  in another thread
;; future  in a future that a worker takes: the main thread waits before it
;;         touches the future, or it would run the future itself
;; par     four copies at a time in par-map, which prints four
;; async   while another thread interrupts it every 5 ms with a handler that
;;         uses ports, strings, `equal?' and allocation
(use-modules (ice-9 futures) (ice-9 threads) (ice-9 match))

(define-values (context file) (apply values (cdr (command-line))))
(set-program-arguments (list file))

(define (run)
  (with-output-to-string
    (lambda ()
      (save-module-excursion
        (lambda ()
          (set-current-module (make-fresh-user-module))
          ;; (`load' looks for a relative name next to this file.)
          (load (canonicalize-path file)))))))

(define (handler)
  (let ((port (make-soft-port
               (vector (const #t) (const #t) (const #t) (const #\Q) (const #t)) "rw")))
    (read-char port)
    (peek-char port)
    (write 'x port)
    (call-with-output-string (lambda (port) (write '(1 "a") port)))
    (equal? (list 1 "a") (list 1 "a"))))
;; (Loads what it needs here, not inside an interrupted load.)
(handler)

(define outputs
  (match context
    ("load" (list (run)))
    ("thread" (list (join-thread (call-with-new-thread run))))
    ("future"
     (let ((f (make-future run)))
       (let wait ((i 0)) (when (< i 200) (usleep 500) (wait (+ i 1))))
       (list (touch f))))
    ("par" (par-map (lambda (_) (run)) (iota 4)))
    ("async"
     (let ((main (current-thread)) (done #f))
       (call-with-new-thread
        (lambda ()
          (while (not done) (system-async-mark handler main) (usleep 5000))))
       (let ((output (run))) (set! done #t) (list output))))))

;; What the context left must survive a collection.
(let lp ((i 0)) (when (< i 20) (make-vector 10000 i) (lp (+ i 1))))
(gc)
(for-each (lambda (output) (display output) (display #\page)) outputs)
