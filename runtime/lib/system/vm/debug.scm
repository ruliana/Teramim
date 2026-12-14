;;; (system vm debug) for Teramim: what debug tools ask about code.
;;;
;;; The interface of Guile's module of this name (module/system/vm/
;;; debug.scm, LGPL), which reads it out of the DWARF and ELF sections of
;;; a compiled file.  Here the answers come from the debug tables of a
;;; function (rvm/src/code/debug.rs), so that Guile's (system vm
;;; program), (system vm coverage), (system vm traps), (statprof) and
;;; the REPL's debugger run unchanged on top.
;;;
;;; An address is a function id times 2^24 plus an instruction index; a
;;; primitive has one address, 2^56 plus its index (runtime/kernel.scm).
;;;
;;; The exports are what Guile's are, kind by kind: a record accessor
;;; there (a macro of SRFI 9 that importers expand in place) is the
;;; accessor of a record with the same name and fields here, and a
;;; procedure there is a procedure here.  A module that stock Guile
;;; compiles for Teramim (stage 0 of a bootstrap) is compiled against
;;; Guile's own (system vm debug) and must run against this one.

(define-module (system vm debug)
  #:use-module (srfi srfi-9)
  #:export (debug-context-base
            debug-context-length
            debug-context-text-base

            program-debug-info-name
            program-debug-info-context
            program-debug-info-offset
            program-debug-info-size
            program-debug-info-addr

            arity?
            arity-low-pc
            arity-high-pc
            arity-has-closure?
            arity-nreq
            arity-nopt
            arity-has-rest?
            arity-allow-other-keys?
            arity-has-keyword-args?
            arity-keyword-args
            arity-is-case-lambda?
            arity-required
            arity-optional
            arity-rest

            fold-all-debug-contexts
            find-program-debug-info
            arity-arguments-alist
            find-program-arities
            find-program-arity
            find-program-minimum-arity

            find-program-docstring
            find-program-properties

            source?
            source-pre-pc
            source-post-pc
            source-file
            source-line
            source-line-for-user
            source-column
            find-source-for-addr
            find-program-sources
            fold-source-locations

            find-program-bindings))

(define primitive-base (ash 1 56))
(define (address-function addr) (ash addr -24))
(define (address-pc addr) (logand addr #xffffff))
(define (function-address id pc) (+ (ash id 24) pc))

;; #(name properties code-length sources arities clauses bindings), or
;; #f: ADDR is in no function.
(define (function-debug addr)
  (and (exact-integer? addr) (<= 0 addr) (< addr primitive-base)
       (%function-debug (address-function addr))))

;;; A debug context is what holds code: here, one function.  (Guile's
;;; fields; `elf' holds the number of instructions.)
(define-record-type <debug-context>
  (make-debug-context elf base text-base)
  debug-context?
  (elf debug-context-elf)
  (base debug-context-base)
  (text-base debug-context-text-base))

(define (debug-context-length context)
  (debug-context-elf context))

(define (fold-all-debug-contexts proc seed)
  "Fold @var{proc} over debug contexts corresponding to all code."
  (let ((n (%function-count)))
    (let lp ((id 0) (seed seed))
      (if (< id n)
          (let ((d (%function-debug id)))
            (lp (1+ id)
                (if d
                    (proc (make-debug-context (vector-ref d 2)
                                              (function-address id 0) 0)
                          seed)
                    seed)))
          seed))))

;; (Guile's fields; `offset' is the address, there is no context.)
(define-record-type <program-debug-info>
  (make-program-debug-info context name offset size)
  program-debug-info?
  (context program-debug-info-context)
  (name program-debug-info-name)
  (offset program-debug-info-offset)
  (size program-debug-info-size))

(define (program-debug-info-addr pdi)
  (program-debug-info-offset pdi))

(define (find-program-debug-info addr)
  "Find the debug info of the procedure whose code holds @var{addr}, or
@code{#f}."
  (cond
   ((function-debug addr)
    => (lambda (d)
         (make-program-debug-info #f (vector-ref d 0)
                                  (function-address (address-function addr) 0)
                                  (vector-ref d 2))))
   ((and (exact-integer? addr) (>= addr primitive-base)
         (%primitive-ref (- addr primitive-base)))
    => (lambda (prim)
         (make-program-debug-info #f (procedure-name prim) addr 1)))
   (else #f)))

;; (Guile's fields; `context' holds #(low-pc high-pc required optional
;; rest keyword-args allow-other-keys? is-case-lambda?).)
(define-record-type <arity>
  (%make-arity context base header-offset)
  arity?
  (context arity-context)
  (base arity-base)
  (header-offset arity-header-offset))

(define (make-arity . fields) (%make-arity (list->vector fields) 0 0))
(define (arity-low-pc arity) (vector-ref (arity-context arity) 0))
(define (arity-high-pc arity) (vector-ref (arity-context arity) 1))
(define (arity-required arity) (vector-ref (arity-context arity) 2))
(define (arity-optional arity) (vector-ref (arity-context arity) 3))
(define (arity-rest arity) (vector-ref (arity-context arity) 4))
(define (arity-keyword-args arity) (vector-ref (arity-context arity) 5))
(define (arity-allow-other-keys? arity) (vector-ref (arity-context arity) 6))
(define (arity-is-case-lambda? arity) (vector-ref (arity-context arity) 7))

;; Slot 0 of a frame is the procedure.
(define (arity-has-closure? arity) #t)
(define (arity-nreq arity) (length (arity-required arity)))
(define (arity-nopt arity) (length (arity-optional arity)))
(define (arity-has-rest? arity) (and (arity-rest arity) #t))
(define (arity-has-keyword-args? arity) (pair? (arity-keyword-args arity)))

(define (arity-arguments-alist arity)
  `((required . ,(arity-required arity))
    (optional . ,(arity-optional arity))
    (keyword . ,(arity-keyword-args arity))
    (allow-other-keys? . ,(arity-allow-other-keys? arity))
    (rest . ,(arity-rest arity))))

;; The arities of the function with debug data D at BASE, in clause
;; order.  The code of a clause may be in several pieces; its pc range
;; is from its first piece to the start of the next clause's first
;; piece (find-program-arity looks the pieces up).
(define (debug-arities d base)
  (let* ((arities (vector-ref d 4))
         (clauses (vector-ref d 5))
         (end (+ base (vector-ref d 2)))
         (case-lambda? (and (pair? arities) (pair? (cdr arities)))))
    (define (start i)
      (let lp ((l clauses))
        (cond ((null? l) end)
              ((= (cdar l) i) (+ base (caar l)))
              (else (lp (cdr l))))))
    (let lp ((l arities) (i 0))
      (if (null? l)
          '()
          (let ((a (car l)))
            (cons (make-arity (start i)
                              (if (null? (cdr l)) end (max (start i) (start (1+ i))))
                              (vector-ref a 0) (vector-ref a 1) (vector-ref a 2)
                              (vector-ref a 3) (vector-ref a 4) case-lambda?)
                  (lp (cdr l) (1+ i))))))))

(define (find-program-arities addr)
  "The arities of the procedure whose code holds @var{addr}, or
@code{#f}."
  (let ((d (function-debug addr)))
    (and d
         (pair? (vector-ref d 4))
         (debug-arities d (function-address (address-function addr) 0)))))

(define (find-program-arity addr)
  "The arity of the clause that the code at @var{addr} belongs to, or
@code{#f}."
  (let ((d (function-debug addr)))
    (and d
         (let lp ((l (vector-ref d 5)) (found #f))
           (if (and (pair? l) (<= (caar l) (address-pc addr)))
               (lp (cdr l) (cdar l))
               (and found
                    (list-ref (debug-arities d (function-address
                                                (address-function addr) 0))
                              found)))))))

(define (find-program-minimum-arity addr)
  (let ((arities (find-program-arities addr)))
    (and arities
         (if (arity-is-case-lambda? (car arities))
             (list (apply min (map arity-nreq arities)) 0 #t)
             (list (arity-nreq (car arities)) (arity-nopt (car arities))
                   (arity-has-rest? (car arities)))))))

(define (find-program-docstring addr)
  (let ((d (function-debug addr)))
    (and d (assq-ref (vector-ref d 1) 'documentation))))

(define (find-program-properties addr)
  (let ((d (function-debug addr)))
    (if d
        (let lp ((props (vector-ref d 1)))
          (cond ((null? props) '())
                ((memq (caar props) '(name documentation)) (lp (cdr props)))
                (else (cons (car props) (lp (cdr props))))))
        '())))

;;; A source location covers the code from its address to the next
;;; location's.  (Guile tells the address before an instruction runs
;;; from the one after; a location here is an instruction's address.)
(define-record-type <source>
  (make-source pre-pc file line column)
  source?
  (pre-pc source-pre-pc)
  (file source-file)
  (line source-line)
  (column source-column))

(define (source-post-pc source) (source-pre-pc source))
(define (source-line-for-user source) (1+ (source-line source)))

(define (debug-sources d base)
  (map (lambda (s)
         (make-source (+ base (vector-ref s 0))
                      ;; "": the code was not read from a file.
                      (let ((file (vector-ref s 1)))
                        (and (not (string-null? file)) file))
                      (vector-ref s 2) (vector-ref s 3)))
       (vector-ref d 3)))

(define (find-program-sources addr)
  "The source locations of the procedure whose code holds @var{addr}."
  (let ((d (function-debug addr)))
    (if d
        (debug-sources d (function-address (address-function addr) 0))
        '())))

(define (find-source-for-addr addr)
  "The source location of the code at @var{addr}, or @code{#f}."
  (let lp ((l (find-program-sources addr)) (found #f))
    (if (and (pair? l) (<= (source-pre-pc (car l)) addr))
        (lp (cdr l) (car l))
        found)))

(define (fold-source-locations proc seed context)
  "Fold @var{proc} over the source locations of @var{context}."
  (let lp ((l (find-program-sources (debug-context-base context))) (seed seed))
    (if (null? l)
        seed
        (lp (cdr l) (proc (car l) seed)))))

(define (find-program-bindings addr)
  "The named variables in the frame slots of a procedure stopped at
@var{addr}: a list of @code{(@var{name} . @var{slot})}, oldest first.
A slot has the name bound to it last before @var{addr}."
  (let ((d (function-debug addr)))
    (if d
        (let lp ((l (vector-ref d 6)) (found '()))
          (if (and (pair? l) (<= (vector-ref (car l) 0) (address-pc addr)))
              (let ((slot (vector-ref (car l) 1)))
                (lp (cdr l)
                    (cons (cons (vector-ref (car l) 2) slot)
                          (let drop ((f found))
                            (cond ((null? f) '())
                                  ((= (cdar f) slot) (cdr f))
                                  (else (cons (car f) (drop (cdr f)))))))))
              (reverse found)))
        '())))
