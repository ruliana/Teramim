;;; (fibers conditions): a condition is a flag that goes from unset to
;;; set once; waiters continue when it is set. Interface of the Fibers
;;; library.

(define-module (fibers conditions)
  #:use-module (fibers internal)
  #:use-module (fibers operations)
  #:use-module (ice-9 threads)
  #:use-module (ice-9 atomic)
  #:use-module (srfi srfi-9)
  #:export (make-condition
            condition?
            signal-condition!
            wait-operation
            wait))

(define-record-type <condition>
  (%make-condition mutex signalled? waiters)
  condition?
  (mutex condition-mutex)
  (signalled? condition-signalled? set-condition-signalled!)
  (waiters condition-waiters set-condition-waiters!))   ; list of (flag . resume)

(define (make-condition)
  "A fresh condition, not signalled."
  (%make-condition (make-mutex) #f '()))

(define (resume-if-waiting! flag resume)
  (let loop ()
    (case (atomic-box-compare-and-swap! flag 'W 'S)
      ((W) (resume values))
      ((S) #f)
      (else (loop)))))

(define (signal-condition! condition)
  "Set CONDITION and wake its waiters. #f if it was already set."
  (lock-mutex (condition-mutex condition))
  (if (condition-signalled? condition)
      (begin (unlock-mutex (condition-mutex condition)) #f)
      (let ((waiters (condition-waiters condition)))
        (set-condition-signalled! condition #t)
        (set-condition-waiters! condition '())
        (unlock-mutex (condition-mutex condition))
        (for-each (lambda (w) (resume-if-waiting! (car w) (cdr w))) (reverse waiters))
        #t)))

(define (wait-operation condition)
  "An operation that completes once CONDITION is signalled."
  (define (try)
    (and (condition-signalled? condition) values))
  (define (block flag sched resume)
    (lock-mutex (condition-mutex condition))
    (if (condition-signalled? condition)
        (begin
          (unlock-mutex (condition-mutex condition))
          (resume-if-waiting! flag resume))
        (begin
          (set-condition-waiters! condition (cons (cons flag resume) (condition-waiters condition)))
          (unlock-mutex (condition-mutex condition)))))
  (make-base-operation #f try block))

(define (wait condition)
  "Wait until CONDITION is signalled."
  (perform-operation (wait-operation condition)))
