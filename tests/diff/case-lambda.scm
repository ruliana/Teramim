(define area (case-lambda ((r) (* 3 r r)) ((w h) (* w h)) ((a b . rest) (list a b rest))))
(write (list (area 2) (area 3 4) (area 1 2 3 4))) (newline)
(define* (opt a #:optional (b 10)) (+ a b))
(write (list (opt 1) (opt 1 2))) (newline)
