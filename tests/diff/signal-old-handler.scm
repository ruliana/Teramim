;; A signal belongs to the handler installed when it arrived, also when
;; `sigaction` replaces that handler at once (docs/guile-bugs.md, G41).
(define log '())
(define (note who) (lambda (sig) (set! log (cons who log))))
(do ((i 0 (+ i 1))) ((= i 2000))
  (sigaction SIGUSR1 (note 'a))
  (kill (getpid) SIGUSR1)
  (sigaction SIGUSR1 (note 'b))
  (kill (getpid) SIGUSR1)
  (sigaction SIGUSR1 SIG_IGN)
  (if (not (equal? log '(b a))) (begin (write (list i log)) (newline) (exit 1)))
  (set! log '()))
(display "ok") (newline)

;; The end of a time limit never stops the computation after it.
(use-modules (ice-9 sandbox))
(define (spin us)
  (let ((end (+ (get-internal-real-time) (* us 1000))))
    (let lp () (if (< (get-internal-real-time) end) (lp)))))
(define stopped 0)
(do ((i 0 (+ i 1))) ((= i 4000))
  (call-with-time-limit 0.0005 (lambda () (spin (+ 480 (modulo i 40)))) (lambda () #t))
  (call-with-time-limit 60 (lambda () (spin 5)) (lambda () (set! stopped (+ stopped 1)))))
(write stopped) (newline)
