;;; bencode.scm -- the encoding of nREPL's messages.
(define-module (teramim bencode)
  #:use-module (ice-9 match)
  #:use-module (ice-9 binary-ports)
  #:use-module (rnrs bytevectors)
  #:use-module (teramim spec)
  #:export (bencode read-bencode))

;; An alist from strings is a dictionary.
(define-spec message?
  (or exact-integer? string? (vector-of message?) (list-of (pair-of string? message?))))

;; The next value of the binary port, or the end-of-file object if it
;; ends before one is complete.  Anything but bencode is an error, such
;; as the request a web page can make a browser send to a port.
;; Bytes of a string: what is said to be longer is no message.
(define longest (expt 2 30))

(define-spec byte-port? input-port?)
(define/spec (read-bencode (port byte-port?)) -> (or eof-object? message?)
  #:raises 'misc-error
  (define (byte)
    (let ((b (get-u8 port)))
      (if (eof-object? b) (throw 'end) (integer->char b))))
  (define (bad c) (error "not bencode:" c))
  ;; The integer that starts with the characters READ, up to END.
  (define (integer read end)
    (let lp ((l read))
      (let ((c (byte)))
        (cond ((char=? c end)
               (or (string->number (list->string (reverse l))) (bad c)))
              ((or (char<=? #\0 c #\9) (and (null? l) (char=? c #\-)))
               (lp (cons c l)))
              (else (bad c))))))
  ;; The values up to the `e' that ends them.
  (define (items)
    (let lp ((l '()))
      (match (byte)
        (#\e (reverse l))
        (c (lp (cons (value c) l))))))
  (define (value c)
    (case c
      ((#\i) (integer '() #\e))
      ((#\l) (list->vector (items)))
      ((#\d) (let lp ((l (items)))
               (match l
                 (() '())
                 (((? string? k) v . rest) (acons k v (lp rest)))
                 (_ (bad c)))))
      ((#\0 #\1 #\2 #\3 #\4 #\5 #\6 #\7 #\8 #\9)
       (let* ((n (integer (list c) #\:))
              (bv (cond ((= n 0) #vu8())
                        ((<= n longest) (get-bytevector-n port n))
                        (else (bad c)))))
         (if (and (bytevector? bv) (= (bytevector-length bv) n))
             (or (false-if-exception (utf8->string bv)) (bad c))
             (throw 'end))))
      (else (bad c))))
  (catch 'end
    (lambda () (value (byte)))
    (lambda _ the-eof-object)))

;; The dictionaries of X in the order they are sent in.
(define (sorted x)
  (match x
    ((? vector?) (list->vector (map sorted (vector->list x))))
    (((keys . values) ...)
     (sort (map cons keys (map sorted values)) (lambda (a b) (string<? (car a) (car b)))))
    (_ x)))

;; The bytes of X.
(define/spec (bencode (x message?)) -> bytevector?
  #:ensures (lambda (bytes)
              (equal? (read-bencode (open-bytevector-input-port bytes)) (sorted x)))
  (call-with-values open-bytevector-output-port
    (lambda (port bytes)
      (define (put s) (put-bytevector port (string->utf8 s)))
      (let encode ((x (sorted x)))
        (match x
          ((? string?)
           (let ((bv (string->utf8 x)))
             (put (number->string (bytevector-length bv)))
             (put ":")
             (put-bytevector port bv)))
          ((? exact-integer?)
           (put "i") (put (number->string x)) (put "e"))
          ((? vector?)
           (put "l") (for-each encode (vector->list x)) (put "e"))
          (((keys . values) ...)
           (put "d")
           (for-each (lambda (key value) (encode key) (encode value)) keys values)
           (put "e"))))
      (bytes))))
