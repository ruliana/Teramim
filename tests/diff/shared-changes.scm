;; Threads that change the same string, port or environment with no lock:
;; which change wins is open, but nothing breaks, and what nobody changes
;; is read right.
(use-modules (ice-9 threads))
(define (all . thunks) (for-each join-thread (map call-with-new-thread thunks)))
(define-syntax-rule (times n e) (lambda () (do ((i 0 (+ i 1))) ((= i n)) e)))

;; A string whose characters change their width while others read it.
(define s (make-string 100 #\a))
(define (widths i)
  (string-set! s (modulo i 100) (if (< (modulo i 200) 100) #\λ #\a))
  (if (> i 0) (widths (- i 1))))
(define bad 0)
(define (check x len) (if (not (= (string-length x) len)) (set! bad (+ bad 1))))
(all (lambda () (widths 300000))
     (times 3000 (check (string-append s "-" s) 201))
     (times 3000 (check (string-append (substring/shared s 1 99) "é") 99))
     (times 3000 (check (string-upcase s) 100))
     (times 3000 (check (call-with-output-string (lambda (p) (display s p))) 100)))
(write bad) (newline)

;; `localtime' reads the environment too. The time in a zone does not
;; depend on what another thread asks for.
(setenv "KEPT" "kept")
(define (hour zone) (tm:hour (localtime 0 zone)))
(define (vary i)
  (setenv (string-append "V" (number->string (modulo i 1000)))
          (and (< (modulo i 2000) 1000) (make-string (modulo i 50) #\x)))
  (if (> i 0) (vary (- i 1))))
(all (lambda () (vary 6000))
     (lambda () (vary 5500))
     (times 6000 (if (not (equal? (getenv "KEPT") "kept")) (set! bad (+ bad 1))))
     (times 1000 (if (not (= (hour "UTC+3") 21)) (set! bad (+ bad 1))))
     (times 1000 (if (not (= (hour "UTC-9") 9)) (set! bad (+ bad 1))))
     (times 100 (environ)))
(write bad) (newline)

;; A port that two threads close at once: the descriptor is closed once.
;; Another file can have its number right after.
(define (close-twice)
  (let ((p (open-input-file "/dev/null")))
    (all (lambda () (close-port p)) (lambda () (close-port p)))
    (let ((q (open-input-file "/dev/null")))
      (if (not (eof-object? (read-char q))) (set! bad (+ bad 1)))
      (close-port q))))
((times 500 (close-twice)))
(write bad) (newline)

;; Names and values the environment takes.
(define (show x) (write x) (newline))
(setenv "" "x") (show (getenv ""))
(setenv "A=B" "C") (show (getenv "A"))
(putenv "A") (show (getenv "A"))
(show (catch #t (lambda () (setenv "A" "x\0y")) (lambda (k . _) k)))
(environ '("X=1" "Y=" "X2=2=3"))
(show (environ))
(show (map getenv '("X" "Y" "X2" "Z" "KEPT")))
