;; text: regular expressions (match, extract, substitute)
(use-modules (ice-9 regex))
(define lines
  (map (lambda (i) (string-append "user" (number->string i) "@host" (number->string (modulo i 97))
                                  ".example.org says " (number->string (* i i)) " times"))
       (iota 100000)))
(define rx (make-regexp "^([a-z]+)([0-9]+)@([a-z0-9.]+) says ([0-9]+)"))
(define (run)
  (let lp ((l lines) (s 0))
    (if (null? l) s
        (let ((m (regexp-exec rx (car l))))
          (lp (cdr l) (+ s (string->number (match:substring m 2))
                         (string-length (match:substring m 3))))))))
(display (+ (run) (run))) (newline)
(display (string-length
          (apply string-append
                 (map (lambda (l) (regexp-substitute/global #f "[0-9]+" l 'pre "N" 'post)) lines))))
(newline)
