;; Decimal digits that are not ASCII: Guile takes them in every place of a
;; number but the first of an integer.
(define texts
  '("1３" "３" "+３" "３1" "-1３" "1٣" "1߃" "1𝟎" "1𑁦" "1²" "1①" "1é"
    "1.３" ".３" "-.３" ".5３" "1.５e３" "1.#３" "1#.３" "1３#" "1#３"
    "1e３" "1e+３" "1e-３" "1e3３" "1e５５５" "1e55５"
    "1/３" "1/0１" "1/2３" "1３/4" "1+３i" "1+2３i" "1@３" "+nan.３"
    "#d３" "#d1３" "#e1３" "#e1.３" "#xA３" "#xAＡ" "#b1１" "#b1２" "#o1７" "#o1８"))
(for-each
 (lambda (text)
   (write (list text (string->number text) (string->number text 16)
                (catch #t (lambda () (call-with-input-string text read)) (lambda (key . _) key))))
   (newline))
 texts)
(define (digits n) (make-string n #\7))
(write (string->number (string-append "1." (digits 50000))))
(write (= (string->number (string-append "#e." (digits 100)))
          (/ (string->number (digits 100)) (expt 10 100))))
(newline)
