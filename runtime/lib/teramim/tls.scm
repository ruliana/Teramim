;;; (teramim tls): a port that encrypts what goes through another port.
;;;
;;; The protocol is rustls (rvm/src/runtime/tls.rs), which only turns bytes
;;; into bytes. The reads and writes are this module's, on the port it was
;;; given, so a TLS port waits as that port does: other threads and fibers
;;; run meanwhile.

(define-module (teramim tls)
  #:use-module (ice-9 binary-ports)
  #:export (tls-client-port tls-server-port))

(define (send-output connection port)
  (let ((bytes (%tls-output connection)))
    (put-bytevector port bytes)
    (force-output port)))

(define (tls-port connection port)
  "Do the handshake on PORT and return the port of the decrypted data.
Closing it says goodbye to the peer and closes PORT."
  (define (receive-input)
    "Give CONNECTION what the peer sent; #f when the peer has closed."
    (let ((bytes (get-bytevector-some port)))
      (and (not (eof-object? bytes))
           (begin (%tls-input! connection bytes) #t))))
  (define (handshake)
    (let ((more? (%tls-handshaking? connection)))
      (send-output connection port)
      (when more?
        (unless (receive-input)
          (scm-error 'tls-error #f "TLS: the peer closed the connection during the handshake" '() #f))
        (handshake))))
  ;; Reading sends nothing after the handshake: an answer that TLS owes the
  ;; peer goes out with the next write, so one thread or fiber can read
  ;; while another one writes.
  (define (read! bv start count)
    (or (%tls-read! connection bv start (+ start count))
        ;; Servers that close without TLS's goodbye: the end too.
        (if (receive-input) (read! bv start count) 0)))
  (define (write! bv start count)
    (let ((n (%tls-write! connection bv start (+ start count))))
      (send-output connection port)
      n))
  (define (close)
    (%tls-close! connection)
    ;; The peer may be gone.
    (false-if-exception (send-output connection port))
    (close-port port))
  ;; A new socket has no buffer: each read of it would be of one byte.
  ;; The longest record of TLS 1.3 has 16645 bytes.
  (setvbuf port 'block 16645)
  (catch #t
    handshake
    (lambda (key . args)
      ;; The peer learns why.
      (false-if-exception (send-output connection port))
      (close-port port)
      (apply throw key args)))
  (let ((tls (make-custom-binary-input/output-port "tls" read! write! #f #f close)))
    (setvbuf tls 'block)
    tls))

(define (tls-client-port port host authorities)
  "Return a port that talks TLS over PORT to the server HOST, a DNS name or
an IP address.  Its certificate must come from one of AUTHORITIES, a
bytevector of certificates in PEM; when that is #f, any certificate is
accepted."
  (tls-port (%tls-client host authorities) port))

(define (tls-server-port port certificates key)
  "Return a port that talks TLS over PORT to a client.  CERTIFICATES, the
server's own first, and its private KEY are bytevectors in PEM."
  (tls-port (%tls-server certificates key) port))
