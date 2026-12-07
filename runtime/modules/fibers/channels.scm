;;; (fibers channels): synchronous channels, with the interface of the
;;; Fibers library. A put and a get meet: neither returns before the
;;; other side has taken part.
;;;
;;; A channel keeps the operations waiting on each side. Its mutex guards
;;; the two queues; a rendezvous is committed on the two operations'
;;; state flags (see (fibers operations)), which is what makes a choice
;;; over several channels complete only one of them.

(define-module (fibers channels)
  #:use-module (fibers internal)
  #:use-module (fibers operations)
  #:use-module (ice-9 threads)
  #:use-module (ice-9 atomic)
  #:use-module (srfi srfi-9)
  #:export (make-channel
            channel?
            put-operation
            get-operation
            put-message
            get-message))

(define-record-type <channel>
  (%make-channel mutex getq putq)
  channel?
  (mutex channel-mutex)
  ;; Waiting getters #(flag resume) and putters #(flag resume message),
  ;; oldest first.
  (getq channel-getq)
  (putq channel-putq))

;; A queue is a pair (list . last-pair): pushes at the tail and removals
;; while scanning from the head are O(1).
(define (make-channel)
  "A fresh channel."
  (%make-channel (make-mutex) (cons '() '()) (cons '() '())))

(define (entry-flag e) (vector-ref e 0))
(define (entry-resume e) (vector-ref e 1))
(define (entry-message e) (vector-ref e 2))

(define (q-push! q e)
  (let ((cell (list e)))
    (if (null? (car q))
        (set-car! q cell)
        (set-cdr! (cdr q) cell))
    (set-cdr! q cell)))

(define (q-unlink! q prev cell)
  (if prev
      (set-cdr! prev (cdr cell))
      (set-car! q (cdr cell)))
  (when (eq? (cdr q) cell)
    (set-cdr! q (or prev '()))))

(define (take-waiter! q)
  ;; The first waiter of Q that can still be synchronized, marked
  ;; synchronized and removed, with the dead entries before it; #f if
  ;; there is none. For a caller that is not itself waiting.
  (let loop ((cell (car q)))
    (if (null? cell)
        #f
        (case (atomic-box-compare-and-swap! (entry-flag (car cell)) 'W 'S)
          ((W) (q-unlink! q #f cell) (car cell))
          ((S) (q-unlink! q #f cell) (loop (cdr cell)))
          (else
           ;; Claimed by a rendezvous in progress elsewhere: it will
           ;; settle to W or S in a moment.
           (loop cell))))))

(define (rendezvous! flag q)
  ;; For a caller that is waiting with FLAG: commit with the first waiter
  ;; of Q that can still be synchronized. Returns the waiter, removed
  ;; from Q (both flags are then S), #f if there is none, or 'done if
  ;; FLAG was synchronized by someone else meanwhile.
  (let loop ((prev #f) (cell (car q)))
    (if (null? cell)
        #f
        (let ((other (entry-flag (car cell))))
          (if (eq? other flag)
              ;; Our own entry (a choice of a put and a get on one channel).
              (loop cell (cdr cell))
              (case (atomic-box-compare-and-swap! flag 'W 'C)
                ((W)
                 (case (atomic-box-compare-and-swap! other 'W 'S)
                   ((W)
                    (atomic-box-set! flag 'S)
                    (q-unlink! q prev cell)
                    (car cell))
                   ((S)
                    (atomic-box-set! flag 'W)
                    (q-unlink! q prev cell)
                    (loop prev (cdr cell)))
                   (else
                    (atomic-box-set! flag 'W)
                    (loop prev cell))))
                ((S) 'done)
                (else (loop prev cell))))))))

(define (put-operation channel message)
  "An operation that gives MESSAGE to a getter on CHANNEL."
  (define (try)
    (lock-mutex (channel-mutex channel))
    (let ((getter (take-waiter! (channel-getq channel))))
      (unlock-mutex (channel-mutex channel))
      (and getter
           (lambda ()
             ((entry-resume getter) (lambda () message))
             (values)))))
  (define (block flag sched resume)
    (lock-mutex (channel-mutex channel))
    (let ((getter (rendezvous! flag (channel-getq channel))))
      (cond
       ((eq? getter 'done)
        (unlock-mutex (channel-mutex channel)))
       (getter
        (unlock-mutex (channel-mutex channel))
        ((entry-resume getter) (lambda () message))
        (resume values))
       (else
        (q-push! (channel-putq channel) (vector flag resume message))
        (unlock-mutex (channel-mutex channel))))))
  (make-base-operation #f try block))

(define (get-operation channel)
  "An operation that takes a message from a putter on CHANNEL."
  (define (try)
    (lock-mutex (channel-mutex channel))
    (let ((putter (take-waiter! (channel-putq channel))))
      (unlock-mutex (channel-mutex channel))
      (and putter
           (lambda ()
             ((entry-resume putter) values)
             (entry-message putter)))))
  (define (block flag sched resume)
    (lock-mutex (channel-mutex channel))
    (let ((putter (rendezvous! flag (channel-putq channel))))
      (cond
       ((eq? putter 'done)
        (unlock-mutex (channel-mutex channel)))
       (putter
        (unlock-mutex (channel-mutex channel))
        ((entry-resume putter) values)
        (resume (lambda () (entry-message putter))))
       (else
        (q-push! (channel-getq channel) (vector flag resume))
        (unlock-mutex (channel-mutex channel))))))
  (make-base-operation #f try block))

(define (put-message channel message)
  "Give MESSAGE to a getter on CHANNEL; wait for one."
  (perform-operation (put-operation channel message)))

(define (get-message channel)
  "Take a message from a putter on CHANNEL; wait for one."
  (perform-operation (get-operation channel)))
