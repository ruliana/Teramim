;; https through (web client), against a server in this process, on
;; (teramim tls): which certificates are accepted, threads and the
;; collector while a connection waits, fibers on non-blocking sockets, a
;; proxy, peers that break off. Stock Guile needs (gnutls), so the expected
;; output is written by hand.
(use-modules (teramim tls) (web client) (web request) (web response) (web uri)
             (fibers) (fibers channels) (ice-9 threads) (ice-9 match) (ice-9 textual-ports)
             (ice-9 binary-ports) (rnrs bytevectors) (srfi srfi-1))

(define (show . items)
  (for-each display items)
  (newline))

;;; Certificates: an authority, and what it (or nobody) signed.
(define (pem name)
  (call-with-input-file (string-append "tests/diff/aux/https/" name ".pem")
    get-bytevector-all #:binary #t))
(define authorities (mkdtemp "/tmp/tera-https-XXXXXX"))
(define (trust! name)
  (call-with-output-file (string-append authorities "/" name ".pem")
    (lambda (port) (put-bytevector port (pem name)))
    #:binary #t))
(trust! "authority")
(define nothing-trusted (string-append authorities "/none"))
(mkdir nothing-trusted)

;;; The server: one thread for each connection.
;; What some answers wait for: numbers that go up, and 30 s at most.
(define here 0)
(define collections 0)
(define mutex (make-mutex))
(define changed (make-condition-variable))
(define-syntax-rule (count! number)
  (with-mutex mutex
    (set! number (1+ number))
    (broadcast-condition-variable changed)))
(define-syntax-rule (wait-for condition)
  (with-mutex mutex
    (let ((end (+ (current-time) 30)))
      (let loop ()
        (unless condition
          (when (wait-condition-variable changed mutex end)
            (loop)))))))

(define (listen-with connection)
  (let ((listener (socket PF_INET SOCK_STREAM 0)))
    (bind listener AF_INET INADDR_LOOPBACK 0)
    (listen listener 64)
    (call-with-new-thread
     (lambda ()
       (let loop ()
         (match (accept listener)
           ((client . _)
            (call-with-new-thread
             (lambda () (false-if-exception (connection client))))))
         (loop))))
    (sockaddr:port (getsockname listener))))

(define* (serve name #:key proxy?)
  (let ((identity (pem name)))
    (listen-with (lambda (client) (connection client identity proxy?)))))

(define (connection client identity proxy?)
  (when proxy?
    (setvbuf client 'none)
    (let ((request (read-request client)))
      (show "proxy: " (request-method request) " "
            (string-prefix? "localhost:" (uri->string (request-uri request)))))
    (write-response (build-response) client))
  (let* ((port (tls-server-port client identity identity))
         (request (read-request port))
         (body (read-request-body request))
         (answer (match (split-and-decode-uri-path (uri-path (request-uri request)))
                   (("slow")
                    (let ((before collections))
                      (wait-for (> collections (+ before 5))))
                    (string->utf8 "slow"))
                   (("together")
                    (count! here)
                    (wait-for (>= here 8))
                    (string->utf8 "slow"))
                   (("echo") body)
                   (_ (string->utf8 "hello")))))
    (write-response (build-response
                     #:headers `((content-type . (application/octet-stream))
                                 (content-length . ,(bytevector-length answer))
                                 (connection . (close))))
                    port)
    (write-response-body (build-response #:port port) answer)
    (close-port port)))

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
        (('tls-certificate-error reason #f server (detail))
         ;; (The times in some details are the run's.)
         (list reason server (first (string-split detail #\:))))
        (('tls-error _ message arguments . _) (apply format #f message arguments))
        (_ (cons key args))))))

(current-https-proxy #f)
(x509-certificate-directory authorities)

(define good (serve "localhost"))
(show "good certificate: " (outcome (get good "")))
(show "no authority: " (outcome (parameterize ((x509-certificate-directory nothing-trusted))
                                  (get good ""))))
(show "not verified: " (outcome (parameterize ((x509-certificate-directory nothing-trusted))
                                  (get good "" #:verify-certificate? #f))))
(show "another host: " (outcome (get (serve "example") "")))
(show "another host, not verified: "
      (outcome (get (serve "example") "" #:verify-certificate? #f)))
(define self-signed (serve "self-signed"))
(show "self-signed: " (outcome (get self-signed "")))
(show "expired: " (outcome (get (serve "expired") "")))
(show "not yet valid: " (outcome (get (serve "not-yet-valid") "")))
(let ((port (serve "address")))
  (show "an address: "
        (outcome (utf8->string (body-of (format #f "https://127.0.0.1:~a/" port)))))
  (show "a name for an address: " (outcome (get port ""))))
;; Peers that are no TLS servers: they say ANSWER and end their side.
(define (answers answer)
  (listen-with (lambda (client)
                 (display answer client)
                 (shutdown client 1)
                 (get-bytevector-all client)
                 (close-port client))))
(show "no TLS there: " (outcome (get (answers "HTTP/1.1 400 Bad Request\r\n\r\n") "")))
(show "no answer: " (outcome (get (answers "") "")))
;; An uncaught one, as Guile prints it.
(catch 'tls-certificate-error
  (lambda () (get good "" #:port (open-socket-for-uri (url self-signed ""))))
  (lambda (key . args) (print-exception (current-output-port) #f key args)))
(let ((proxy (serve "localhost" #:proxy? #t)))
  (parameterize ((current-https-proxy (string-append "http://localhost:" (number->string proxy))))
    (show "through a proxy: " (outcome (get good "")))))

(define big (make-bytevector 3000000))
(let loop ((i 0) (x 1))
  (when (< i (bytevector-length big))
    (bytevector-u8-set! big i (logand x 255))
    (loop (1+ i) (modulo (* x 48271) 2147483647))))
(show "3 MB there and back: "
      (equal? big (body-of (url good "echo") #:method 'POST #:body big)))

;; Both ways at once: one thread writes while another reads what comes back.
(let* ((echo (listen-with
              (lambda (client)
                (let ((port (tls-server-port client (pem "localhost") (pem "localhost"))))
                  (let loop ()
                    (let ((bytes (get-bytevector-some port)))
                      (unless (eof-object? bytes)
                        (put-bytevector port bytes)
                        (force-output port)
                        (loop))))
                  (close-port port)))))
       (socket (socket PF_INET SOCK_STREAM 0))
       (port (begin
               (connect socket AF_INET INADDR_LOOPBACK echo)
               (tls-client-port socket "localhost" (pem "authority"))))
       (writer (call-with-new-thread
                (lambda () (put-bytevector port big) (force-output port)))))
  (show "both ways at once: " (equal? big (get-bytevector-n port (bytevector-length big))))
  (join-thread writer)
  (close-port port))

;; A thread that waits on a connection holds up nobody: another one
;; allocates and collects meanwhile, and the answer waits for that.
(let* ((waiting (call-with-new-thread (lambda () (get good "slow"))))
       (rounds (let loop ((n 0))
                 (if (thread-exited? waiting)
                     n
                     (begin (make-list 1000 n) (gc) (count! collections) (loop (1+ n)))))))
  (show "a waiting thread: " (join-thread waiting) ", collections meanwhile: " (> rounds 5)))

(show "8 threads: "
      (delete-duplicates
       (map join-thread
            (map (lambda (i)
                   (call-with-new-thread
                    (lambda () (map (lambda (j) (gc) (get good "")) (iota 5)))))
                 (iota 8)))))

;; One kernel thread, sockets that do not block: all wait at once for
;; answers that come when the server has all eight requests.
(define (fiber-get path)
  ;; By hand: macOS has no SOCK_NONBLOCK for `open-socket-for-uri'.
  (let ((port (socket PF_INET SOCK_STREAM 0)))
    (connect port AF_INET INADDR_LOOPBACK good)
    (fcntl port F_SETFL (logior O_NONBLOCK (fcntl port F_GETFL)))
    (get good path #:port ((@@ (web client) tls-wrap) port "localhost"))))
(let* ((waiting 0)
       (most 0)
       (answers (run-fibers
                 (lambda ()
                   (let ((answers (make-channel)))
                     (for-each (lambda (i)
                                 (spawn-fiber
                                  (lambda ()
                                    (set! waiting (1+ waiting))
                                    (set! most (max most waiting))
                                    (let ((answer (outcome (fiber-get "together"))))
                                      (set! waiting (1- waiting))
                                      (put-message answers answer)))))
                               (iota 8))
                     (map (lambda (i) (get-message answers)) (iota 8))))
                 #:parallelism 1 #:hz 0)))
  (show "8 fibers: " (delete-duplicates answers) ", together: " (= most 8)))

(delete-file (string-append authorities "/authority.pem"))
(rmdir nothing-trusted)
(rmdir authorities)
