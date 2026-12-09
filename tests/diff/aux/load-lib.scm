;; Loaded by ../load-modules.scm: uses a macro its loader imported.
(define (classify x) (match x ((a b) (list 'pair a b)) (_ 'other)))
