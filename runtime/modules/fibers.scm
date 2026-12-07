;;; (fibers): lightweight threads, with the interface of the Fibers
;;; library, on rvm's own scheduler (docs/architecture.md 10.7): one stack
;;; per fiber, switched without copying, M fibers on N threads.
;;;
;;; Differences from the Fibers library: no preemption (a fiber runs
;;; until it waits or yields), and port I/O blocks the thread it runs on.

(define-module (fibers)
  #:use-module (fibers internal)
  #:use-module (fibers timers)
  #:use-module (ice-9 threads)
  #:export (run-fibers
            spawn-fiber)
  #:re-export (current-fiber
               yield-current-fiber
               current-scheduler)
  #:re-export-and-replace (sleep))

(define* (spawn-fiber thunk #:optional (sched (current-scheduler)) #:key parallel?)
  "Run THUNK in a new fiber. It may start on any thread of the
scheduler."
  (unless sched
    (error "spawn-fiber: no scheduler; call it from inside run-fibers"))
  (create-fiber sched thunk)
  (if #f #f))

(define* (run-fibers #:optional (init-thunk #f)
                     #:key (hz 100) (scheduler #f)
                     (parallelism (current-processor-count))
                     (cpus #f)
                     (install-suspendable-ports? #t)
                     (drain? #f))
  "Run INIT-THUNK in a fiber, on PARALLELISM threads. Returns its values
when it finishes, or with DRAIN? once every fiber has finished."
  (let* ((sched (or scheduler (make-scheduler drain?)))
         (results '())
         (failure #f))
    (when init-thunk
      (create-fiber sched
                    (lambda ()
                      (catch #t
                        (lambda ()
                          (call-with-values init-thunk
                            (lambda vals (set! results vals))))
                        (lambda args (set! failure args)))
                      (unless drain? (stop-scheduler! sched)))))
    (let ((threads (map (lambda (i)
                          ;; Scheduler threads allocate in heaps that only
                          ;; the global collector touches: fibers migrate
                          ;; between them freely.
                          (%fiber-detach-next-thread!)
                          (call-with-new-thread (lambda () (run-scheduler sched))))
                        (iota (max 0 (- parallelism 1))))))
      (run-scheduler sched)
      (for-each join-thread threads))
    (when failure (apply throw failure))
    (apply values results)))
