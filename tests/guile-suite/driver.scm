;;; Run one file of Guile's test-suite and print every result, as
;;; `check-guile` does with the full reporter.
;;; Usage: (guile|rvm) driver.scm TESTS-DIR NAME.test
(use-modules (test-suite lib) (test-suite guile-test))

(define dir (cadr (command-line)))
(define name (caddr (command-line)))

;; Line by line: a test that forks (posix.test's stress test forks 20,000
;; times since 3.0.12) would otherwise have every child write the
;; results still in the buffer again when it exits.
(setvbuf (current-output-port) 'line)
;; The Guile source tree the tests look at (ftw.test lists it): the
;; unpacked release, for Guile and Teramim alike, not the directory the
;; reference Guile was built in.
(let ((top (getenv "GT_SRCDIR")))
  (set-cdr! (assq 'top_srcdir %guile-build-info) top)
  (set-cdr! (assq 'srcdir %guile-build-info) (string-append top "/libguile")))
(register-reporter full-reporter)
(when (defined? 'setlocale)
  (setlocale LC_ALL "C"))
(with-test-prefix name
  (load (string-append dir "/" name)))
(exit 0)
