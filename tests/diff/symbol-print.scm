(write (list '1+ '1- '- '+ '... '-> 'a.b (string->symbol "a b") (string->symbol "") (string->symbol "1x") (string->symbol "#foo") (string->symbol "x;y") (string->symbol ".") (string->symbol "+5") 'foo: (string->symbol ":bar") (string->symbol "(x)") (string->symbol "a\tb")))
(newline)
(display (list '1+ (string->symbol "a b")))
(display '1+) (newline) (display (list '1+ "s" #\a)) (newline) (display (vector '1+))(newline)(display (cons 'a '1+))

