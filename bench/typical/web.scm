;; Web: the server's side of 20,000 requests and the client's of 20,000
;; responses, over memory ports: parse, route, HTML from SXML, write.
(use-modules (web server) (web request) (web response) (web uri) (sxml simple)
             (srfi srfi-1) (ice-9 match) (rnrs bytevectors) (rnrs io ports))

(define items
  (map (lambda (i) (list i (string-append "Item " (number->string i)) (* i 37))) (iota 50)))
(define (query r)
  (let ((q (uri-query (request-uri r))))
    (if q
        (map (lambda (kv)
               (match (string-split kv #\=)
                 ((k v) (cons k (uri-decode v)))
                 ((k) (cons k ""))))
             (string-split q #\&))
        '())))
(define (html title . body)
  (values '((content-type . (text/html (charset . "utf-8"))))
          (lambda (port)
            (sxml->xml `(html (head (title ,title)) (body (h1 ,title) ,@body)) port))))
(define (handler r body)
  (match (split-and-decode-uri-path (uri-path (request-uri r)))
    (("items")
     (let ((low (string->number (or (assoc-ref (query r) "min") "0"))))
       (html "Items"
             `(table ,@(filter-map
                        (match-lambda
                          ((id name price)
                           (and (>= price low)
                                `(tr (td (@ (class "id")) ,(number->string id))
                                     (td ,name) (td ,(number->string price))))))
                        items)))))
    (("hello" who) (html (string-append "Hello " who)))
    (_ (values (build-response #:code 404) "not found"))))

(define (get path)
  (string->utf8
   (string-append "GET " path " HTTP/1.1\r\nHost: localhost:8080\r\n"
                  "User-Agent: Mozilla/5.0 (X11; Linux x86_64)\r\n"
                  "Accept: text/html,application/json;q=0.9\r\nAccept-Language: en\r\n\r\n")))
(define paths
  (vector (get "/items?min=1500") (get "/hello/maria") (get "/nope") (get "/hello/a%20b?x=1")))

;; What (web server http) does with one request.
(define (serve bytes)
  (let* ((r (read-request (open-bytevector-input-port bytes))))
    (call-with-values (lambda () (handler r #f))
      (lambda (response body)
        (call-with-values (lambda () (sanitize-response r response body))
          (lambda (response body)
            (call-with-values open-bytevector-output-port
              (lambda (port result)
                (let ((response (write-response response port)))
                  (when body (write-response-body response body))
                  (result))))))))))

(define (receive bytes)
  (let* ((r (read-response (open-bytevector-input-port bytes)))
         (body (utf8->string (read-response-body r))))
    (+ (response-code r) (string-length body))))

(define total
  (let lp ((i 0) (n 0))
    (if (= i 20000)
        n
        (lp (+ i 1) (+ n (receive (serve (vector-ref paths (logand i 3)))))))))
(display total) (newline)
(display (utf8->string (serve (vector-ref paths 1)))) (newline)
