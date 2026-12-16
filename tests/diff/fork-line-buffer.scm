;; A forked child writes to a pipe with line buffering and leaves with _exit:
(use-modules (ice-9 textual-ports))
;; complete lines have reached the pipe, the unfinished one has not
;; (Guile's ports.test "pipe, fdopen, and line buffering").
(define in+out (pipe))
(define pid (primitive-fork))
(if (zero? pid)
    (dynamic-wind
      (const #t)
      (lambda ()
        (close-port (car in+out))
        (let ((port (cdr in+out)))
          (setvbuf port 'line)
          (display "foo\n" port)
          (display "bar\n" port)
          (display "kept in the buffer" port)))
      (lambda () (primitive-_exit 0)))
    (begin
      (close-port (cdr in+out))
      (let ((str (get-string-all (car in+out))))
        (waitpid pid)
        (write str)
        (newline))))
