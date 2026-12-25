;;; Error handling in the REPL
;;;
;;; Guile 3.0.12's module (module/system/repl/error-handling.scm), with
;;; two changes for Teramim: an error that opens a new prompt prints as
;;; Teramim's error report (runtime/lib/teramim/errors.scm), and the
;;; frame selected there is the one that failed.

;; Copyright (C) 2001, 2009, 2010, 2011, 2012, 2013, 2014 Free Software Foundation, Inc.

;; This library is free software; you can redistribute it and/or
;; modify it under the terms of the GNU Lesser General Public
;; License as published by the Free Software Foundation; either
;; version 3 of the License, or (at your option) any later version.
;; 
;; This library is distributed in the hope that it will be useful,
;; but WITHOUT ANY WARRANTY; without even the implied warranty of
;; MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU
;; Lesser General Public License for more details.
;; 
;; You should have received a copy of the GNU Lesser General Public
;; License along with this library; if not, write to the Free Software
;; Foundation, Inc., 51 Franklin Street, Fifth Floor, Boston, MA
;; 02110-1301 USA

;;; Code:

(define-module (system repl error-handling)
  #:use-module (system vm trap-state)
  #:use-module (system repl debug)
  #:use-module (ice-9 format)
  #:use-module ((teramim repl) #:select (sources repl-error open-error! close-error!
                                      error-index error-restart current-error
                                      current-client))
  #:export (call-with-error-handling
            print-error-report
            error-stack
            with-error-handling))




;;;
;;; Error handling via repl debugging
;;;

(define (print-error-report port key args stack)
  (%rvm-report-error port key args stack (sources)))

;; The stack of the error being raised.
(define (error-stack)
  (let ((tag (and (pair? (fluid-ref %stacks))
                  (cdr (fluid-ref %stacks)))))
    (make-stack
     (stack-ref (make-stack #t) 0)
     ;; Cut the frames of the raise itself, so that the first one is
     ;; where the error is.
     raise-exception
     ;; Narrow the end of the stack to the most recent start-stack.
     tag
     ;; And one more frame, because %start-stack invoking the
     ;; start-stack thunk has its own frame too.
     0 (and tag 1))))

;; The frames of a program that recursed without end are millions, and a
;; server that prints them all answers nobody meanwhile.
(define (print-both-ends frames)
  (let ((between (- (vector-length frames) 100)))
    (if (<= between 0)
        (print-frames frames)
        (begin
          (print-frames frames #:count -50)
          (format #t "... ~a frames ...~%" between)
          (print-frames frames #:count 50)))))

(define (error-string stack key args)
  (call-with-output-string
   (lambda (port)
     (let ((frame (and (< 0 (vector-length stack)) (vector-ref stack 0))))
       (print-exception port frame key args)))))
                  
(define* (call-with-error-handling thunk #:key
                                   (on-error 'debug) (post-error 'catch)
                                   (pass-keys '(quit)) (trap-handler 'debug)
                                   (report-keys '(stack-overflow out-of-memory)))
  (let ((in (current-input-port))
        (out (current-output-port))
        (err (current-error-port)))
    (define (with-saved-ports thunk)
      (with-input-from-port in
        (lambda ()
          (with-output-to-port out
            (lambda ()
              (with-error-to-port err
                thunk))))))

    (define (debug-trap-handler frame trap-idx trap-name)
      (let* ((tag (and (pair? (fluid-ref %stacks))
                       (cdr (fluid-ref %stacks))))
             (stack (narrow-stack->vector
                     (make-stack frame)
                     ;; Take the stack from the given frame, cutting 0
                     ;; frames.
                     0
                     ;; Narrow the end of the stack to the most recent
                     ;; start-stack.
                     tag
                     ;; And one more frame, because %start-stack
                     ;; invoking the start-stack thunk has its own frame
                     ;; too.
                     0 (and tag 1)))
             (error-msg (if trap-idx
                            (format #f "Trap ~d: ~a" trap-idx trap-name)
                            trap-name))
             (debug (make-debug stack 0 error-msg)))
        (with-saved-ports
         (lambda ()
           (if trap-idx
               (begin
                 (format #t "~a~%" error-msg)
                 (format #t "Entering a new prompt.  ")
                 (format #t "Type `,bt' for a backtrace or `,q' to continue.\n")))
           ((@ (system repl repl) start-repl) #:debug debug)))))

    (define (null-trap-handler frame trap-idx trap-name)
      #t)

    (define le-trap-handler
      (case trap-handler
        ((debug) debug-trap-handler)
        ((pass) null-trap-handler)
        ((disabled) #f)
        (else (error "Unknown trap-handler strategy" trap-handler))))

    (define (report-error key args)
      (with-saved-ports
       (lambda ()
         (run-hook before-error-hook)
         (print-exception err #f key args)
         (run-hook after-error-hook)
         (force-output err))))

    ;; Teramim: how the program goes on, once `,retry' or `,return' said it.
    (define restart #f)

    (define (run thunk)
      (call-with-values (lambda () (run-once thunk))
        (lambda vals
          (cond (restart => (lambda (thunk) (set! restart #f) (run thunk)))
                (else (apply values vals))))))

    (define (run-once thunk)
    (catch #t
      (lambda () 
        (with-default-trap-handler le-trap-handler
          (lambda () (%start-stack #t thunk))))

      (case post-error
        ((report)
         (lambda (key . args)
           (if (memq key pass-keys)
               (apply throw key args)
               (begin
                 (report-error key args)
                 (if #f #f)))))
        ((catch)
         (lambda (key . args)
           (when (memq key pass-keys)
             (apply throw key args))
           (when (memq key report-keys)
             (report-error key args))
           (if #f #f)))
        (else
         (if (procedure? post-error)
             (lambda (k . args)
               (apply (if (memq k pass-keys) throw post-error) k args))
             (error "Unknown post-error strategy" post-error))))

      (case on-error
        ((debug)
         (lambda (key . args)
           (call-with-blocked-asyncs     ; the new prompt lets them in
            (lambda ()
              (if (not (memq key pass-keys))
                  (let* ((stack (error-stack))
                         (frames (if stack (stack->vector stack) #()))
                         ;; Other clients of this REPL can look at it too.
                         (open (repl-error (current-client) key args stack))
                         (debug (make-debug frames (error-index open)
                                            (error-string frames key args))))
                    (open-error! open)
                    (with-saved-ports
                     (lambda ()
                       (print-error-report out key args stack)
                       (format #t "~%Entering a new prompt.  ")
                       (format #t "Type `,bt' for a backtrace or `,q' to continue.\n")
                       (parameterize ((current-error open))
                         ((@ (system repl repl) start-repl) #:debug debug))))
                    (close-error! open)
                    (set! restart (error-restart open))))))))
        ((report)
         (lambda (key . args)
           (unless (memq key pass-keys)
             (report-error key args))
           (if #f #f)))
        ((backtrace)
         (lambda (key . args)
           (if (not (memq key pass-keys))
               (let* ((tag (and (pair? (fluid-ref %stacks))
                                (cdr (fluid-ref %stacks))))
                      (frames (narrow-stack->vector
                               (make-stack #t)
                               ;; Narrow as above, for the debugging case.
                               3 tag 0 (and tag 1))))
                 (with-saved-ports (lambda () (print-both-ends frames)))
                 (report-error key args)
                 (if #f #f)))))
        ((pass)
         (lambda (key . args)
           ;; fall through to rethrow
           #t))
        (else
         (if (procedure? on-error)
             (lambda (k . args)
               (apply (if (memq k pass-keys) throw on-error) k args))
             (error "Unknown on-error strategy" on-error))))))

    (run thunk)))

(define-syntax-rule (with-error-handling form)
  (call-with-error-handling (lambda () form)))
