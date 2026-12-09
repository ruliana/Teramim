;; A module gains an import after code that resolved names through its
;; imports has run.  A procedure that ran before keeps the variable it
;; found; one first entered afterwards finds the new binding (Guile's
;; evaluator; compiled Guile shares one lookup per name in the file).
(define-module (imports-late))

;; Assigned, so that the compiler does not inline them.
(define early #f)
(define late #f)
(set! early (lambda () (eq? read-char (@ (guile) read-char))))
(set! late (lambda () (eq? read-char (@ (guile) read-char))))
(display (early)) (newline)

(use-modules (rnrs io simple))

(display (early)) (newline)
(display (late)) (newline)
