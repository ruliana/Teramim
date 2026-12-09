;; Shared and read-only strings, string errors, Unicode character data
;; (strings.c, srfi-13.c, srfi-14.c, chars.c; libunistring).
(define (t th) (catch #t th (lambda a (write a) (newline))))
(define-syntax-rule (show e) (t (lambda () (write e) (newline))))

;; substring/shared: writes show through both strings.
(define str (string-copy "foofoofoo"))
(define sh (substring/shared str 2 7))
(string-upcase! (substring/shared sh 1 4))
(show (list str sh (string-length sh) (string-append sh "!") (string->list sh)))
(show (list (equal? sh "oFOOf") (= (string-hash sh) (string-hash "oFOOf"))))
(string-set! str 2 #\X)
(show sh)
(show (eq? str (substring/shared str 0)))
(show (list (substring sh 1 3) (string-index sh #\O)))
;; G18: Guile answers foXFO and hello.
(show (string->symbol sh))
(show (string->symbol (substring/shared (string-copy "hello world") 6 11)))

;; Read-only strings.
(show (string-set! (substring/read-only (string-copy "abc") 0) 1 #\space))
(show (string-set! (symbol->string 'abc) 1 #\space))
(show (string-fill! (symbol->string 'abc) #\x))
(show (string-upcase! (substring/shared (symbol->string 'abcdef) 1 3)))

;; Errors.
(show (string-ref "hello" 7))
(show (string-ref "hello" -1))
(show (string-ref (string) 0))
(show (string-set! (string-copy "hello") 9 #\a))
(show (apply string (let ((l (list #\a #\b))) (set-cdr! (cdr l) l) l)))
(show (symbol? (gensym "foo")))
(show (car (gensym 'foo)))
(show (char-set-ref (char-set #\a) 1000))

;; Optional arguments.
(show (string-split "a:b c" (char-set #\: #\space)))
(show (string-split " a b " char-whitespace?))
(show (string-split "" char-whitespace?))
(show (string-split "a:b c" 3))
(show (string->list "abcdef" 2 4))
(show (string->list "abcdef" 2))
(show (map (lambda (g) (string-join '("a" "b") ":" g)) '(infix strict-infix prefix suffix)))
(show (map (lambda (g) (string-join '() ":" g)) '(infix prefix suffix)))
(show (string-join '() ":" 'strict-infix))
(show (string-join '("a") ":" 'foo))
(show (let ((s (string-copy "abcdef"))) (string-fill! s #\x 2 4) s))

;; Character data.
(show (map char-general-category (list #\a #\A #\1 #\space #\x301 #\x2028 #\x1F600 #\xE000)))
(show (map char->integer (map char-upcase (list #\ÿ #\ǆ #\ß #\x10428))))
(show (map char->integer (map char-titlecase (list #\ǆ #\a))))
(show (list (string-upcase "straße ǆ") (string-titlecase "hello wORLD ǆx")))
(show (map char-alphabetic? (list #\a #\λ #\1 #\x2160 #\_)))
(show (map char-numeric? (list #\1 #\x661 #\x2160 #\a)))
(show (map char-whitespace? (list #\space #\xA0 #\x2028 #\a)))
(show (map string->list (list (string-normalize-nfd "é") (string-normalize-nfc "e\x301;")
                              (string-normalize-nfkc "ﬁ") (string-normalize-nfkd "Å"))))
(show (list #\x301 #\x20dd #\a))
(use-modules (ice-9 unicode))
(show (list (char->formal-name #\λ) (formal-name->char "GREEK SMALL LETTER LAMDA")
            (formal-name->char "NO SUCH NAME")))
(show (list (char-set-size char-set:letter) (char-set-size char-set:digit)
            (char-set-size char-set:title-case) (char-set-size char-set:punctuation)))
