;;; cvars.scm -- the variables libguile defines in C (errno and signal
;;; numbers, POSIX and socket constants, ...).  The names are those of
;;; Guile 3.0.9 on Linux; the ones the machine's headers define
;;; come from the Rust side (rvm/build.rs, src/runtime/posix.rs).  The few
;;; written out here are the same everywhere or not C constants.  Loaded after kernel.scm.
(define IN6ADDR_ANY (quote 0))
(define IN6ADDR_LOOPBACK (quote 1))
(define NSIG (quote 65))
(define O_IGNORE_CTTY (quote 0))
(define O_NOLINK (quote 0))
(define O_NOTRANS (quote 0))
(define SIGCLD (quote 17))
(define SIGRTMAX (quote 64))
(define SIGRTMIN (quote 34))
(define WAIT_ANY (quote -1))
(define WAIT_MYPGRP (quote 0))
(define has-shown-backtrace-hint? (quote #f))
(define regexp/basic (quote 0))
(define regexp/extended (quote 1))
(define regexp/icase (quote 2))
(define regexp/newline (quote 4))
(define regexp/notbol (quote 1))
(define regexp/noteol (quote 2))
(define signal-handlers (quote #(#f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f #f)))
