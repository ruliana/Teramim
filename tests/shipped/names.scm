;; What compiled code may name (names.txt), against this tera.
;;   tera names.scm check FILE         prints the primitives of FILE whose
;;                                     arity is not (or not any more) the
;;                                     one written there
;;   tera names.scm used FILE          prints those of the names on the
;;                                     standard input that FILE lacks, as
;;                                     FILE should have them
(use-modules (ice-9 match) (ice-9 rdelim))

(define (file-lines file)
  (call-with-input-file file
    (lambda (port)
      (let lp ((lines '()))
        (let ((l (read-line port)))
          (if (eof-object? l) (reverse lines) (lp (cons l lines))))))))

(define arities (make-hash-table))
(let lp ((i 0))
  (let ((p (%primitive-ref i)))
    (when p
      (hash-set! arities (symbol->string (procedure-name p)) (procedure-minimum-arity p))
      (lp (1+ i)))))
;; A primitive, or what the kernel defines under a primitive's name.
(define (arity name)
  (or (hash-ref arities name)
      (let ((v (module-variable (resolve-module '(guile)) (string->symbol name))))
        (and v (procedure-minimum-arity (variable-ref v))))))

(define (check file)
  (for-each
   (lambda (line)
     (match (string-index line #\space)
       (#f #f)
       (i (let ((now (arity (substring line 0 i))))
            (unless (equal? (object->string now) (substring line (1+ i)))
              (format #t "~a: now ~a\n" line now))))))
   (file-lines file)))

;; Names that the backend turns into others on its own; every module has
;; them.
(define lowered '("define!" "lookup" "lookup-bound" "call-thunk/no-inline"))

(define (used file)
  (define known (append lowered (map (lambda (l) (car (string-split l #\space)))
                                     (file-lines file))))
  (let lp ()
    (let ((name (read)))
      (unless (eof-object? name)
        (let ((name (symbol->string name)))
          (unless (member name known)
            (match (arity name)
              (#f (format #t "~a\n" name))
              (a (format #t "~a ~a\n" name a)))))
        (lp)))))

(match (command-line)
  ((_ "check" file) (check file))
  ((_ "used" file) (used file)))
