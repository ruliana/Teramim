;; Read module names, print each with the names it exports that have a
;; value, one line for each: tera exports.scm <MODULES
;; Each module's time to load goes to stderr, as in tests/times.sh.
(use-modules (srfi srfi-1))
(define modules
  (let lp ((m (read)) (l '()))
    (if (eof-object? m) (reverse l) (lp (read) (cons m l)))))
(define (names interface)
  (define (own m)
    (filter-map (lambda (binding) (and (variable-bound? (cdr binding)) (car binding)))
                (module-map cons m)))
  (sort (delete-duplicates (append (own interface) (append-map own (module-uses interface))))
        (lambda (a b) (string<? (symbol->string a) (symbol->string b)))))
(define (show module names)
  (format #t "~s ~a\n" module (string-join (map symbol->string names) " ")))
(for-each
 (lambda (module)
   (define start (get-internal-real-time))
   (catch #t
     (lambda () (show module (names (resolve-interface module))))
     (lambda (key . args) (format #t "~s DOES NOT LOAD: ~s\n" module key)))
   (format (current-error-port) "time ~a ~s\n"
           (/ (round (/ (* 10 (- (get-internal-real-time) start)) internal-time-units-per-second)) 10.0) module))
 modules)
(show '(guile) (sort (module-map (lambda (name var) name) (resolve-module '(guile)))
                     (lambda (a b) (string<? (symbol->string a) (symbol->string b)))))
(force-output)
(primitive-_exit 0)
