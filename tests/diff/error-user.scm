(define (check x) (if (< x 0) (error "negative!" x) x))
(write (check 5)) (newline)
(check -1)
