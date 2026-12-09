;; Pending asyncs run newest first (libguile conses onto its list).  When
;; one leaves non-locally the others still run, at the next poll: Guile
;; drops them (docs/guile-bugs.md, G22; spec/Asyncs.tla, BodyEscape).
(define log '())
(define (note x) (set! log (cons x log)))
(define (spin) (let lp ((i 0)) (if (< i 100000) (lp (+ i 1)))))

(call-with-blocked-asyncs
 (lambda ()
   (system-async-mark (lambda () (note 'a1)))
   (system-async-mark (lambda () (note 'a2)))
   (system-async-mark (lambda () (note 'a3)))
   (note 'marked)))
(spin)
(write (reverse log)) (newline)

(set! log '())
(catch 'out
  (lambda ()
    (call-with-blocked-asyncs
     (lambda ()
       (system-async-mark (lambda () (note 'b1)))
       (system-async-mark (lambda () (note 'b2)))
       (system-async-mark (lambda () (note 'b3) (throw 'out)))))
    (spin)
    (note 'not-reached))
  (lambda args (note 'caught)))
(spin)
(note 'end)
(write (reverse log)) (newline)

;; The same from a signal handler.
(set! log '())
(sigaction SIGUSR1 (lambda (sig) (note 'usr1) (throw 'out)))
(sigaction SIGUSR2 (lambda (sig) (note 'usr2)))
(catch 'out
  (lambda ()
    (call-with-blocked-asyncs
     (lambda ()
       (kill (getpid) SIGUSR1)
       (kill (getpid) SIGUSR2)
       (usleep 100000)))
    (spin)
    (note 'not-reached))
  (lambda args (note 'caught)))
(spin)
(write (sort (map symbol->string log) string<?)) (newline)
