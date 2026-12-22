;; Call random procedures with random arguments: whatever a program
;; passes, the answer is a value or an error, never the end of the
;; process.  Usage: tera primitives.scm SEED CALLS LOG [SKIPPED-NAME...]
;; LOG holds the call that is running; primitives.py reads it after a crash.
(use-modules (srfi srfi-1) (srfi srfi-4) (srfi srfi-4 gnu) (srfi srfi-9) (srfi srfi-13)
             (srfi srfi-14) (srfi srfi-43) (srfi srfi-60)
             (rnrs bytevectors) (rnrs bytevectors gnu) (rnrs io ports)
             (rnrs arithmetic fixnums) (rnrs arithmetic flonums) (rnrs arithmetic bitwise)
             (ice-9 arrays) (ice-9 atomic) (ice-9 binary-ports) (ice-9 hash-table) (ice-9 i18n)
             (ice-9 rdelim) (ice-9 regex) (ice-9 textual-ports) (ice-9 threads) (ice-9 vlist)
             (ice-9 weak-vector) (oop goops) (system foreign))

(define-values (seed calls log-file skipped)
  (apply (lambda (seed calls log . names)
           (values (string->number seed) (string->number calls) log (map string->symbol names)))
         (cdr (command-line))))
(define state (seed->random-state seed))
(define (pick v) (vector-ref v (random (vector-length v) state)))

(define left-out
  (append
   skipped
   ;; They end, replace or stop the process, or wait for something.
   '(exit quit primitive-exit primitive-_exit abort kill raise primitive-fork spawn fork
     execl execle execlp system system* open-process piped-process sleep usleep pause select alarm
     setitimer sigaction restore-signals wait-condition-variable lock-mutex join-thread waitpid
     accept getpass top-repl)
   ;; They change the machine or the descriptors this program uses.
   '(delete-file rename-file rmdir mkdir mkdtemp chdir chroot chmod chown link symlink mknod
     truncate-file copy-file umask flock fcntl setrlimit setuid setgid seteuid setegid setsid
     setpgid setgroups sethostname tcsetpgrp nice setpriority setaffinity putenv setenv unsetenv
     environ setlocale dup dup2 dup->fdes dup->port close close-fdes close-port close-output-port
     close-input-port close-io-port redirect-port move->fdes primitive-move->fdes fdes->ports
     fdopen fdes->inport fdes->outport open-fdes ftw nftw)
   ;; They change the program itself: its modules, ports, options.
   '(set-current-output-port set-current-error-port set-current-input-port set-current-module
     current-module save-module-excursion set-current-dynamic-state module-define! module-add!
     module-remove! module-clear! module-export! module-re-export! module-replace! module-use!
     module-use-interfaces! module-ensure-local-variable! module-make-local-var! module-ref-submodule
     define-module* nested-define! nested-remove! local-define local-remove local-set!
     beautify-user-module! purify-module! reload-module process-use-modules use-srfis
     primitive-load load primitive-load-path load-from-path load-extension set-program-arguments
     debug-set! read-set! print-set! read-enable read-disable print-enable print-disable
     debug-enable debug-disable batch-mode? turn-on-debugging variable-set! variable-unset!
     struct-set! fluid-set! set-struct-vtable-name! gc-disable call-with-new-thread cancel-thread
     system-async-mark abort-to-prompt abort-to-prompt*)
   ;; They read or call the address the program gives.
   '(pointer->bytevector pointer->string pointer->procedure pointer->scm dereference-pointer
     parse-c-struct write-c-struct make-c-struct make-pointer dynamic-func dynamic-call
     dynamic-pointer)))

(define-record-type point (make-point x y) point? (x point-x) (y point-y set-point-y!))

;; Fresh values for every call: the calls change them.
(define-syntax-rule (makers e ...) (vector (lambda () e) ...))
(define values-of
  (makers
   0 1 -1 2 3 5 7 62 63 64 255 256 -5 1000 (ash 1 31) (- (ash 1 31)) (ash 1 32) (ash 1 45)
   (- (ash 1 61)) (- (ash 1 61) 1) (ash 1 61) (ash 1 62) (ash 1 63) (- (ash 1 63)) (ash 1 64)
   (- (ash 1 80)) 1.5 -0.0 1e300 +nan.0 +inf.0 -inf.0 1/2 -7/3 1+2i
   #t #f '() #nil *unspecified* 'a #:key #\a #\λ #\x10ffff #\nul
   "" "abc" (string-copy "aλb") (string-copy "hello world") (make-string 70 #\é)
   (substring/shared "abcdefλ" 2 5) (substring/copy "xyz" 1)
   (list 1 2 3) (list 'a 'b) (cons 1 2) (list (cons 'a 1) (cons 'b 2)) (list "a" "b")
   (list #\a #\b) (iota 20)
   (vector) (vector 1 2 3) (make-vector 40 'x) (make-weak-vector 3 1)
   (make-bytevector 0) (make-bytevector 9 200) (bytevector-slice (make-bytevector 32 1) 3 9)
   (make-bitvector 0) (make-bitvector 5 #f) (make-bitvector 70 #t)
   (make-array 0 2 3) (make-array 1 '(-2 2)) (make-array 0) (make-array 1 0 5) (make-array #\a 3)
   (make-typed-array 'f64 1.0 2 2) (make-typed-array 's16 -3 5)
   (make-shared-array (make-vector 12 1) (lambda (i j) (list (+ (* 4 i) j))) 3 3)
   (make-shared-array (make-vector 12 1) (lambda (i) (list (- 11 (* 3 i)))) 4)
   (let ((h (make-hash-table))) (hash-set! h 1 2) (hashq-set! h 'a 3) h)
   (make-weak-key-hash-table) (vlist-cons 1 vlist-null) (alist->vhash '((a . 1)))
   (make-fluid 1) (make-parameter 2) (make-variable 3) (make-undefined-variable)
   (current-module) (current-dynamic-state) (make-stack #t) (delay 1) (make-point 1 2)
   (make-atomic-box 1) (make-mutex) (make-condition-variable) (make-guardian) (make-hook 1)
   (make-prompt-tag) (seed->random-state 3) (make-locale LC_ALL "C") #'a
   (make-regexp "a(b)?") (string-match "b" "abc") <integer> <class>
   char-set:digit (char-set) char-set:full (string->char-set "aλz")
   (current-time) (gmtime 0) (stat "/") %null-pointer
   (open-input-string "hello λ 12 (a b)") (open-output-string)
   (open-bytevector-input-port #vu8(1 2 3 200 5))
   (make-soft-port (vector (lambda (c) 1) (lambda (s) 1) (lambda () 1) (lambda () #f) (lambda () 1)) "rw")
   car cons + < eq? char-upcase (lambda () 1) (lambda (x) x) (lambda (x) #\b) (lambda (x y) #t)
   (lambda (x y) -1) (lambda (a b c) a) (lambda args 0)))

(define procedures
  (let ((found (make-hash-table)))
    (for-each
     (lambda (module)
       (module-for-each
        (lambda (name var)
          (when (and (variable-bound? var) (procedure? (variable-ref var))
                     (not (string-prefix? "%" (symbol->string name)))
                     ;; They change the module this program runs in.
                     (not (string-prefix? "set-module-" (symbol->string name)))
                     (not (memq name left-out)))
            (hashq-set! found name (variable-ref var))))
        module))
     (cons (resolve-module '(guile)) (module-uses (current-module))))
    (list->vector
     (sort (hash-map->list cons found)
           (lambda (a b) (string<? (symbol->string (car a)) (symbol->string (car b))))))))

;; As many arguments as the procedure takes, at most three optional ones.
(define (random-count proc)
  (let ((arity (or (procedure-minimum-arity proc) '(0 3 #f))))
    (+ (car arity) (random (+ 1 (min 3 (+ (cadr arity) (if (caddr arity) 2 0)))) state))))

(define (show x)
  (catch #t
    (lambda () (let ((s (object->string x))) (substring s 0 (min 60 (string-length s)))))
    (lambda _ "?")))
(define log (open-output-file log-file))
(define (note . args)
  (seek log 0 SEEK_SET) (truncate-file log 0)
  (apply format log args) (force-output log))

;; A call that takes longer is stopped: only the end of the process counts.
(sigaction SIGALRM (lambda (s) (throw 'slow)))
(define (call-quietly proc args)
  (let ((sink (open-output-string)))
    (catch #t
      (lambda ()
        (with-output-to-port sink
          (lambda ()
            (with-error-to-port sink
              (lambda ()
                (with-input-from-string "x y"
                  (lambda () (write (list (apply proc args))))))))))
      (lambda _ #f))))

;; A call can change what the lines below use (a list they hold, an async
;; for this thread): an error of theirs is no fault of the process.
(catch #t
  (lambda ()
    (do ((n 0 (+ n 1))) ((= n calls))
      (let* ((entry (pick procedures))
             (args (map (lambda (_) ((pick values-of))) (iota (random-count (cdr entry))))))
        (note "~a ~a" (car entry) (map show args))
        (setitimer ITIMER_REAL 0 0 2 0)
        (catch 'slow (lambda () (call-quietly (cdr entry) args)) (lambda _ #f))
        (setitimer ITIMER_REAL 0 0 0 0)))
    (note "finished"))
  (lambda _ (primitive-_exit 3)))
(primitive-_exit 0)
