;; What Teramim's own modules promise with `define/spec', tried on
;; generated inputs.  Here is what the inputs are made of.
(use-modules (teramim spec) (srfi srfi-1) (ice-9 binary-ports) (rnrs bytevectors)
             (teramim json) (teramim bencode) (teramim definitions) (teramim errors))

(define-syntax-rule (text-of piece ...)
  (built-by string-concatenate (list-of (one-of piece ...))))

(define-generator (@@ (teramim json) json-text?)
  (text-of "1" " " "\"" "[" "]" "{" "}" "," ":" "\"a\":" "\\" "\\u" "00" "e9" "d83d" "\\ude00" "a"
           "-" "." "e" "+" "400" "true" "false" "null" "\t"))

(define-generator (@@ (teramim bencode) byte-port?)
  (built-by (lambda (text byte)
              (open-bytevector-input-port
               (u8-list->bytevector (append (bytevector->u8-list (string->utf8 text)) (list byte)))))
            (text-of "i" "l" "d" "e" "-" "0" "1" "2" "1:a" "0:" ":" "2:é" "1:é" "GET /" "99999999999999999999")
            (between 0 255)))

;; Text that may or may not read.
(define-generator (@@ (teramim errors) source?)
  (text-of "a" " " "\n" "(" ")" "[" "]" "{" "}" "\"" "\\" "|" "#t " ";" "#|" "|#" "#;" "'" "`" ",@"
           "\t" "#\\" "#(" "#u8(" "#!" "!#" "#{" "}#" "#:k" "." "λ" "1" "(define (f x)\n  "))

;; Programs: what is between the forms may hide some of them.
(define-generator (@@ (teramim definitions) definition?)
  (one-of "(define a 1)" "(define (a) 2)" "(define\t(b x)\n  ;; )\n\tx)" "(define-public c \"(\n\")"
          "(define-method (m (x <string>)) #\\))" "(define-method (m x) '|a b|)" "(begin (define d 1))"
          "(define λ '(#| ( |# é))"))
(define-generator (@@ (teramim definitions) program?)
  (built-by string-concatenate
            (list-of (or (one-of "\n" " " "\t" "\r\n" "; (note\n" "#| (define a 0) |#" "#;(define a 0) " "(display 1)" "'x\n" "\"é\n\"")
                         (@@ (teramim definitions) definition?)))))

;; What the tokenizer sees is what the reader reads: from each open paren
;; to its close paren is a datum, and one paren more is noticed.
(define (data text)
  (call-with-input-string text
    (lambda (port)
      (let loop ((l '())) (let ((x (read port))) (if (eof-object? x) (reverse l) (loop (cons x l))))))))
(define/spec (parens-match (text (@@ (teramim definitions) program?))) -> boolean?
  #:ensures identity
  (let ((lexemes (lex text)))
    (every (lambda (l)
             (or (not (eq? (lx-type l) 'open))
                 (= 1 (length (data (substring text (lx-start l) (lx-end (matching-close lexemes l))))))))
           lexemes)))
(define/spec (paren-noticed (text (@@ (teramim definitions) program?)) (paren (one-of "(" ")" "[" "]"))) -> boolean?
  #:ensures identity
  (pair? (paren-diagnosis (string-append text "\n" paren))))

(for-each (lambda (module) (check-specs #:module module #:count 300))
          '((teramim json) (teramim bencode) (teramim definitions) (teramim errors)))
(check-specs #:count 300 #:module (module-name (current-module)))
