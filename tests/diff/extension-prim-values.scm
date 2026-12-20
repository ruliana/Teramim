;; Primitives that live in an extension module, used as values (Guile
;; reifies them through `primitive-module`).
(use-modules (rnrs bytevectors) (ice-9 atomic))
(define (roundtrip enc dec s) (dec (enc s)))
(display (roundtrip string->utf8 utf8->string "hello")) (newline)
(display (procedure? utf8->string)) (newline)
(display (map (lambda (f) (procedure? f)) (list string->utf8 bytevector-u8-ref atomic-box-ref))) (newline)
(display (utf8->string (apply string->utf8 (list "abc")))) (newline)
