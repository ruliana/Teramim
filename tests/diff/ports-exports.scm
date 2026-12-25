;; Names (ice-9 ports) exports, asked of that module alone.
(define (value name) (module-ref (resolve-interface '(ice-9 ports)) name))
(define port ((value '%make-void-port) "w"))
(display "gone" port)
(write (list (output-port? port) (input-port? port))) (newline)
(write (list (integer? (value 'SEEK_DATA)) (integer? (value 'SEEK_HOLE)))) (newline)
