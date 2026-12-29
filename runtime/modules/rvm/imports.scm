;;; (rvm imports) -- which modules a file names, found by reading it: for
;;; the exporter, which compiles them ahead of the file (export.scm), and
;;; for `tera bundle', which packs them with it ((teramim bundle)).

(define-module (rvm imports)
  #:use-module (ice-9 match)
  #:use-module (srfi srfi-1)
  #:export (file-imports file-autoloads file-families file-lists))

;; The module names FORM imports.
(define (form-imports form)
  (define (spec-name spec)              ; NAME or (NAME #:select ...)
    (match spec
      (((? pair? name) . _) name)
      (_ spec)))
  (define (import-set-name set)         ; R6RS and R7RS
    (match set
      (((or 'only 'except 'prefix 'rename 'library) (? pair? set) . _)
       (import-set-name set))
      (((or 'for) set . _) (import-set-name set))
      (('srfi (or (? integer? n) (? srfi-keyword? (= srfi-number n))) . _)
       `(srfi ,(symbol-append 'srfi- (string->symbol (number->string n)))))
      ((? list?) (filter symbol? set))  ; (no version)
      (_ #f)))
  (define (srfi-keyword? x)             ; (srfi :1), read as a symbol
    (and (symbol? x) (srfi-number x)))
  (define (srfi-number x)
    (let ((s (symbol->string x)))
      (and (string-prefix? ":" s) (string->number (substring s 1)))))
  (define (module-imports args)
    (match args
      ((#:use-module spec . rest) (cons (spec-name spec) (module-imports rest)))
      ((_ . rest) (module-imports rest))
      (_ '())))
  (match form
    ((? (negate list?)) '())
    (('define-module _ . args) (module-imports args))
    (('use-modules . specs) (map spec-name specs))
    (('import . sets) (map import-set-name sets))
    (((or 'library 'define-library) _ . declarations)
     (append-map form-imports declarations))
    (_ '())))

;; The lists that FORM quotes, and the modules it names with `@' or
;; imports further down.
(define (form-mentions form)
  (define (data x)
    (cond ((module-name? x) (list x))
          ((list? x) (append-map data x))
          ((pair? x) (append (data (car x)) (data (cdr x))))
          (else '())))
  (let walk ((form form))
    (match form
      (((or 'quote 'quasiquote) x) (data x))
      (((or '@ '@@) name _) (list name))
      ((? list?) (append (form-imports form) (append-map walk form)))
      (_ '()))))

(define (module-name? x)
  (and (pair? x) (list? x) (and-map symbol? x)))

;; The names of the modules FILE imports, and of those it mentions.
(define (file-imports file)
  (define (names l) (delete-duplicates (filter module-name? l)))
  (let lp ((forms (readable-forms file)) (imports '()) (mentions '()))
    (match forms
      (() (values (names imports) (names mentions)))
      ((form . rest)
       (lp rest
           (append imports (form-imports form))
           (append (form-mentions form) mentions))))))

;; The forms of FILE up to one that cannot be read.
(define (readable-forms file)
  (define forms '())
  (false-if-exception
   (call-with-input-file file
     (lambda (port)
       (set-port-encoding! port (or (file-encoding port) "UTF-8"))
       (let lp ()
         (let ((form (read port)))
           (unless (eof-object? form)
             (set! forms (cons form forms))
             (lp)))))))
  (reverse forms))

;; The names of the modules FILE imports when one of their names is used.
(define (file-autoloads file)
  (append-map
   (match-lambda
     (('define-module _ . args)
      (let lp ((args args))
        (match args
          ((#:autoload (? module-name? name) . rest) (cons name (lp rest)))
          ((_ . rest) (lp rest))
          (_ '()))))
     (('autoload (? module-name? name) . _) (list name))
     (_ '()))
   (readable-forms file)))

;; The families of modules that FILE picks one from while it runs, as
;; `(web server ,name) does: each the names in front, (web server).
(define (file-families file)
  (define (families x)
    (match x
      ((? (lambda (x) (and (pair? x) (list? x) (pair? (cdr x))
                           (every symbol? (drop-right x 1))
                           (match (last x) (('unquote _) #t) (_ #f)))))
       (list (drop-right x 1)))
      ((a . b) (append (families a) (families b)))
      (_ '())))
  (let walk ((form (readable-forms file)))
    (match form
      (('quasiquote x) (families x))
      ((a . b) (append (walk a) (walk b)))
      (_ '()))))

;; Every list of two symbols or more in FILE, once: a macro of the file may
;; import what it is given, as `(lazy compile (system base compile))'.
(define (file-lists file)
  (define found (make-hash-table))
  (let walk ((form (readable-forms file)))
    (when (pair? form)
      (if (and (module-name? form) (pair? (cdr form)))
          (hash-set! found form #t)
          (begin (walk (car form)) (walk (cdr form))))))
  (hash-map->list (lambda (form _) form) found))
