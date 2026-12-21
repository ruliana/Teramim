;; Generic dispatch through the native dispatcher (runtime/goops.rs):
;; linear search, hash index past 8 entries, several arities, entries
;; keyed on fewer classes than arguments, invalidation, instances of
;; redefined classes.
(use-modules (oop goops) (srfi srfi-1))

;; 40 classes: the cache grows past the linear limit to a hash index.
(define-class <base> ())
(define classes
  (map (lambda (i) (make-class (list <base>) '() #:name (string->symbol (format #f "<c~a>" i))))
       (iota 40)))
(define-generic tag)
(define-method (tag (x <base>)) 'base)
(for-each (lambda (c i) (when (even? i) (add-method! tag (make <method> #:specializers (list c) #:procedure (lambda (x) i)))))
          classes (iota 40))
(define objs (map make classes))
(define (round) (map tag objs))
(display (round)) (newline)
(display (equal? (round) (round))) (newline)

;; Two specialized arguments, primitive classes, a third unspecialized.
(define-generic combine)
(define-method (combine (a <integer>) (b <integer>) c) (list 'ii c))
(define-method (combine (a <string>) (b <integer>) c) (list 'si c))
(define-method (combine (a <top>) (b <top>) c) (list 'tt c))
(define args '((1 2) ("s" 2) (1 "s") (#\a 3.5) (x y) (2 3) ("t" 9)))
(display (map (lambda (p) (combine (car p) (cadr p) 'z)) args)) (newline)
(display (map (lambda (p) (combine (car p) (cadr p) 'w)) (append args args))) (newline)

;; Several arities on one generic, next-method.
(define-generic area)
(define-method (area (x <integer>)) (* x x))
(define-method (area (x <integer>) (y <integer>)) (* x y))
(define-method (area (x <number>)) (list 'number (next-method)))
(define-method (area (x <real>)) 'real)
(display (list (area 3) (area 3 4) (area 2.5) (area 3) (area 1/2))) (newline)

;; Adding a method invalidates the cache.
(define-method (area (x <fraction>)) 'fraction)
(display (list (area 1/2) (area 3) (area 2.5))) (newline)

;; Generic called with the wrong number of arguments.
(display (catch 'goops-error (lambda () (area 1 2 3)) (lambda (k . a) k))) (newline)

;; Instances of a redefined class migrate on dispatch.
(define-class <pt> () (x #:accessor pt-x #:init-value 1) #:metaclass <redefinable-class>)
(define p (make <pt>))
(define-generic describe)
(define-method (describe (o <pt>)) (list 'pt (pt-x o)))
(display (describe p)) (newline)
(define-class <pt> () (x #:accessor pt-x #:init-value 1) (y #:accessor pt-y #:init-value 2)
  #:metaclass <redefinable-class>)
(define-method (describe (o <pt>)) (list 'pt2 (pt-x o) (pt-y o)))
(display (describe p)) (newline)
(display (describe p)) (newline)

;; Applicable structs and procedures as arguments.
(define-method (tag (x <procedure>)) 'proc)
(define-method (tag (x <generic>)) 'generic)
(display (list (tag car) (tag (lambda () 1)) (tag tag))) (newline)

;; One call site (in `call-all') through the JIT's call-site cache: one
;; class, a few classes, more classes than the cache holds, a method added
;; while the site has the old one cached, a generic replaced, and an
;; applicable struct that is not a generic.
(define-generic speak)
(define-class <animal> ())
(define-class <dog> (<animal>))
(define-class <cat> (<animal>))
(define-method (speak (a <animal>)) 'noise)
(define-method (speak (d <dog>)) 'woof)
(define (call-all g xs) (map (lambda (x) (g x)) xs))
(define (repeat n thunk) (let lp ((i 1) (r (thunk))) (if (= i n) r (lp (+ i 1) (thunk)))))
(display (repeat 50 (lambda () (call-all speak (list (make <dog>) (make <dog>)))))) (newline)
(display (repeat 50 (lambda () (call-all speak (list (make <dog>) (make <cat>) (make <animal>)))))) (newline)
(define many (map (lambda (i) (make-class (list <animal>) '() #:name 'many)) (iota 12)))
(display (repeat 50 (lambda () (call-all speak (map make many))))) (newline)
(define-method (speak (c <cat>)) 'meow)
(display (repeat 50 (lambda () (call-all speak (list (make <dog>) (make <cat>)))))) (newline)
(define-generic speak2)
(define-method (speak2 (d <dog>)) 'woof2)
(define-method (speak2 (c <cat>)) 'meow2)
(display (repeat 50 (lambda () (call-all speak2 (list (make <dog>) (make <cat>)))))) (newline)
(define (twice x) (* 2 x))
(define twice* (make-procedure-with-setter twice (lambda (x v) v)))
(display (repeat 50 (lambda () (call-all twice* '(1 2 3))))) (newline)
(define-method (speak (x <top>)) 'thing)
(display (repeat 50 (lambda () (call-all speak (list (make <dog>) 5 "x" (make <cat>)))))) (newline)
