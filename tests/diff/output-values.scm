;; The output procedures return the unspecified value.
(write (list (display "") (newline) (write-char #\a) (write "") (force-output)
             (display 1) (write 'a) (display '(1 2)) (write (vector 1))))
(newline)
