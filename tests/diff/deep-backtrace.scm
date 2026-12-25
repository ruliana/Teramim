;; What a server prints of an error very deep in a recursion: both ends of
;; the stack. (Guile prints every frame, which for a recursion without
;; end takes minutes, and the server answers nobody meanwhile.)
(use-modules (system repl error-handling))
(define (deep n) (if (= n 0) (car n) (+ 1 (deep (- n 1)))))
(define answer #f)
(define printed
  (call-with-output-string
    (lambda (port)
      (with-error-to-port port
        (lambda ()
          (with-output-to-port port
            (lambda ()
              (set! answer (call-with-error-handling
                            (lambda () (deep 100000))
                            #:on-error 'backtrace
                            #:post-error (lambda _ 'answered))))))))))
(write (list answer
             (string-count printed #\newline)
             (and (string-contains printed "(deep 0)") #t)
             (and (string-contains printed "Wrong type argument") #t)))
(newline)
