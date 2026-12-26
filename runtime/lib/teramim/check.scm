;;; check.scm -- what is wrong in the text of a file, found without
;;; running it: read errors, syntax errors and the compiler's warnings.
;;;
;;; The text compiles in a module of its own, with the imports of the
;;; file, so a check changes nothing in the program.  Only its macros
;;; run.  The module stays until the next check of the file: it tells
;;; what names the file can use when the file is not loaded.
(define-module (teramim check)
  #:use-module (srfi srfi-1)
  #:use-module (ice-9 match)
  #:use-module (ice-9 regex)
  #:use-module (ice-9 threads)
  #:use-module (system base compile)
  #:use-module (system base message)
  #:use-module ((teramim definitions) #:select (text-forms form-datum form-syntax))
  #:export (check-text problems checked-module))

;; Warnings that an unfinished text gets for no fault of its own are not
;; here (unused variables).
(define warnings
  '(unbound-variable macro-use-before-definition arity-mismatch duplicate-case-datum
    bad-case-datum format shadowed-toplevel use-before-definition non-idempotent-definition))

(define lock (make-mutex))
(define modules '())                    ; path -> module

(define (checked-module path) (assoc-ref modules path))

;; The module of the text: like the one it defines, under another name.
(define (fresh-module! path datums)
  (define name (list 'teramim-check (string->symbol path)))
  (define parent (resolve-module '(teramim-check) #f #:ensure #t))
  (hashq-remove! (module-submodules parent) (cadr name))
  (let ((module (match datums
                  ((('define-module _ . options) . _)
                   (save-module-excursion
                    (lambda ()
                      (primitive-eval `(define-module ,name ,@options))
                      (current-module))))
                  (_ (let ((m (resolve-module name #f #:ensure #t)))
                       (beautify-user-module! m)
                       m)))))
    (set! modules (assoc-set! modules path module))
    module))

;; A module of the same project is found from where the file is, as if
;; the program had been started with the right -L.
(define (add-load-path! path datums)
  (match datums
    ((('define-module (names ...) . _) . _)
     (let ((tail (string-append "/" (string-join (map symbol->string names) "/") ".scm")))
       (when (string-suffix? tail path)
         (let ((dir (string-drop-right path (string-length tail))))
           (unless (or (member dir %load-path) (string-null? dir))
             (set! %load-path (append %load-path (list dir))))))))
    (_ #f)))

;; A problem: #(SEVERITY MESSAGE LINE COLUMN), from 0 in Guile's columns;
;; LINE is #f when the place is not known.
(define (error-problem path text key args)
  (let* ((summary #f)
         (report (call-with-output-string
                   (lambda (port)
                     (set! summary (%rvm-report-error port key args #f (list (cons path text)))))))
         (hints (filter (lambda (l) (string-prefix? "likely cause: " l)) (string-split report #\newline)))
         (place (match summary
                  ((_ (? string? place)) (string-match ":([0-9]+):([0-9]+)" place))
                  (_ #f)))
         (number (lambda (n) (and place (- (string->number (match:substring place n)) 1)))))
    (vector "error"
            (string-join (cons (match summary ((title . _) title) (_ (string-trim-both report))) hints) "\n")
            (number 1) (number 2))))

(define (check-text text path)
  "The problems of TEXT, which is or will be in the file PATH."
  (define found '())
  (define (note! emit type location . args)
    ;; (With a place, the message would show the line of the file on disk.)
    (define (no-place x) (match x (#((? string?) _ _) #f) (_ x)))
    (let ((message (call-with-output-string
                     (lambda (port)
                       (parameterize ((current-warning-port port) (current-diagnostic-flags '()))
                         (apply emit type #f (map no-place args)))))))
      (set! found
            (cons (vector "warning"
                          (match (string-match "warning: (.*) \\[[^]]*\\]" message)
                            (#f (string-trim-both message))
                            (m (match:substring m 1)))
                          (match location (#(_ line _) line) (_ #f))
                          (match location (#(_ _ column) column) (_ #f)))
                  found))))
  (define (broken! key args)
    ;; Some syntax errors have no place: with the file, the report looks
    ;; for the form there (as export.scm does).
    (define located
      (match (cons key args)
        (('syntax-error who message #f . rest) `(,who ,message ((filename . ,path)) . ,rest))
        (_ args)))
    (set! found (cons (error-problem path text key located) found)))
  (define (compile-forms forms module)
    (unless (null? forms)
      (parameterize ((current-warning-context note!))
        (compile `(begin ,@(map form-syntax forms))
                 #:from 'scheme #:to 'cps #:env module
                 #:opts `(#:warnings ,warnings)))))
  ;; A syntax error ends the compilation: the forms that have one are left
  ;; out, and what they define is only a name.
  (define (without-broken forms module)
    (filter-map
     (lambda (form)
       (catch 'syntax-error
         (lambda ()
           (compile (form-syntax form) #:from 'scheme #:to 'tree-il #:env module #:opts '(#:warnings ()))
           form)
         (lambda (key . args)
           (broken! key args)
           (match (form-datum form)
             (((or 'define 'define*) (or (? symbol? name) ((? symbol? name) . _)) . _)
              (module-define! module name #f))
             (_ #f))
           #f)))
     forms))
  (with-mutex lock
    (catch #t
      (lambda ()
        (let* ((forms (text-forms text path))
               (datums (map form-datum forms)))
          (add-load-path! path datums)
          (let ((module (fresh-module! path datums))
                (rest (match datums
                        ((('define-module . _) . _) (cdr forms))
                        (_ forms))))
            (catch 'syntax-error
              (lambda () (compile-forms rest module))
              (lambda _
                (set! found '())
                (compile-forms (without-broken rest module) module))))))
      (lambda (key . args) (broken! key args))))
  (sort (reverse found)
        (lambda (a b)
          (< (or (vector-ref a 2) 0) (or (vector-ref b 2) 0)))))

(define (problems text path)
  "The problems of TEXT as alists, for the clients of a REPL and for `tera
check': lines and columns from 1, in Guile's columns."
  (map (match-lambda
         (#(severity text line column)
          `(("severity" . ,severity)
            ("message" . ,text)
            ,@(if line `(("line" . ,(+ line 1)) ("column" . ,(+ column 1))) '()))))
       (check-text text path)))
