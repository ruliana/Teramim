;; calls.scm PER-NAME (MODULE NAME)...: calls each procedure with random
;; arguments and prints CALL => RESULT | ARGUMENTS AFTER, a line each.
;; calls.scm names: prints the procedures to call.
;; The same on Guile and tera: the arguments depend on the name alone.
(use-modules (srfi srfi-1) (srfi srfi-4) (srfi srfi-13) (srfi srfi-14)
             (rnrs bytevectors) (ice-9 regex) (ice-9 match))

(define modules
  '((guile) (srfi srfi-1) (srfi srfi-13) (srfi srfi-14) (srfi srfi-19) (srfi srfi-43)
    (srfi srfi-60) (srfi srfi-4) (rnrs bytevectors) (rnrs arithmetic fixnums)
    (rnrs arithmetic flonums) (rnrs arithmetic bitwise) (ice-9 string-fun)
    (ice-9 vlist) (ice-9 list) (ice-9 q) (web uri) (texinfo string-utils)))

;; Left out: what depends on the process, the machine or the time, what
;; ends or blocks the process, and syntax.
(define not-called
  (make-regexp "port|file|exit|time|random|module|gc|hash|addr|proc|user|group|env|thread|mutex|signal|sleep|dir|sock|sched|stack|memo|load|debug|print|options|enable|disable|weak|fluid|dynamic|syntax|async|current|alloc|make-|tmp|host|serv|proto|net|pid|tty|locale|eval|macro|frame|continuation|prompt|catch|throw|error|exception|raise|abort|struct|record|vtable|guard|object|%|system|string->pointer|pointer|write|display|read|input|output|newline|backtrace|fork|exec|kill|alarm|wait|poll|select|sync|sig|link|chmod|chown|stat|umask|nice|prio|rlimit|crypt|uname|bindtext|gettext|domain|version|build|config|date|julian|circular|unfold|iota|xcons|call-with|values|apply|force|delay|promise|run-|hook|trap|source|primitive|affinity|clone|unshare|pipe|open|close|seek|truncate|flock|fsync|fcntl|batch|self|identifier|gensym|symbol-|set-|interned|nested|local|variable|with|use|import|export|autoload|resolve|expect|assert|@|let|define|environment|effective|major|minor|micro|start|top|parameter|getgr|getpw|mkstemp|mknod|setsid|setpgid|spawn|pgrp|generate-temporaries"))
;; Left out: a random argument makes these fill the memory or run for long.
(define too-much
  '(quit getpass ice-9-debug make-list expt string-pad string-pad-right list-tabulate
    exact-integer-sqrt ash arithmetic-shift bitwise-arithmetic-shift
    bitwise-arithmetic-shift-left append-reverse! vlist-cons tabulate while do
    stream-tabulate xsubstring string-xcopy! array-fill! restricted-vector-sort!
    reverse-bit-field rotate-bit-field alist-vhash count-lines nil-something
    array-copy! center-string left-justify-string right-justify-string))

(define (names)
  (append-map
   (lambda (module)
     (map (lambda (name) (list module name))
          (sort (filter (lambda (name)
                          (and (not (memq name too-much))
                               (not (regexp-exec not-called (symbol->string name)))))
                        (module-map (lambda (name _) name) (resolve-interface module)))
                (lambda (a b) (string<? (symbol->string a) (symbol->string b))))))
   modules))

;; New for each call: some procedures change their arguments.
(define-syntax-rule (thunks e ...) (vector (lambda () e) ...))
(define arguments
  (thunks 0 1 2 3 5 -1 7 255 1.5 -0.0 0.0 1/2 -7/3 (ash 1 61) (ash 1 64) +inf.0 +nan.0 1+2i
          #t #f '() 'a 'bc #:k #\a #\b #\space #\λ
          "" "abc" (string-copy "abc") "abd" "ABC" "hello world" "aλb" " x " "a,b,c" (string #\a)
          (list 1 2 3) (list 3 1 2) (list 'a 'b) (list "a" "b") (cons 1 2)
          (list (cons 'a 1) (cons 'b 2)) (list #\a #\b)
          (vector) (vector 1 2 3) (vector 3 1) (bytevector-copy #vu8(1 2 3 4 5 6 7 8)) (make-bytevector 0)
          (u8vector 1 2) (f64vector 1.5 2.5)
          car + < even? char-upcase (lambda (x) x) (lambda (x y) y) (lambda () 1) char=? equal?
          char-set:letter char-set:digit zero? list))

(define (show x)
  (let ((s (call-with-output-string (lambda (port) (write x port)))))
    (cond ((string-contains s "#<procedure") "#<procedure>")
          ;; (an address)
          ((string-index s #\@) "?")
          (else (string-map (lambda (c) (if (char=? c #\newline) #\space c)) s)))))

(define seed 0)
(define (next! n)
  (set! seed (modulo (+ (* seed 1103515245) 12345) (ash 1 40)))
  (modulo (ash seed -12) n))

(define (call-many f name per-name)
  (set! seed (string-fold (lambda (c h) (modulo (+ (* h 31) (char->integer c)) (ash 1 40))) 7 name))
  (do ((i 0 (+ i 1))) ((= i per-name))
    (let* ((args (map (lambda (_) ((vector-ref arguments (next! (vector-length arguments)))))
                      (make-list (next! 5) 0))))
      (format #t "~a ~a => " name (map show args))
      (force-output)
      (format #t "~a | ~a~%"
              (catch #t
                (lambda () (call-with-values (lambda () (apply f args)) (lambda results (map show results))))
                (lambda (key . _) (list 'error key)))
              (map show args)))))

(match (cdr (command-line))
  (("names") (for-each (lambda (n) (write n) (newline)) (names)))
  ((per-name . names)
   (for-each
    (lambda (text)
      (match (call-with-input-string text read)
        ((module name)
         (let ((f (module-ref (resolve-interface module) name #f)))
           (when (and (procedure? f) (not (macro? f)))
             (call-many f text (string->number per-name)))))))
    names)))
