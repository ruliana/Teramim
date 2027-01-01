;; The line editor waits for a line that is only there once another thread has
;; added to the history and collected.
(use-modules (ice-9 readline) (ice-9 threads))

(define ends (pipe))
(dup2 (fileno (car ends)) 0)
(define writer
  (call-with-new-thread
   (lambda ()
     (usleep 100000)
     (add-history "before")
     (gc)
     (display "a line\n" (cdr ends))
     (force-output (cdr ends)))))
(write (readline "> "))
(newline)
(join-thread writer)
