;;; Stand-in for Guile's test-suite/guile-test driver module: the test
;;; files import (test-suite guile-test) only for these two procedures.
(define-module (test-suite guile-test)
  #:export (data-file-name test-file-name))

(define tmp-dir (or (getenv "GT_TMP") "/tmp"))
(define test-suite (or (getenv "GT_SUITE") "."))

(define (data-file-name filename) (in-vicinity tmp-dir filename))
(define (test-file-name test) (in-vicinity test-suite test))
