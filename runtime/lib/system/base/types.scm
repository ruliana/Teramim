;;; (system base types) for Teramim: the interface of Guile's module of
;;; this name (module/system/base/types.scm, LGPL), without its decoder.
;;;
;;; Guile's module turns the bits of an SCM value into the object they
;;; stand for by reading memory laid out as libguile lays out its
;;; objects; its default back-end reads the current process.  Teramim
;;; objects are laid out otherwise, so following those words led to
;;; arbitrary addresses and a segmentation fault (Guile's types.test).
;;; Here no back-end reads memory as libguile objects: the current
;;; process has none, and an inferior libguile process is GDB's to
;;; decode, with GDB's Guile.  `scm->object' raises.

(define-module (system base types)
  #:use-module (rnrs io ports)
  #:use-module (srfi srfi-9)
  #:use-module (system foreign)
  #:export (%word-size

            memory-backend
            memory-backend?
            %ffi-memory-backend
            dereference-word
            memory-port
            type-number->name

            inferior-object?
            inferior-object-kind
            inferior-object-sub-kind
            inferior-object-address

            inferior-struct?
            inferior-struct-name
            inferior-struct-fields

            scm->object))

(define %word-size (sizeof '*))

(define-record-type <memory-backend>
  (memory-backend peek open type-name)
  memory-backend?
  (peek      memory-backend-peek)
  (open      memory-backend-open)
  (type-name memory-backend-type-name))

(define (no-libguile-objects . _)
  (error "Teramim objects do not have libguile's layout; (system base types) cannot decode them"))

(define %ffi-memory-backend
  (memory-backend no-libguile-objects no-libguile-objects #f))

(define (dereference-word backend address)
  "Return the word at ADDRESS, using BACKEND."
  ((memory-backend-peek backend) address))

(define-syntax memory-port
  (syntax-rules ()
    "Return an input port to the SIZE bytes at ADDRESS, using BACKEND.  When
SIZE is omitted, return an unbounded port to the memory at ADDRESS."
    ((_ backend address)
     ((memory-backend-open backend) address #f))
    ((_ backend address size)
     (if (zero? size)
         (open-bytevector-input-port #vu8())
         ((memory-backend-open backend) address size)))))

(define (type-number->name backend kind number)
  "Return the name of the type NUMBER of KIND, where KIND is one of
'smob or 'port, or #f if the information is unavailable."
  (let ((proc (memory-backend-type-name backend)))
    (and proc (proc kind number))))

(define-record-type <inferior-struct>
  (inferior-struct name fields)
  inferior-struct?
  (name   inferior-struct-name)
  (fields inferior-struct-fields))

(define-record-type <inferior-object>
  (inferior-object kind sub-kind address)
  inferior-object?
  (kind     inferior-object-kind)
  (sub-kind inferior-object-sub-kind)
  (address  inferior-object-address))

(define* (scm->object bits #:optional (backend %ffi-memory-backend))
  "Return the Scheme object corresponding to BITS, the bits of an 'SCM'
object.  In Teramim: raise an error."
  (no-libguile-objects bits backend))
