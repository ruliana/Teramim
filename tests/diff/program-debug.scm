;; What the debug tools say about library procedures that did not run yet
;; (their code is read from the cache when first needed), and about one
;; that is C in Guile and in the kernel here: no source.
(use-modules (system vm program) (system vm debug) (srfi srfi-1))
(for-each
 (lambda (p)
   (write (list (program-arguments-alist p) (pair? (program-sources p)))) (newline)
   (write (list (procedure-name p) (and=> (find-program-debug-info (program-code p)) program-debug-info-name))) (newline))
 (list delete-duplicates reduce make-parameter))
(write (program-sources string-count)) (newline)
