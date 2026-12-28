;; Fibers: cooperative, event-driven user-space threads.

;;;; Copyright (C) 2016 Free Software Foundation, Inc.
;;;;
;;;; This library is free software; you can redistribute it and/or
;;;; modify it under the terms of the GNU Lesser General Public
;;;; License as published by the Free Software Foundation; either
;;;; version 3 of the License, or (at your option) any later version.
;;;;
;;;; This library is distributed in the hope that it will be useful,
;;;; but WITHOUT ANY WARRANTY; without even the implied warranty of
;;;; MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU
;;;; Lesser General Public License for more details.
;;;;
;;;; You should have received a copy of the GNU Lesser General Public License
;;;; along with this program.  If not, see <http://www.gnu.org/licenses/>.
;;;;

;;; Teramim: the periodic interrupt is a tick of the runtime
;;; (rvm/src/runtime/asyncs.rs, `%tick-start!'): one thread for the
;;; process marks the scheduler threads that used their period of
;;; processor time. The Fibers library starts a Scheme thread per
;;; scheduler here, or uses SIGPROF.

(define-module (fibers interrupts)
  #:export (with-interrupts))

(define (with-interrupts hz pred interrupt thunk)
  "Call @var{thunk}; while it runs, about @var{hz} times per second of
the calling thread's processor time, call @var{interrupt} on that thread
if @var{pred} returns true."
  (if (zero? hz)
      (thunk)
      (let ((id #f))
        (dynamic-wind
          (lambda ()
            (set! id (%tick-start! (inexact->exact (round (/ 1e9 hz)))
                                   (lambda ()
                                     ;; Not while the fiber has a mutex:
                                     ;; another thread, which may steal
                                     ;; it, could not unlock it.
                                     (when (and (pred) (not (%fiber-holds-mutex?)))
                                       (interrupt))))))
          thunk
          (lambda ()
            (%tick-stop! id))))))
