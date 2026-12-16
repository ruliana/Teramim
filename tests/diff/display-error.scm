(use-modules (ice-9 threads))
;; display-error prints a message the way an uncaught error does; a thread
;; that dies prints through it (thread-handler).
(display-error #f (current-output-port) 'foo "bad ~A in ~S" '(1 "x") #f)
(display-error #f (current-output-port) #f "no subr" '() #f)
(display-error #f (current-output-port) "bar" "~A" '(7) '())
(with-error-to-port (current-output-port)
  (lambda ()
    ((@@ (ice-9 threads) thread-handler) 'misc-error "foo" "went wrong: ~A" '(42) #f)))
