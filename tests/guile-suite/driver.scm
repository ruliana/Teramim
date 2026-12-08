;;; Run one file of Guile's test-suite and print every result, as
;;; `check-guile` does with the full reporter.
;;; Usage: (guile|rvm) driver.scm TESTS-DIR NAME.test
(use-modules (test-suite lib) (test-suite guile-test))

(define dir (cadr (command-line)))
(define name (caddr (command-line)))

(register-reporter full-reporter)
(when (defined? 'setlocale)
  (setlocale LC_ALL "C"))
(with-test-prefix name
  (load (string-append dir "/" name)))
(exit 0)
