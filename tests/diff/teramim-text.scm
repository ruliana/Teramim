;; Text that Teramim's own modules read and write: JSON, bencode, and the
;; forms and parens of a program.
(use-modules (srfi srfi-1) (ice-9 match) (ice-9 binary-ports) (rnrs bytevectors)
             (teramim json) (teramim bencode) (teramim errors))
(define text-forms (@@ (teramim definitions) text-forms))
(define text-with (@@ (teramim definitions) text-with))
(define-syntax-rule (try e)
  (begin (write (catch #t (lambda () e) (lambda (key . _) key))) (newline)))

;; JSON
(for-each (lambda (x) (try (equal? x (string->json (json->string x)))))
          (list 'null #t #f 0 -12 1.5 "" "a\"\\\n\té😀\x01;" #() '() #(1 #("a" null) (("b" . #()))) '(("a" . 1) ("é" . (("b" . #f))))))
(for-each (lambda (text) (try (string->json text)))
          '(" [1, 2.5e1, \"\\u00e9\\ud83d\\ude00\"] \n" "{\"a\": {}}"
            "1e400" "-1e400" "\"\\u+0e9\"" "\"\\u 0e9\"" "1 2" "[1] x" "" "[1," "\"a" "tru" "+" "1/2"))

;; Bencode
(define (decode bytes) (read-bencode (open-bytevector-input-port bytes)))
(for-each (lambda (x) (try (equal? x (decode (bencode x)))))
          (list 0 -12 "" "é" #() '() #(1 "a" #()) '(("a" . 1) ("b" . #((("c" . "d")))))))
(try (utf8->string (bencode '(("b" . 1) ("a" . (("d" . 2) ("c" . 3)))))))
(for-each (lambda (text) (try (decode (string->utf8 text))))
          '("" "i1" "3:ab" "ie" "GET / HTTP/1.1" "di1ei2ee" "99999999999999999999:a" "2000000000:a"))
(try (decode #vu8(49 58 233)))          ; 1:, and a byte that is not UTF-8

;; Forms.  Every program of two pieces is read as `read' reads it: only
;; comments and space are outside of the forms, and none in front of the
;; text of one.
(define (data text)
  (call-with-input-string text
    (lambda (port)
      (let loop ((l '())) (let ((x (read port))) (if (eof-object? x) (reverse l) (loop (cons x l))))))))
(define definitions
  '("(define a 1)" "(define (a) 2)" "(define\t(b x)\n  ;; )\n\tx)" "(define-public c \"(\n\")"
    "(define-method (m (x <string>)) #\\))" "(define-method (m x) '|a b|)" "(begin (define d 1))"
    "(define λ '(#| ( |# é))"))
(define pieces
  (append '("\n" " " "\t" "\r\n" "; (note\n" "#| (define a 0) |#" "#;(define a 0) " "(display 1)" "'x\n" "\"é\n\""
            "#!r6rs " "#! ( !#" "#{a (b}# " "{ " "a}b ")
          definitions))
(define programs (append-map (lambda (a) (map (lambda (b) (string-append a b)) pieces)) pieces))
(define (wrong ok?) (filter (lambda (text) (not (ok? text))) programs))
(define-syntax-rule (private name ...)
  (begin (define (name f) ((@@ (teramim definitions) name) f)) ...))
(private form-text form-datum form-start form-end form-line)

(try (length programs))
(try (wrong (lambda (text)
              (let loop ((forms (text-forms text #f)) (at 0))
                (match forms
                  (() (null? (data (substring text at))))
                  ((f . rest)
                   (and (null? (data (substring text at (form-start f))))
                        (equal? (data (form-text f)) (list (form-datum f)))
                        (not (memv (string-ref (form-text f) 0) '(#\space #\newline #\tab #\return #\;)))
                        (not (string-prefix? "#|" (form-text f)))
                        (not (string-prefix? "#;" (form-text f)))
                        (equal? (form-text f) (substring text (form-start f) (form-end f)))
                        (= (form-line f) (string-count text #\newline 0 (form-start f)))
                        (loop rest (form-end f)))))))))

;; A definition saved into a text: every other form stays.
(define (key datum)
  (match datum
    (('define-method what . _) what)
    (((or 'define 'define-public) (name . _) . _) name)
    (((or 'define 'define-public) name . _) name)
    (_ datum)))
(define (saved forms new)                ; in the place of the last one, which is in effect
  (let* ((l (reverse forms))
         (old (find-tail (lambda (x) (equal? (key x) (key new))) l)))
    (reverse (if old
                 (append (drop-right l (length old)) (cons new (cdr old)))
                 (cons new l)))))
(try (wrong (lambda (text)
              (every (lambda (code)
                       (equal? (data (text-with text code)) (saved (data text) (car (data code)))))
                     '("(define a 9)" "(define (z) 9)")))))
(try (text-with "#| the tax |#\n(define tax 1) ; %\n" "(define tax 2)"))
(try (text-with "(define a 1)" "(define b 2)"))

;; Parens: each one closes where the reader ends the datum, a program that
;; reads has no complaint, and one paren more is noticed.
(try (wrong (lambda (text)
              (let ((lexemes (lex text)))
                (every (lambda (l)
                         (or (not (eq? (lx-type l) 'open))
                             (= 1 (length (data (substring text (lx-start l) (lx-end (matching-close lexemes l))))))))
                       lexemes)))))
(try (filter paren-diagnosis programs))
(try (wrong (lambda (text)
              (every (lambda (paren) (paren-diagnosis (string-append text "\n" paren))) '("(" ")" "[" "]")))))
(try (map (lambda (l) (list (lx-type l) (lx-line l) (lx-col l))) (lex "(a\t#|\n|# \"b\" #{c d}#)")))
