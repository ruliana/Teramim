;; Fibers: cooperative, event-driven user-space threads.

;;;; Copyright (C) 2016-2023 Free Software Foundation, Inc.
;;;; Copyright (C) 2022, 2023 Maxime Devos <maximedevos@telenet.be>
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

(define-module (fibers scheduler)
  #:use-module (srfi srfi-9)
  #:use-module (srfi srfi-9 gnu)
  #:use-module (fibers events-impl)
  #:use-module (fibers stack)
  #:use-module (fibers timer-wheel)
  #:use-module (ice-9 atomic)
  #:use-module (ice-9 control)
  #:use-module (ice-9 match)
  #:use-module (ice-9 fdes-finalizers)
  #:use-module ((ice-9 threads) #:select (current-thread))
  #:export (;; Low-level interface: schedulers and tasks.
            make-scheduler
            (current-scheduler/public . current-scheduler)
            scheduler-runcount
            (scheduler-kernel-thread/public . scheduler-kernel-thread)
            scheduler-remote-peers
            scheduler-work-pending?
            scheduler-group-idle?
            scheduler-timers
            choose-parallel-scheduler
            run-scheduler
            destroy-scheduler

            schedule-task
            schedule-task-when-fd-readable
            schedule-task-when-fd-writable
            schedule-task-at-time

            rewinding-for-scheduling?
            suspend-current-task
            yield-current-task
	    dynamic-wind*
            %nesting-test-1? %nesting-test-2?))

(define-record-type <scheduler>
  (%make-scheduler events-impl runcount-box prompt-tag
                   next-runqueue current-runqueue
                   fd-waiters timers kernel-thread
                   remote-peers choose-parallel-scheduler spare fd-waiting
                   turn-box)
  scheduler?
  (events-impl scheduler-events-impl)
  ;; atomic variable of uint32
  (runcount-box scheduler-runcount-box)
  (prompt-tag scheduler-prompt-tag)
  ;; atomic stack of tasks to run next turn (reverse order)
  (next-runqueue scheduler-next-runqueue)
  ;; atomic stack of tasks to run this turn
  (current-runqueue scheduler-current-runqueue)
  ;; fd -> (total-events (events . task) ...)
  (fd-waiters scheduler-fd-waiters)
  ;; timer wheel of expiry -> task
  (timers scheduler-timers)
  ;; atomic parameter of thread
  (kernel-thread scheduler-kernel-thread)
  ;; list of sched
  (remote-peers scheduler-remote-peers set-scheduler-remote-peers!)
  ;; () -> sched
  (choose-parallel-scheduler scheduler-choose-parallel-scheduler
                             set-scheduler-choose-parallel-scheduler!)
  ;; Teramim: an idle worker fiber of this scheduler's thread, or #f.
  (spare scheduler-spare set-scheduler-spare!)
  ;; Teramim: tasks waiting on an fd; at least the true count (a closed
  ;; fd drops its waiters without counting down).
  (fd-waiting scheduler-fd-waiting set-scheduler-fd-waiting!)
  ;; Teramim: atomic box of an integer, written only by this
  ;; scheduler's thread: odd while it has work in hand (a turn is
  ;; running, or a timer is pending), even when it waits with none.
  ;; Every change counts it up.  See scheduler-group-idle?.
  (turn-box scheduler-turn-box))

;; The key is to avoid printing remote-peers, as that would lead to
;; infinite recursion in old versions of Guile.   Instead of printing
;; remote-peers, print their addresses.  With the merging of the
;; wip-custom-ports branch in Guile, this circularity doesn't need to
;; be avoided anymore, but let's avoid the extreme verbosity that comes
;; with printing the many <timer-entry>.
(set-record-type-printer!
 <scheduler>
 (lambda (scheduler port)
   ;; When compiling, it is asked to use (ice-9 format) instead.  Don't
   ;; do that to avoid loading extra modules when a scheduler is never
   ;; printed.
   (format port "#<scheduler ~x (remote-peers: (~{~x~^ ~}))>"
	   (object-address scheduler)
	   (map object-address (scheduler-remote-peers scheduler)))))

(define (make-atomic-parameter init)
  (let ((box (make-atomic-box init)))
    (case-lambda
      (() (atomic-box-ref box))
      ((new)
       (if (eq? new init)
           (atomic-box-set! box new)
           (let ((prev (atomic-box-compare-and-swap! box init new)))
             (unless (eq? prev init)
               (error "owned by other thread" prev))))))))

(define (shuffle l)
  (map cdr (sort (map (lambda (x) (cons (random 1.0) x)) l)
                 (lambda (a b) (< (car a) (car b))))))

(define (make-selector items)
  (let ((items (list->vector (shuffle items))))
    (match (vector-length items)
      (0 (lambda () #f))
      (1 (let ((item (vector-ref items 0))) (lambda () item)))
      (n (let ((idx 0))
           (lambda ()
             (let ((item (vector-ref items idx)))
               (set! idx (let ((idx (1+ idx)))
                           (if (= idx (vector-length items)) 0 idx)))
               item)))))))

(define* (make-scheduler #:key parallelism
                         (prompt-tag (make-prompt-tag "fibers")))
  "Make a new scheduler in which to run fibers."
  (let ((events-impl (events-impl-create))
        (runcount-box (make-atomic-box 0))
        (next-runqueue (make-empty-stack))
        (current-runqueue (make-empty-stack))
        (fd-waiters (make-hash-table))
        (timers (make-timer-wheel))
        (kernel-thread (make-atomic-parameter #f)))
    (let* ((sched (%make-scheduler events-impl runcount-box prompt-tag
                                   next-runqueue current-runqueue
                                   fd-waiters timers kernel-thread
                                   #f #f #f 0 (make-atomic-box 0)))
           (all-scheds
            (cons sched
                  (if parallelism
                      (map (lambda (_)
                             (make-scheduler #:prompt-tag prompt-tag))
                           (iota (1- parallelism)))
                      '()))))
      (for-each
       (lambda (sched)
         (let ((choose! (make-selector all-scheds)))
           (set-scheduler-remote-peers! sched (delq sched all-scheds))
           (set-scheduler-choose-parallel-scheduler! sched choose!)))
       all-scheds)
      sched)))

(define current-scheduler (fluid->parameter (make-thread-local-fluid #f)))
(define (current-scheduler/public)
  "Return the current scheduler, or @code{#f} if no scheduler is current."
  (current-scheduler))

(define-syntax-rule (with-scheduler scheduler body ...)
  "Evaluate @code{(begin @var{body} ...)} in an environment in which
@var{scheduler} is bound to the current kernel thread and
@code{current-scheduler} is bound to @var{scheduler}.  Signal an error
if @var{scheduler} is already running in some other kernel thread."
  (let ((sched scheduler))
    (dynamic-wind (lambda ()
                    ((scheduler-kernel-thread sched) (current-thread)))
                  (lambda ()
                    (parameterize ((current-scheduler sched))
                      body ...))
                  (lambda ()
                    ((scheduler-kernel-thread sched) #f)))))

(define (scheduler-runcount sched)
  "Return the number of tasks that have been run on @var{sched} since
it was started, modulo 2@sup{32}."
  (atomic-box-ref (scheduler-runcount-box sched)))

(define (scheduler-kernel-thread/public sched)
  "Return the kernel thread on which @var{sched} is running, or
@code{#f} if @var{sched} is not running."
  ((scheduler-kernel-thread sched)))

(define (choose-parallel-scheduler sched)
  ((scheduler-choose-parallel-scheduler sched)))

(define-inlinable (schedule-task/no-wakeup sched task)
  (stack-push! (scheduler-next-runqueue sched) task))

(define (schedule-task sched task)
  "Add the task @var{task} to the run queue of the scheduler
@var{sched}.  On the next turn, @var{sched} will invoke @var{task}
with no arguments.

This function is thread-safe even if @var{sched} is running on a
remote kernel thread."
  (schedule-task/no-wakeup sched task)
  (unless (eq? ((scheduler-kernel-thread sched)) (current-thread))
    (events-impl-wake! (scheduler-events-impl sched)))
  (values))

(define (schedule-tasks-for-active-fd fd revents sched)
  (match (hashv-ref (scheduler-fd-waiters sched) fd)
    (#f (warn "scheduler for unknown fd" fd))
    ((and events+waiters (active-events . waiters))
     ;; First, clear the active status, as the EPOLLONESHOT has
     ;; deactivated our entry in the epoll set.  Set the car to 0, not #f, so
     ;; that 'schedule-tasks-for-active-fd' doesn't end up re-adding a
     ;; finalizer on FD.
     (set-car! events+waiters 0)
     (set-cdr! events+waiters '())
     ;; Teramim: those re-scheduled below count up again.
     (set-scheduler-fd-waiting! sched (max 0 (- (scheduler-fd-waiting sched)
                                                (length waiters))))
     (unless (zero? (logand revents EVENTS_IMPL_CLOSED_OR_ERROR))
       (hashv-remove! (scheduler-fd-waiters sched) fd))
     ;; Now resume or re-schedule waiters, as appropriate.
     (let lp ((waiters waiters))
       (match waiters
         (() #f)
         (((events . task) . waiters)
          (if (zero? (logand revents (logior events EVENTS_IMPL_CLOSED_OR_ERROR)))
              ;; Re-schedule.
              (schedule-task-when-fd-active sched fd events task)
              ;; Resume.
              (schedule-task/no-wakeup sched task))
          (lp waiters)))))))

(define (schedule-tasks-for-expired-timers sched)
  "Schedule expired timer tasks.  Note that the timer has a minimum
precision; tasks whose expiry times are in the same timer tick will run
in the order they were added to the timer, not the order of their times."
  ;; No free variables to avoid making a closure for the common case
  ;; in which no timers fire on this tick.
  (define (schedule-on-current! task)
    ;(pk 'schedule! (current-scheduler) task)
    (schedule-task/no-wakeup (current-scheduler) task))
  (timer-wheel-advance! (scheduler-timers sched) (get-internal-real-time)
                        schedule-on-current!))

(define (schedule-tasks-for-next-turn sched finished?)
  ;; Called when all tasks from the current turn have been run.
  ;; Note that there may be tasks already scheduled for the next
  ;; turn; one way this can happen is if a fiber suspended itself
  ;; because it was blocked on a channel, but then another fiber woke
  ;; it up, or if a remote thread scheduled a fiber on this scheduler.
  ;; In any case, check the kernel to see if any of the fd's that we
  ;; are interested in are active, and in that case schedule their
  ;; corresponding tasks.  Also run any timers that have timed out.
  (define (update-expiry expiry)
    ;; If there are pending tasks, cause the events backend to return
    ;; immediately.
    ;; Teramim: also if the group finished meanwhile.  The peer that
    ;; finished it wakes this scheduler, but `epoll-wake!' skips the pipe
    ;; while the state is not `waiting', trusting this check (made after
    ;; the state is set) to see the reason to wake; without FINISHED? here
    ;; that wake was lost and run-fibers slept for good.
    (if (and (stack-empty? (scheduler-next-runqueue sched))
             (not (finished?)))
        expiry
        0))
  ;; Teramim: with tasks waiting and no fd waited on, the turn starts at
  ;; once, without a system call; and the timer wheel is only advanced
  ;; when it holds a timer.
  (unless (and (not (stack-empty? (scheduler-next-runqueue sched)))
               (zero? (scheduler-fd-waiting sched)))
    (events-impl-run (scheduler-events-impl sched)
                     #:expiry (let ((wheel (scheduler-timers sched)))
                                (timer-wheel-next-entry-time wheel))
                     #:update-expiry update-expiry
                     #:folder (lambda (fd revents sched)
                                (schedule-tasks-for-active-fd fd revents sched)
                                sched)
                     #:seed sched))
  (turn-start! sched)
  (when (timer-wheel-next-entry-time (scheduler-timers sched))
    (schedule-tasks-for-expired-timers sched)))

(define (work-stealer sched)
  "Steal some work from a random scheduler in the vector
@var{schedulers}.  Return a task, or @code{#f} if no work could be
stolen."
  (let ((selector (make-selector (scheduler-remote-peers sched))))
    (lambda ()
      (let ((peer (selector)))
        (and peer
             (stack-pop! (scheduler-current-runqueue peer) #f))))))

;;; Teramim: termination of a scheduler group (a scheduler and its
;;; remote peers), for run-fibers' #:drain?.  The library asked the
;;; first scheduler alone, so a fiber that a peer had stolen, sleeping
;;; on the peer's timer or running there, was dropped
;;; (docs/guile-bugs.md G37).

(define (turn-start! sched)
  (let* ((box (scheduler-turn-box sched)) (n (atomic-box-ref box)))
    (when (even? n) (atomic-box-set! box (1+ n)))))

(define (turn-end! sched)
  ;; A pending timer is work in hand: stay odd until it has run.
  (let* ((box (scheduler-turn-box sched)) (n (atomic-box-ref box)))
    (when (and (odd? n)
               (not (timer-wheel-next-entry-time (scheduler-timers sched))))
      (atomic-box-set! box (1+ n)))))

(define (scheduler-group-idle? sched)
  "Return @code{#t} if no scheduler of @var{sched}'s group (@var{sched} and
its remote peers) has a runnable task, a pending timeout or a turn in
progress.  Safe on any thread.  Only a file descriptor or a thread
outside the group can give an idle group work again."
  ;; Only a scheduler with work in hand puts tasks on a run queue.  If
  ;; no turn count changed between the two reads, every scheduler was
  ;; idle the whole time, so nobody filled a queue after it was found
  ;; empty.
  (let* ((group (cons sched (scheduler-remote-peers sched)))
         (turns (map (lambda (s) (atomic-box-ref (scheduler-turn-box s)))
                     group)))
    (and (let lp ((group group) (turns turns))
           (match group
             (() #t)
             ((s . group)
              (and (even? (car turns))
                   (stack-empty? (scheduler-current-runqueue s))
                   (stack-empty? (scheduler-next-runqueue s))
                   (lp group (cdr turns))))))
         (equal? turns
                 (map (lambda (s) (atomic-box-ref (scheduler-turn-box s)))
                      group)))))

(define (scheduler-work-pending? sched)
  "Return @code{#t} if @var{sched} has any work pending: any tasks or
any pending timeouts."
  (not (and (not (timer-wheel-next-entry-time (scheduler-timers sched)))
            (stack-empty? (scheduler-current-runqueue sched))
            (stack-empty? (scheduler-next-runqueue sched)))))

;; Effectively a per-fiber variable, because of how the dynamic state
;; is set up in fibers.scm.
(define rewinding-for-scheduling?
  (make-parameter #false))

;; TODO: would be nice if @code{dynamic-wind} was backed by some
;; parameter, then users could be Fibers-agnostic.
(define (dynamic-wind* in-guard thunk out-guard)
  "Like regular @code{dynamic-wind}, but ignore @var{in-guard} and
@var{out-guard} during suspension and resumption of tasks."
  (dynamic-wind
      (lambda ()
	(unless (rewinding-for-scheduling?)
	  (in-guard)))
      thunk
      (lambda ()
	(unless (rewinding-for-scheduling?)
	  (out-guard)))))

;;; Teramim: tasks run on native fibers (one stack each, switched
;;; without copying; rvm/src/interp/fiber.rs) instead of under a prompt.
;;; A worker fiber runs one task after another; when a task suspends,
;;; the worker stays with it and the scheduler takes another worker.

(define %idle (list 'idle))

(define (print-task-error key . args)
  (let ((err (current-error-port)))
    (false-if-exception
     (let ((stack (make-stack #t 4)))
       (format err "Uncaught exception in task:\n")
       (display-backtrace stack err 0 (stack-length stack))
       (print-exception err (stack-ref stack 0) key args)))))

(define (make-worker task)
  (%make-fiber
   (lambda ()
     (let loop ((task task))
       (when task
         (catch #t task (lambda _ #f) print-task-error)
         (loop (%fiber-suspend %idle)))))))

(define (settle sched worker r)
  ;; WORKER came back with R: it finished its task, or the task
  ;; suspended with the procedure R.
  (cond
   ((eq? r %idle)
    (if (scheduler-spare sched)
        (%fiber-resume worker #f)       ;one spare is enough: end it
        (set-scheduler-spare! sched worker)))
   ((%fiber-done? worker) #f)
   (else
    (r sched
       (lambda vals
         (settle (current-scheduler) worker (%fiber-resume worker vals)))))))

(define (run-on-fiber sched task)
  (let ((spare (scheduler-spare sched)))
    (if spare
        (begin
          (set-scheduler-spare! sched #f)
          (settle sched spare (%fiber-resume spare task)))
        (let ((worker (make-worker task)))
          (settle sched worker (%fiber-resume worker #f))))))

(define* (run-scheduler sched finished?)
  "Run @var{sched} until calling @code{finished?} returns a true
value.  Return zero values."
  (let ((tag (scheduler-prompt-tag sched))
        (runcount-box (scheduler-runcount-box sched))
        (next (scheduler-next-runqueue sched))
        (cur (scheduler-current-runqueue sched))
        (steal-work! (work-stealer sched)))
    (define (run-task task)
      ;; The only thread writing to the runcount box is the thread of SCHED,
      ;; so no need for atomic-box-compare-and-swap! here.
      (atomic-box-set! runcount-box
                       (logand (1+ (atomic-box-ref runcount-box)) #xffffFFFF))
      (run-on-fiber sched task))
    (define (next-task)
      (match (stack-pop! cur #f)
        (#f
         (when (stack-empty? next)
           ;; Both current and next runqueues are empty; steal a
           ;; little bit of work from a remote scheduler if we
           ;; can.  Run it directly instead of pushing onto a
           ;; queue to avoid double stealing.
           (let ((task (steal-work!)))
             (when task
               (run-task task))))
         (next-turn))
        (task
         (run-task task)
         (next-task))))
    (define (next-turn)
      (turn-end! sched)
      (cond
       ((finished?)
        ;; Teramim: the whole group stops; a peer may be waiting for
        ;; work and never ask finished? again.
        (for-each (lambda (peer) (events-impl-wake! (scheduler-events-impl peer)))
                  (scheduler-remote-peers sched)))
       (else
        (schedule-tasks-for-next-turn sched finished?)
        (stack-push-list! cur (reverse (stack-pop-all! next)))
        (next-task))))
    (define (run-scheduler/error-handling)
      (catch #t
        (lambda () (turn-start! sched) (next-task))
        (lambda _ (run-scheduler/error-handling))
        (let ((err (current-error-port)))
          (lambda (key . args)
            (false-if-exception
             (let ((stack (make-stack #t 4 tag)))
               (format err "Uncaught exception in task:\n")
               ;; FIXME: Guile's display-backtrace isn't respecting
               ;; stack narrowing; manually passing stack-length as
               ;; depth is a workaround.
               (display-backtrace stack err 0 (stack-length stack))
               (print-exception err (stack-ref stack 0)
                                key args)))))))
    (with-scheduler sched (run-scheduler/error-handling))))

(define (destroy-scheduler sched)
  "Release any resources associated with @var{sched}."
  (events-impl-destroy (scheduler-events-impl sched)))

(define (schedule-task-when-fd-active sched fd events task)
  "Arrange for @var{sched} to schedule @var{task} when the file descriptor
@var{fd} becomes active with any of the given @var{events}."
  (set-scheduler-fd-waiting! sched (1+ (scheduler-fd-waiting sched)))
  (let ((fd-waiters (hashv-ref (scheduler-fd-waiters sched) fd)))
    (match fd-waiters
      ((or #f (#f))                               ;FD is new or was finalized
       (let ((fd-waiters (list events (cons events task))))
         (hashv-set! (scheduler-fd-waiters sched) fd fd-waiters)
         (add-fdes-finalizer! fd (events-impl-fd-finalizer (scheduler-events-impl sched)
                                                           fd-waiters))
         (events-impl-add! (scheduler-events-impl sched) fd events)))
      ((active-events . waiters)
       (set-cdr! fd-waiters (acons events task waiters))
       (unless (= (logand events active-events) events)
         (let ((active-events (logior events active-events)))
           (set-car! fd-waiters active-events)
           (events-impl-add! (scheduler-events-impl sched) fd active-events)))))))

(define (schedule-task-when-fd-readable sched fd task)
  "Arrange to schedule @var{task} on @var{sched} when the file
descriptor @var{fd} becomes readable."
  (schedule-task-when-fd-active sched fd EVENTS_IMPL_READ task))

(define (schedule-task-when-fd-writable sched fd task)
  "Arrange to schedule @var{k} on @var{sched} when the file descriptor
@var{fd} becomes writable."
  (schedule-task-when-fd-active sched fd EVENTS_IMPL_WRITE task))

(define (schedule-task-at-time sched expiry task)
  "Arrange to schedule @var{task} when the absolute real time is
greater than or equal to @var{expiry}, expressed in internal time
units."
  (timer-wheel-add! (scheduler-timers sched) expiry task))

;; Shim for Guile 2.1.5.
(define* (suspend-current-task after-suspend)
  "Suspend the current task.  After suspending, call the
@var{after-suspend} callback with two arguments: the current
scheduler, and the continuation of the current task.  The continuation
passed to the @var{after-suspend} handler is the continuation of the
@code{suspend-current-task} call."
  ;; Teramim: %fiber-suspend raises when the fiber cannot suspend (C
  ;; frames above it, ...), saying why.
  (apply values (%fiber-suspend after-suspend)))

(define %nesting-test-1? #false)
(define %nesting-test-2? #false)
(set! %nesting-test-1? #false)
(set! %nesting-test-2? #false)

(define* (yield-current-task)
  "Yield control to the current scheduler.  Like calling
@code{(suspend-current-task schedule-task)} except that it avoids
suspending if the current continuation isn't suspendable.  Returns
@code{#t} if the yield succeeded, or @code{#f} otherwise."
  (and (current-scheduler)
       (%fiber-can-suspend?)
       (begin
         (%fiber-suspend schedule-task)
         #t)))
