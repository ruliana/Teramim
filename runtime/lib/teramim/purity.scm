;;; Copyright (C) 2026 the Teramim authors
;;; SPDX-License-Identifier: LGPL-3.0-or-later OR MIT
;;;
;;; (teramim purity) -- what keeps a procedure from being proven pure, as
;;; text for a message.  The proof is `%effect-of' (docs/architecture.md
;;; 10.6).  Guile proves nothing, and there is never anything to say.

(define-module (teramim purity)
  #:use-module (srfi srfi-1)
  #:use-module (srfi srfi-26)
  #:use-module (ice-9 match)
  #:use-module ((system vm program) #:select (program-source))
  #:export (impurity inconstancy))

(define effect-of
  (if (defined? '%effect-of) (module-ref (resolve-module '(guile)) '%effect-of) (const #f)))

(define (impurity proc)
  "The calls that lead from PROC to an effect, or to something the proof
cannot follow, as in \"f calls g, which sets a variable\"; #f if calling
PROC is proven to have no effect."
  (describe proc (effect-of proc)))

(define (inconstancy proc)
  "As `impurity', but reading something that can change counts too: #f if
what PROC returns depends on its arguments alone."
  (describe proc (effect-of proc #t)))

(define (describe proc path)
  (and path
       (let* ((calls (filter-map name (drop-right path 1)))
              (calls (cons (or (name proc) (place proc)) (drop-name proc calls)))
              (end (last path)))
         (define (then text) (string-append (if (null? (cdr calls)) " " ", which ") text))
         (string-append
          (string-join (map (cut format #f "~A" <>) calls) " calls ")
          (cond ((eq? end 'box-set!) (then "sets a variable"))
                ((and (symbol? end) (string-prefix? "%" (symbol->string end))) "")
                ((symbol? end) (format #f " calls ~S" end))
                ((equal? end "unknown procedure") " calls an unknown procedure")
                ((string-prefix? "reads " end) (then (short end)))
                (else (string-append ": " end)))))))

;; (It may show the value of a variable.)
(define (short text)
  (if (> (string-length text) 80) (string-append (string-take text 77) "...") text))

(define (name x) (if (procedure? x) (procedure-name x) x))
;; Where the procedure PROC, which has no name, is written.
(define (place proc)
  (match (program-source proc 0)
    ((_ file line . column)
     (format #f "the procedure at ~A:~A:~A" (basename (or file "?")) (+ line 1) (+ column 1)))
    (_ "the procedure")))
;; (A function with a spec is two procedures of that name.)
(define (drop-name proc calls)
  (drop-while (cut eq? <> (name proc)) calls))
