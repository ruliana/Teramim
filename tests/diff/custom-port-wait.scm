;; A custom port whose `read' or `write' answers #f has nothing to give
;; or no room yet: the port waits for the descriptor that `read-wait-fd'
;; or `write-wait-fd' names and calls again. (gnutls) builds its record
;; port this way. At the end, an exit value that is no status is success.
(use-modules (ice-9 custom-ports) (ice-9 threads) (ice-9 match)
             (ice-9 binary-ports) (ice-9 textual-ports)
             ((ice-9 ports internal) #:select (port-read-wait-fd port-write-wait-fd)))

(match (pipe)
  ((in . out)
   (setvbuf in 'none)
   (setvbuf out 'none)
   (define refused 0)
   (define reader
     (make-custom-port
      #:read (lambda (port bv start count)
               (cond ((char-ready? in)
                      (get-bytevector-n! in bv start 1))
                     (else (set! refused (1+ refused)) #f)))
      #:read-wait-fd (lambda (port) (fileno in))))
   (define writer
     (let ((room? #f))
       (make-custom-port
        #:write (lambda (port bv start count)
                  (set! room? (not room?))
                  (cond (room? #f)
                        (else (put-bytevector out bv start 1) 1)))
        #:write-wait-fd (lambda (port) (fileno out)))))
   (write (list (= (port-read-wait-fd reader) (fileno in))
                (= (port-write-wait-fd writer) (fileno out))
                (= (port-read-wait-fd in) (fileno in))))
   (newline)
   (let ((thread (call-with-new-thread
                  (lambda ()
                    (usleep 100000)
                    (display "one\n" writer)
                    (force-output writer)
                    (usleep 100000)
                    (display "two\nthree\n" writer)
                    (force-output writer)))))
     (write (get-line reader)) (newline)
     (write (list (get-line reader) (get-line reader))) (newline)
     (join-thread thread)
     ;; It waited for the descriptor; it did not ask over and over.
     (write (< 0 refused 50)) (newline))))

;; Processor time stands still in a thread that sleeps.
(let ((start (get-internal-run-time)))
  (usleep 300000)
  (write (< (- (get-internal-run-time) start) (quotient internal-time-units-per-second 10)))
  (newline))

(exit (if #f #f))
