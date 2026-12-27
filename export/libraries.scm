;; Loads every module of the library, so that the bootstrap image holds
;; them compiled (tools/bootstrap.sh; rvm/src/interp/image.rs, kind
;; `mod`): a first (use-modules (web server)) loads and does not compile.
;; The compiler is here too, not only what the exporter's own run loads:
;; its passes load some modules when a program first needs them (a `case'
;; on many symbols loads (language cps guile-vm)).
;; Not here: the languages Guile compiles besides Scheme, scripts, and
;; files that are parts of a module.
(use-modules (ice-9 ftw) (srfi srfi-1))
(define (modules-under dir name)
  (append-map
   (lambda (entry)
     (let ((path (string-append dir "/" entry)))
       (cond ((eq? 'directory (stat:type (stat path)))
              (if (member entry '("brainfuck" "ecmascript" "elisp" "scripts" "upstream"))
                  '()
                  (modules-under path (cons (string->symbol entry) name))))
             ((string-suffix? ".scm" entry)
              (list (reverse (cons (string->symbol (string-drop-right entry 4)) name))))
             (else '()))))
   (scandir dir (lambda (entry) (not (string-prefix? "." entry))))))
(define root (dirname (dirname (current-filename))))
;; The command line, which `tera -c' and the REPL run.
((@@ (guile) %compile-file) (string-append root "/runtime/shell.scm") "guile-user")
(for-each
 (lambda (module)
   ;; A part of a module does not load by itself.
   (false-if-exception (resolve-interface module)))
 (append-map (lambda (dir) (modules-under dir '()))
             (list (%library-dir)
                   (string-append root "/runtime/lib"))))
(force-output)
(primitive-_exit 0)
