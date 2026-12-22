;; One thread stores fresh objects where others read them, without a
;; lock: a reader sees an old object or a new one, never one that is not
;; filled in yet. (Processors that reorder stores, AArch64, need the
;; store of the pointer to come after the object's own.)
(use-modules (ice-9 threads) (srfi srfi-1) (srfi srfi-9))

(define-record-type point (make-point x y) point? (x point-x set-point-x!) (y point-y))
(define-record-type cell (make-cell v) cell? (v cell-v set-cell-v!))

(define (fresh i)
  (case (modulo i 4)
    ((0) (cons i (list i i)))
    ((1) (vector i i i i))
    ((2) (make-point i (number->string i)))
    (else (let ((j i)) (lambda (k) (cons j k))))))

(define (whole? o)
  (cond ((pair? o) (and (= (car o) (cadr o)) (= (car o) (caddr o)) (null? (cdddr o))))
        ((vector? o) (and (= (vector-length o) 4) (= (vector-ref o 0) (vector-ref o 3))))
        ((point? o) (string=? (number->string (point-x o)) (point-y o)))
        ((procedure? o) (eq? (cdr (o 'k)) 'k))
        (else #f)))

(define top (fresh 0))
(define (try name store! load)
  (define done #f)
  (store! (fresh 0))
  (let* ((readers
          (map (lambda (r)
                 (call-with-new-thread
                  (lambda ()
                    (let lp ((bad 0))
                      (if done bad (lp (if (whole? (load)) bad (+ bad 1))))))))
               (iota 3)))
         (writer (call-with-new-thread
                  (lambda () (do ((i 0 (+ i 1))) ((= i 300000)) (store! (fresh i)))))))
    (join-thread writer)
    (set! done #t)
    (display name) (display " ")
    (display (fold + 0 (map join-thread readers)))
    (newline)))

(let ((p (list #f)))
  (try "car" (lambda (o) (set-car! p o)) (lambda () (car p)))
  (try "cdr" (lambda (o) (set-cdr! p o)) (lambda () (cdr p))))
(let ((v (make-vector 8 #f)) (n 0))
  (try "vector" (lambda (o) (set! n (modulo (+ n 1) 8)) (vector-set! v n o)) (lambda () (or (vector-ref v 5) '(1 1 1))))
  (try "vector, constant index" (lambda (o) (vector-set! v 2 o)) (lambda () (vector-ref v 2))))
(let ((c (make-cell #f)))
  (try "record" (lambda (o) (set-cell-v! c o)) (lambda () (cell-v c))))
(let ((b #f))
  (try "local variable" (lambda (o) (set! b o)) (lambda () b)))
(try "global variable" (lambda (o) (set! top o)) (lambda () top))
(let ((p (make-object-property)))
  (try "object property" (lambda (o) (set! (p 'k) o)) (lambda () (p 'k))))
