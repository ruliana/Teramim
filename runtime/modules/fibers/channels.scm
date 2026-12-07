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
  (getq channel-getq set-channel-getq!)
  (putq channel-putq set-channel-putq!))

(define (make-channel)
  "A fresh channel."
  (%make-channel (make-mutex) '() '()))

(define (entry-flag e) (vector-ref e 0))
(define (entry-resume e) (vector-ref e 1))
(define (entry-message e) (vector-ref e 2))

(define (remove-entry q e)
  (cond ((null? q) '())
        ((eq? (car q) e) (cdr q))
        (else (cons (car q) (remove-entry (cdr q) e)))))

(define (take-waiter! q)
  ;; The first waiter of Q that can still be synchronized, marked
  ;; synchronized; and Q without it and without the dead entries before
  ;; it. For a caller that is not itself waiting.
  (let loop ((q q))
    (if (null? q)
        (values #f '())
        (let ((seen (atomic-box-compare-and-swap! (entry-flag (car q)) 'W 'S)))
          (case seen
            ((W) (values (car q) (cdr q)))
            ((S) (loop (cdr q)))
            (else
             ;; Claimed by a rendezvous in progress elsewhere: it will
             ;; settle to W or S in a moment.
             (loop q)))))))

(define (rendezvous! flag q)
  ;; For a caller that is waiting with FLAG: commit with the first waiter
  ;; of Q that can still be synchronized. Returns the waiter (both flags
  ;; are then S), #f if there is none, or 'done if FLAG was synchronized
  ;; by someone else meanwhile; and the cleaned queue.
  (let loop ((q q))
    (if (null? q)
        (values #f '())
        (let ((other (entry-flag (car q))))
          (if (eq? other flag)
              ;; Our own entry (a choice of a put and a get on one channel).
              (call-with-values (lambda () (loop (cdr q)))
                (lambda (found rest) (values found (cons (car q) rest))))
              (case (atomic-box-compare-and-swap! flag 'W 'C)
                ((W)
                 (case (atomic-box-compare-and-swap! other 'W 'S)
                   ((W)
                    (atomic-box-set! flag 'S)
                    (values (car q) (cdr q)))
                   ((S)
                    (atomic-box-set! flag 'W)
                    (loop (cdr q)))
                   (else
                    (atomic-box-set! flag 'W)
                    (loop q))))
                ((S) (values 'done q))
                (else (loop q))))))))

(define (put-operation channel message)
  "An operation that gives MESSAGE to a getter on CHANNEL."
  (define (try)
    (lock-mutex (channel-mutex channel))
    (call-with-values (lambda () (take-waiter! (channel-getq channel)))
      (lambda (getter rest)
        (set-channel-getq! channel rest)
        (unlock-mutex (channel-mutex channel))
        (and getter
             (lambda ()
               ((entry-resume getter) (lambda () message))
               (values))))))
  (define (block flag sched resume)
    (lock-mutex (channel-mutex channel))
    (call-with-values (lambda () (rendezvous! flag (channel-getq channel)))
      (lambda (getter rest)
        (set-channel-getq! channel rest)
        (cond
         ((eq? getter 'done)
          (unlock-mutex (channel-mutex channel)))
         (getter
          (unlock-mutex (channel-mutex channel))
          ((entry-resume getter) (lambda () message))
          (resume values))
         (else
          (set-channel-putq! channel
                             (append (channel-putq channel) (list (vector flag resume message))))
          (unlock-mutex (channel-mutex channel)))))))
  (make-base-operation #f try block))

(define (get-operation channel)
  "An operation that takes a message from a putter on CHANNEL."
  (define (try)
    (lock-mutex (channel-mutex channel))
    (call-with-values (lambda () (take-waiter! (channel-putq channel)))
      (lambda (putter rest)
        (set-channel-putq! channel rest)
        (unlock-mutex (channel-mutex channel))
        (and putter
             (lambda ()
               ((entry-resume putter) values)
               (entry-message putter))))))
  (define (block flag sched resume)
    (lock-mutex (channel-mutex channel))
    (call-with-values (lambda () (rendezvous! flag (channel-putq channel)))
      (lambda (putter rest)
        (set-channel-putq! channel rest)
        (cond
         ((eq? putter 'done)
          (unlock-mutex (channel-mutex channel)))
         (putter
          (unlock-mutex (channel-mutex channel))
          ((entry-resume putter) values)
          (resume (lambda () (entry-message putter))))
         (else
          (set-channel-getq! channel
                             (append (channel-getq channel) (list (vector flag resume))))
          (unlock-mutex (channel-mutex channel)))))))
  (make-base-operation #f try block))

(define (put-message channel message)
  "Give MESSAGE to a getter on CHANNEL; wait for one."
  (perform-operation (put-operation channel message)))

(define (get-message channel)
  "Take a message from a putter on CHANNEL; wait for one."
  (perform-operation (get-operation channel)))
