;; https through (web client) and (gnutls), against a server in this
;; process: which certificates are accepted, threads and the collector
;; while a connection waits, fibers on non-blocking sockets, a proxy.
;; Needs libgnutls. Stock Guile has no (gnutls) of its own, so the
;; expected output is written by hand.
(use-modules (gnutls) (web client) (web request) (web response) (web uri)
             (fibers) (fibers channels) (ice-9 threads) (ice-9 match) (ice-9 textual-ports)
             (rnrs bytevectors) (srfi srfi-1))

(define (show . items)
  (for-each display items)
  (newline))

;;; Certificates: an authority, and what it (or nobody) signed.
(define day 86400)
(define pem x509-certificate-format/pem)
(define der x509-certificate-format/der)
(define (new-key) (generate-x509-private-key pk-algorithm/ecdsa 256 '()))
(define serial 0)
(define* (certificate name key #:key issuer issuer-key ca?
                      (from (- (current-time) day)) (to (+ (current-time) day)))
  (let ((cert (make-x509-certificate)))
    (set! serial (1+ serial))
    (set-x509-certificate-version! cert 3)
    (set-x509-certificate-serial! cert (u8-list->bytevector (list serial)))
    (set-x509-certificate-dn-by-oid! cert oid/x520-common-name name)
    (set-x509-certificate-activation-time! cert from)
    (set-x509-certificate-expiration-time! cert to)
    (set-x509-certificate-key! cert key)
    (set-x509-certificate-ca-status! cert ca?)
    (set-x509-certificate-key-usage!
     cert (list (if ca? key-usage/key-cert-sign key-usage/digital-signature)))
    (sign-x509-certificate! cert (or issuer cert) (or issuer-key key))
    cert))

(define ca-key (new-key))
(define ca (certificate "Test authority" ca-key #:ca? #t))
(define key (new-key))
(define (signed name . rest)
  (apply certificate name key #:issuer ca #:issuer-key ca-key rest))

(define authorities (mkdtemp "/tmp/tera-https-XXXXXX"))
(define ca-file (string-append authorities "/ca.pem"))
(call-with-output-file ca-file
  (lambda (port) (put-string port (utf8->string (export-x509-certificate ca pem)))))
(define nothing-trusted (string-append authorities "/none"))
(mkdir nothing-trusted)

;;; The server: one thread for each connection.
(define (serve cert proxy?)
  (let ((listener (socket PF_INET SOCK_STREAM 0))
        (credentials (make-certificate-credentials)))
    (set-certificate-credentials-x509-keys! credentials (list cert) key)
    (bind listener AF_INET INADDR_LOOPBACK 0)
    (listen listener 64)
    (call-with-new-thread
     (lambda ()
       (let loop ()
         (match (accept listener)
           ((client . _)
            (call-with-new-thread
             (lambda ()
               (false-if-exception (connection client credentials proxy?))))))
         (loop))))
    (sockaddr:port (getsockname listener))))

(define (connection client credentials proxy?)
  (setvbuf client 'none)
  (when proxy?
    (let ((request (read-request client)))
      (show "proxy: " (request-method request) " "
            (string-prefix? "localhost:" (uri->string (request-uri request)))))
    (write-response (build-response) client))
  (let ((session (make-session connection-end/server)))
    (set-session-default-priority! session)
    (set-session-credentials! session credentials)
    (set-session-transport-fd! session (fileno client))
    (handshake session)
    (let* ((port (session-record-port session))
           (request (read-request port))
           (body (read-request-body request)))
      (setvbuf port 'block)
      (let ((answer (match (split-and-decode-uri-path (uri-path (request-uri request)))
                      (("slow") (usleep 400000) (string->utf8 "slow"))
                      (("echo") body)
                      (_ (string->utf8 "hello")))))
        (write-response (build-response
                         #:headers `((content-type . (application/octet-stream))
                                     (content-length . ,(bytevector-length answer))
                                     (connection . (close))))
                        port)
        (write-response-body (build-response #:port port) answer)
        (force-output port)
        (bye session close-request/wr)
        (close-port port)
        (close-port client)))))

;;; The client.
(define (url port path) (string-append "https://localhost:" (number->string port) "/" path))
(define (body-of . arguments)
  (call-with-values (lambda () (apply http-request arguments))
    (lambda (response body) (if (bytevector? body) body (string->utf8 body)))))
(define (get port path . rest)
  (utf8->string (apply body-of (url port path) rest)))
(define-syntax-rule (outcome expression)
  (catch #t
    (lambda () expression)
    (lambda (key . args)
      (match (cons key args)
        (('tls-certificate-error 'invalid-certificate cert server statuses)
         (sort (map certificate-status->string statuses) string<?))
        (('tls-certificate-error reason . _) reason)
        (('gnutls-error error . _) (error->string error))
        (_ (cons key args))))))

(current-https-proxy #f)
(x509-certificate-directory authorities)

(define good (serve (signed "localhost") #f))
(show "good certificate: " (outcome (get good "")))
(show "no authority: " (outcome (parameterize ((x509-certificate-directory nothing-trusted))
                                  (get good ""))))
(show "not verified: " (outcome (parameterize ((x509-certificate-directory nothing-trusted))
                                  (get good "" #:verify-certificate? #f))))
(show "another host: " (outcome (get (serve (signed "example.com") #f) "")))
(show "self-signed: " (outcome (get (serve (certificate "localhost" key) #f) "")))
(show "expired: " (outcome (get (serve (signed "localhost" #:from (- (current-time) (* 9 day))
                                               #:to (- (current-time) (* 8 day)))
                                       #f)
                                "")))
(show "not yet valid: " (outcome (get (serve (signed "localhost" #:from (+ (current-time) (* 8 day))
                                                     #:to (+ (current-time) (* 9 day)))
                                             #f)
                                      "")))
(let ((proxy (serve (signed "localhost") #t)))
  (parameterize ((current-https-proxy (string-append "http://localhost:" (number->string proxy))))
    (show "through a proxy: " (outcome (get good "")))))

(define big (make-bytevector 3000000))
(let loop ((i 0) (x 1))
  (when (< i (bytevector-length big))
    (bytevector-u8-set! big i (logand x 255))
    (loop (1+ i) (modulo (* x 48271) 2147483647))))
(show "3 MB there and back: "
      (equal? big (body-of (url good "echo") #:method 'POST #:body big)))

;; A thread that waits on a connection holds up nobody: another one
;; allocates and collects meanwhile.
(let* ((waiting (call-with-new-thread (lambda () (get good "slow"))))
       (rounds (let loop ((n 0))
                 (if (thread-exited? waiting)
                     n
                     (begin (make-list 1000 n) (gc) (loop (1+ n)))))))
  (show "a waiting thread: " (join-thread waiting) ", collections meanwhile: " (> rounds 5)))

(show "8 threads: "
      (delete-duplicates
       (map join-thread
            (map (lambda (i)
                   (call-with-new-thread
                    (lambda () (map (lambda (j) (gc) (get good "")) (iota 5)))))
                 (iota 8)))))

;; One kernel thread, sockets that do not block: the slow answers overlap.
(define (fiber-get path)
  ;; By hand: macOS has no SOCK_NONBLOCK for `open-socket-for-uri'.
  (let ((port (socket PF_INET SOCK_STREAM 0)))
    (connect port AF_INET INADDR_LOOPBACK good)
    (fcntl port F_SETFL (logior O_NONBLOCK (fcntl port F_GETFL)))
    (get good path #:port ((@@ (web client) tls-wrap) port "localhost"))))
(let* ((start (get-internal-real-time))
       (answers (run-fibers
                 (lambda ()
                   (let ((answers (make-channel)))
                     (for-each (lambda (i)
                                 (spawn-fiber
                                  (lambda ()
                                    (put-message answers (outcome (fiber-get "slow"))))))
                               (iota 8))
                     (map (lambda (i) (get-message answers)) (iota 8))))
                 #:parallelism 1 #:hz 0)))
  (show "8 fibers: " (delete-duplicates answers) ", together: "
        (< (/ (- (get-internal-real-time) start) internal-time-units-per-second) 2)))

(delete-file ca-file)
(rmdir nothing-trusted)
(rmdir authorities)
