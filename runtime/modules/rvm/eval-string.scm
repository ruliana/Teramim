;;; eval-string.scm -- `eval-string #:compile? #t' on rvm.  Loaded when
;;; (ice-9 eval-string) is (kernel.scm, %after-load).
(define-module (rvm eval-string)
  #:use-module (system base language)
  #:use-module (system base compile)
  #:use-module (rvm compile))

;; Guile compiles the text to bytecode and loads it with
;; `load-thunk-from-memory'; rvm compiles the forms, read one at a time,
;; as one unit to a value through its own backend.
(let* ((m (resolve-module '(ice-9 eval-string)))
       (guile-eval-string (module-ref m 'eval-string)))
  (define* (eval-string str #:key (module (current-module)) (file #f)
                        (line #f) (column #f) (lang (current-language))
                        (compile? #f))
    (let ((lang (if (language? lang) lang (lookup-language lang))))
      (if (or compile? (not (language-evaluator lang)))
          (call-with-input-string
           str
           (lambda (port)
             (save-module-excursion
              (lambda ()
                (when module (set-current-module module))
                (when file (set-port-filename! port file))
                (when line (set-port-line! port line))
                (when column (set-port-column! port column))
                (let lp ((exps '()))
                  (let ((x ((language-reader lang) port (current-module))))
                    (cond
                     ((not (eof-object? x)) (lp (cons x exps)))
                     ((null? exps) *unspecified*)
                     (else
                      ((compile-thunk (if (null? (cdr exps))
                                          (car exps)
                                          `(begin ,@(reverse exps)))
                                      #:from lang
                                      #:env (current-module)))))))))))
          (guile-eval-string str #:module module #:file file #:line line
                             #:column column #:lang lang))))
  (module-set! m 'eval-string eval-string))
