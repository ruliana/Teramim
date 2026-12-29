;;; tools.scm -- `tera check', `tera test' and `tera doc': one question
;;; about files or a name, with no REPL running (rvm/src/main.rs starts
;;; them, and `tera bundle', which is in bundle.scm).  Exit status: 0; 1 for an error or a failed test; 2 when the
;;; command cannot run.
(define-module (teramim tools)
  #:use-module (srfi srfi-1)
  #:use-module (ice-9 exceptions)
  #:use-module (ice-9 format)
  #:use-module (ice-9 match)
  #:use-module (ice-9 textual-ports)
  #:use-module ((teramim nrepl-client)
                #:select (print-json print-problems problems-status print-doc))
  #:export (main))

(define usage
  "usage: tera check [-L DIR] [--json] FILE...   what is wrong in files, without running them
       tera test [-L DIR] FILE...            run SRFI 64 tests; print the failures
       tera doc [-L DIR] [--json] NAME       what a name is, and where to import it from
Exit status: 0; 1 for an error or a failed test; 2 when the command cannot run.
")

(define (fail text . args)
  (apply format (current-error-port) (string-append "tera: " text "~%") args)
  (exit 2))

(define (existing file)
  (when (or (not (file-exists? file)) (file-is-directory? file))
    (fail "no such file: ~a" file))
  file)

;;; tera check

(define (check files json?)
  (define problems (@ (teramim check) problems))
  (define all
    (map (lambda (file)
           (cons file
                 (problems (call-with-input-file file get-string-all #:guess-encoding #t)
                           (canonicalize-path file))))
         files))
  (if json?
      (print-json
       `(("problems"
          . ,(list->vector
              (append-map (match-lambda
                            ((file . l) (map (lambda (p) (acons "file" file p)) l)))
                          all)))))
      (for-each (match-lambda ((file . l) (print-problems file l))) all))
  (problems-status (append-map cdr all)))

;;; tera test

(define-syntax-rule (srfi-64 name) (@ (srfi srfi-64) name))

;; The first line of the error report.
(define (error-title e)
  (let* ((summary #f)
         (text (call-with-output-string
                 (lambda (port)
                   (set! summary
                         (%rvm-report-error port (exception-kind e) (exception-args e) #f '()))))))
    (match summary
      ((title . _) title)
      (_ (string-trim-both text)))))

;; Every runner that the file makes counts into one tally.
(define (counting-runner count! file)
  (define runner ((srfi-64 test-runner-null)))
  (define (result name) ((srfi-64 test-result-ref) runner name))
  (define (show label name text)
    (when (assq name ((srfi-64 test-result-alist) runner))
      (format #t "  ~a ~a~%" label (text (result name)))))
  (define (failed! title)
    (format #t "FAIL ~a~%" (string-join (append ((srfi-64 test-runner-group-path) runner)
                                        (list title))
                                        " > ")))
  ((srfi-64 test-runner-on-test-end!)
   runner
   (lambda (_)
     (let ((kind ((srfi-64 test-result-kind) runner)))
       (count! kind)
       (when (memq kind '(fail xpass))
         (failed! (format #f "~a  (~a:~a)~a"
                          (match ((srfi-64 test-runner-test-name) runner)
                            ("" "a test without a name")
                            (name name))
                          (or (result 'source-file) file) (or (result 'source-line) "?")
                          (if (eq? kind 'xpass) ": passed, but should fail" "")))
         (show "test:    " 'source-form object->string)
         (show "expected:" 'expected-value object->string)
         (show "expected error:" 'expected-error object->string)
         (show "got:     " 'actual-value object->string)
         (show "error:   " 'actual-error error-title)))))
  ((srfi-64 test-runner-on-bad-count!)
   runner
   (lambda (_ actual expected)
     (count! 'fail)
     (failed! (format #f "ran ~a tests, not the ~a that `test-begin' names" actual expected))))
  ((srfi-64 test-runner-on-bad-end-name!)
   runner
   (lambda (_ begin end)
     (count! 'fail)
     (failed! (format #f "`test-end' names ~s, `test-begin' ~s" end begin))))
  runner)

(define (test-file file)
  (define counts '())
  (define (count! kind) (set! counts (assq-set! counts kind (1+ (counted kind)))))
  (define (counted . kinds) (apply + (map (lambda (k) (or (assq-ref counts k) 0)) kinds)))
  (define status
    (parameterize (((srfi-64 test-runner-factory) (lambda () (counting-runner count! file)))
                   ((srfi-64 test-runner-current) #f))
      (catch #t
        (lambda ()
          (set-program-arguments (list file))
          (save-module-excursion
           (lambda ()
             (set-current-module (resolve-module '(guile-user)))
             (load (canonicalize-path file))))
          0)
        (lambda (key . args)
          (match (cons key args)
            (('quit) 0)
            (('quit #t) 0)
            (('quit (? exact-integer? n)) n)
            (_ 1)))
        (lambda (key . args)
          (unless (eq? key 'quit)
            (%rvm-print-error (current-error-port) key args))))))
  (define ran (apply + (map cdr counts)))
  (define failed (counted 'fail 'xpass))
  (format #t "~a: ~a passed, ~a failed~a~a~%" file (counted 'pass 'xfail) failed
          (match (counted 'skip) (0 "") (n (format #f ", ~a skipped" n)))
          (cond ((and (= ran 0) (= status 0)) ": no SRFI 64 test ran")
                ((and (= failed 0) (not (= status 0))) (format #f ", but it ended with status ~a" status))
                (else "")))
  (if (and (= status 0) (= failed 0) (> ran 0)) 0 1))

;; Each of several files runs in a process of its own.
(define (test files path)
  (define tera (car (command-line)))
  (match files
    ((file) (test-file file))
    (_
     (let ((bad (filter (lambda (file)
                          (force-output)
                          (not (eqv? 0 (status:exit-val
                                        (apply system* tera "test"
                                               (append (append-map (lambda (d) (list "-L" d)) path)
                                                       (list file)))))))
                        files)))
       (format #t "~a of ~a files failed~a~%" (length bad) (length files)
               (if (null? bad) "" (string-append ": " (string-join bad ", "))))
       (if (null? bad) 0 1)))))

;;; tera doc

(define (doc name json?)
  (define module (resolve-module '(guile-user)))
  (define info ((@ (teramim nrepl) lookup) name module))
  (define similar (if (null? info) ((@ (teramim nrepl) names-like) name module) '()))
  (cond (json?
         (print-json `(("info" . ,info) ("similar" . ,(list->vector similar))))
         (if (null? info) 2 0))
        (else (print-doc name info similar))))

(define (main args)
  (setlocale LC_ALL "")
  (when (equal? (cadr args) "bundle")
    (exit ((@ (teramim bundle) bundle) (cddr args))))
  (let lp ((args (cddr args)) (words '()) (path '()) (json? #f))
    (match args
      (("-L" dir . rest) (lp rest words (cons dir path) json?))
      (("--json" . rest) (lp rest words path #t))
      (((or "-h" "--help") . _) (display usage) (exit 0))
      (((? (lambda (a) (and (string-prefix? "-" a) (> (string-length a) 1))) option) . _)
       (fail "unknown option: ~a~%~a" option usage))
      ((word . rest) (lp rest (cons word words) path json?))
      (()
       (set! %load-path (append (reverse path) %load-path))
       (let ((words (reverse words)))
         (exit
          (match (cons (cadr (command-line)) words)
            ((_) (fail "nothing to do~%~a" usage))
            (("check" . files) (check (map existing files) json?))
            (("test" . files) (test (map existing files) (reverse path)))
            (("doc" name) (doc name json?))
            (_ (fail "one name at a time~%~a" usage)))))))))
