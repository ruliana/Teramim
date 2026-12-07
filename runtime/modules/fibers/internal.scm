;;; (fibers internal): the fiber scheduler of rvm (docs/architecture.md
;;; 10.7). A fiber has its own stack (rvm/src/interp/fiber.rs); the
;;; scheduler threads take fibers from one run queue and resume them.
;;; Nothing here copies a stack.
;;;
;;; A fiber leaves the processor with `suspend-current-fiber', passing a
;;; procedure. The scheduler calls it with the fiber once the fiber's
;;; stack is at rest, so the procedure may hand the fiber to any thread
;;; (a channel's wait queue, a timer, the run queue) without a race.

(define-module (fibers internal)
  #:use-module (ice-9 threads)
  #:use-module (ice-9 atomic)
  #:use-module (srfi srfi-9)
  #:export (make-scheduler
            scheduler?
            current-scheduler
            run-scheduler
            stop-scheduler!
            scheduler-stopped?
            create-fiber
            schedule-fiber!
            suspend-current-fiber
            yield-current-fiber
            current-fiber
            add-timer!
            scheduler-live-count
            now
            seconds->units))

;; Run queues. Each scheduler thread has a local queue: a fiber made
;; runnable on that thread goes there, so fibers that talk to each other
;; stay on one thread and pay no wake-up. Idle threads take from the
;; shared queue, then steal from the local ones. A fiber made runnable
;; from any other thread goes to the shared queue.

(define-record-type <scheduler>
  (%make-scheduler mutex condvar head tail timers stopped? live drain? waiting locals)
  scheduler?
  (mutex sched-mutex)
  (condvar sched-condvar)
  ;; The shared run queue: a list of (fiber . value), and its last pair.
  (head sched-head set-sched-head!)
  (tail sched-tail set-sched-tail!)
  ;; Sorted list of (expiry . thunk), expiry in internal time units.
  (timers sched-timers set-sched-timers!)
  (stopped? scheduler-stopped? set-sched-stopped!)
  ;; Fibers created and not finished.
  (live sched-live)
  (drain? sched-drain?)
  ;; Threads asleep in `next-item'.
  (waiting sched-waiting set-sched-waiting!)
  ;; The local queues of the threads running this scheduler.
  (locals sched-locals set-sched-locals!))

(define-record-type <local>
  (make-local sched mutex head tail ticks)
  local?
  (sched local-sched)
  (mutex local-mutex)
  (head local-head set-local-head!)
  (tail local-tail set-local-tail!)
  (ticks local-ticks set-local-ticks!))

(define (make-scheduler drain?)
  (%make-scheduler (make-mutex) (make-condition-variable) '() '() '() #f
                   (make-atomic-box 0) drain? 0 '()))

(define current-scheduler (make-parameter #f))

(define (current-fiber) (%current-fiber))

(define (now) (get-internal-real-time))

(define (seconds->units s)
  (inexact->exact (round (* s internal-time-units-per-second))))

(define (scheduler-live-count sched) (atomic-box-ref (sched-live sched)))

(define (count! box delta)
  (let loop ((old (atomic-box-ref box)))
    (let ((seen (atomic-box-compare-and-swap! box old (+ old delta))))
      (if (eqv? seen old) (+ old delta) (loop seen)))))

(define (push! sched item)
  ;; With the scheduler's mutex held.
  (let ((cell (list item)))
    (if (null? (sched-head sched))
        (set-sched-head! sched cell)
        (set-cdr! (sched-tail sched) cell))
    (set-sched-tail! sched cell)))

(define (local-push! l item)
  ;; Returns whether the queue had items already.
  (let ((cell (list item)) (m (local-mutex l)))
    (lock-mutex m)
    (let ((had? (pair? (local-head l))))
      (if had?
          (set-cdr! (local-tail l) cell)
          (set-local-head! l cell))
      (set-local-tail! l cell)
      (unlock-mutex m)
      had?)))

(define (local-pop! l)
  (and (pair? (local-head l))
       (let ((m (local-mutex l)))
         (lock-mutex m)
         (let ((head (local-head l)))
           (if (pair? head)
               (begin
                 (set-local-head! l (cdr head))
                 (unlock-mutex m)
                 (car head))
               (begin (unlock-mutex m) #f))))))

(define (wake-one sched)
  (when (> (sched-waiting sched) 0)
    (lock-mutex (sched-mutex sched))
    (signal-condition-variable (sched-condvar sched))
    (unlock-mutex (sched-mutex sched))))

(define (schedule-fiber! sched fiber value)
  "Make FIBER runnable: it resumes with VALUE."
  (let ((l (%thread-slot)))
    (if (and l (eq? (local-sched l) sched))
        ;; One waiting item is left to this thread, which is likely to
        ;; get to it at once; from the second on, an idle thread helps.
        (when (local-push! l (cons fiber value))
          (wake-one sched))
        (begin
          (lock-mutex (sched-mutex sched))
          (push! sched (cons fiber value))
          (when (> (sched-waiting sched) 0)
            (signal-condition-variable (sched-condvar sched)))
          (unlock-mutex (sched-mutex sched))))))

(define (stop-scheduler! sched)
  (lock-mutex (sched-mutex sched))
  (set-sched-stopped! sched #t)
  (broadcast-condition-variable (sched-condvar sched))
  (unlock-mutex (sched-mutex sched)))

(define (add-timer! sched expiry thunk)
  "Call THUNK on a scheduler thread once the clock passes EXPIRY."
  (lock-mutex (sched-mutex sched))
  (set-sched-timers! sched
    (let insert ((l (sched-timers sched)))
      (if (or (null? l) (< expiry (car (car l))))
          (cons (cons expiry thunk) l)
          (cons (car l) (insert (cdr l))))))
  ;; A sleeping thread may have to wake earlier than it planned.
  (when (> (sched-waiting sched) 0)
    (broadcast-condition-variable (sched-condvar sched)))
  (unlock-mutex (sched-mutex sched)))

(define (abs-time units)
  ;; Internal time units to the (seconds . microseconds) that
  ;; `wait-condition-variable' takes.
  (let* ((tv (gettimeofday))
         (us (+ (cdr tv) (quotient (* (max 0 (- units (now))) 1000000)
                                   internal-time-units-per-second)
                1)))
    (cons (+ (car tv) (quotient us 1000000)) (remainder us 1000000))))

;; An idle thread looks at the other threads' local queues this often
;; while some thread is running a fiber (a lone waiting item is not
;; announced).
(define steal-interval (quotient internal-time-units-per-second 500))

(define (steal sched own)
  (let loop ((ls (sched-locals sched)))
    (and (pair? ls)
         (or (and (not (eq? (car ls) own)) (local-pop! (car ls)))
             (loop (cdr ls))))))

(define (next-shared sched own)
  ;; Slow path of `next-item': the local queue is empty (or it is the
  ;; shared queue's turn).
  (let ((m (sched-mutex sched)))
    (lock-mutex m)
    (let loop ()
      (cond
       ((scheduler-stopped? sched) (unlock-mutex m) #f)
       ((and (pair? (sched-timers sched))
             (<= (car (car (sched-timers sched))) (now)))
        ;; Due timers run without the lock: they schedule fibers.
        (let ((thunk (cdr (car (sched-timers sched)))))
          (set-sched-timers! sched (cdr (sched-timers sched)))
          (unlock-mutex m)
          (thunk)
          (lock-mutex m)
          (loop)))
       ((pair? (sched-head sched))
        (let ((item (car (sched-head sched))))
          (set-sched-head! sched (cdr (sched-head sched)))
          (unlock-mutex m)
          item))
       ((pair? (local-head own))
        (unlock-mutex m)
        (or (local-pop! own) (begin (lock-mutex m) (loop))))
       (else
        (unlock-mutex m)
        (or (steal sched own)
            (begin
              (lock-mutex m)
              (if (or (scheduler-stopped? sched) (pair? (sched-head sched)))
                  (loop)
                  (let* ((threads (length (sched-locals sched)))
                         (busy? (< (+ (sched-waiting sched) 1) threads))
                         (poll (and busy? (+ (now) steal-interval)))
                         (timer (and (pair? (sched-timers sched))
                                     (car (car (sched-timers sched)))))
                         (until (cond ((and poll timer) (min poll timer))
                                      (else (or poll timer)))))
                    (set-sched-waiting! sched (+ (sched-waiting sched) 1))
                    (if until
                        (wait-condition-variable (sched-condvar sched) m (abs-time until))
                        (wait-condition-variable (sched-condvar sched) m))
                    (set-sched-waiting! sched (- (sched-waiting sched) 1))
                    (loop))))))))))

(define (next-item sched own)
  ;; The next (fiber . value) to run; #f once the scheduler has stopped.
  (let ((ticks (+ (local-ticks own) 1)))
    (set-local-ticks! own ticks)
    (cond
     ((scheduler-stopped? sched) #f)
     ;; Now and then the shared queue and the timers go first, so a
     ;; local queue that never empties does not starve them.
     ((or (= 0 (logand ticks 31)) (pair? (sched-timers sched)))
      (next-shared sched own))
     (else
      (or (local-pop! own) (next-shared sched own))))))

(define (run-scheduler sched)
  "Run fibers of SCHED on the calling thread until it stops."
  (let ((own (make-local sched (make-mutex) '() '() 0))
        (outer (%thread-slot)))
    (lock-mutex (sched-mutex sched))
    (set-sched-locals! sched (cons own (sched-locals sched)))
    (unlock-mutex (sched-mutex sched))
    (%set-thread-slot! own)
    (let loop ()
      (let ((item (next-item sched own)))
        (when item
          (let* ((fiber (car item))
                 (after (%fiber-resume fiber (cdr item))))
            (if (%fiber-done? fiber)
                (when (and (= 0 (count! (sched-live sched) -1)) (sched-drain? sched))
                  (stop-scheduler! sched))
                (after fiber)))
          (loop))))
    (%set-thread-slot! outer)))

(define (create-fiber sched thunk)
  "A new fiber of SCHED that runs THUNK, runnable at once. It inherits
the caller's dynamic state."
  (count! (sched-live sched) 1)
  (let ((fiber (parameterize ((current-scheduler sched))
                 (%make-fiber
                  (lambda ()
                    (catch #t
                      thunk
                      (lambda (key . args)
                        (let ((port (current-error-port)))
                          (display "Uncaught exception in fiber: " port)
                          (write (cons key args) port)
                          (newline port)))))))))
    (schedule-fiber! sched fiber #f)
    fiber))

(define (suspend-current-fiber after)
  "Leave the processor. AFTER is called with the fiber once it is at
rest; the fiber continues, with the value it is scheduled with, when
someone calls `schedule-fiber!' on it."
  (%fiber-suspend after))

(define (yield-current-fiber)
  "Let other runnable fibers go first. #f outside a fiber."
  (and (%current-fiber)
       (let ((sched (current-scheduler)))
         (suspend-current-fiber (lambda (fiber) (schedule-fiber! sched fiber #t))))))
