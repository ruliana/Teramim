;; An error at the REPL and what follows it reach the port in one
;; write, as in Guile: who reads the REPL over a pipe takes what is there
;; as the whole answer (the REPL test of Goblins does).
(use-modules (ice-9 binary-ports) (rnrs bytevectors) (system repl repl) (system repl common))

;; What the REPL writes for INPUT: one string for each write.
(define (writes-of input)
  (define pieces '())
  (define out
    (make-custom-binary-output-port
     "repl"
     (lambda (bv start count)
       (when (> count 0)
         (let ((piece (make-bytevector count)))
           (bytevector-copy! bv start piece 0 count)
           (set! pieces (cons (utf8->string piece) pieces))))
       count)
     #f #f #f))
  (setvbuf out 'block 65536)
  (parameterize ((current-input-port (open-input-string input))
                 (current-output-port out)
                 (current-error-port out))
    (run-repl (make-repl 'scheme)))
  (force-output out)
  (reverse pieces))

(define (show what input)
  (for-each (lambda (piece)
              (when (string-contains piece "Entering a new prompt")
                (format #t "~a: ~a~%" what
                        (if (string-contains piece "the-message") "one write" "split"))))
            (writes-of input)))

(show "raised by the program" "(error \"the-message\")\n")
(show "unbound variable" "the-message\n")
