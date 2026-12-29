;;; bundle.scm -- `tera bundle': a program as one file that runs where
;;; there is no Teramim.  This finds out which modules the program uses;
;;; the file is written by rvm/src/interp/bundle.rs.
;;;
;;; Nothing of the program runs for that: its files are read.  A module
;;; that is only named by data the program makes is not found, and is
;;; given with `-m'.
(define-module (teramim bundle)
  #:use-module (ice-9 format)
  #:use-module (ice-9 ftw)
  #:use-module (ice-9 match)
  #:use-module (ice-9 textual-ports)
  #:use-module (rvm imports)
  #:use-module (srfi srfi-1)
  #:export (bundle))

(define usage
  "usage: tera bundle [OPTION...] PROGRAM
Make one file that runs PROGRAM on a machine without Teramim, of the same
system and processor.
  -o FILE      the file to make (PROGRAM without its extension)
  -L DIR       a directory of the program's modules, as for `tera'
  -e FUNCTION  call FUNCTION with the command line, as `tera -e' does
               (a `-e' in the `#!' lines of PROGRAM counts too)
  -m MODULE    take MODULE too, such as \"(web server)\": one that the program
               names only while it runs
  -a PATH      take a file or a directory that the program reads.  PATH is
               below PROGRAM's directory and keeps its place there.
")

(define (fail . strings)
  (format (current-error-port) "tera bundle: ~a~%" (string-concatenate strings))
  (exit 2))

(define (module-file name)
  (let ((file (%search-load-path (string-join (map symbol->string name) "/"))))
    (and file (%rvm-module-file? file) (canonicalize-path file))))

(define (library-file? file)
  (not (%rvm-live-file file)))

;; What only compiles or debugs.  Teramim's library names it in places
;; that a program most often does not reach, and it is most of the library.
(define (compiler? name)
  (match name
    (((or 'language 'rvm) . _) #t)
    (('system 'repl . _) #t)
    (('system (or 'base 'vm) (or 'compile 'loader)) #t)
    (_ #f)))

;; The files of what FILES import, and those: first a file, then its
;; imports.  NAMES gives the names of the modules a file needs.
(define (closure files names)
  (let lp ((files files) (seen '()))
    (match files
      (() (reverse seen))
      ((file . rest)
       (if (member file seen)
           (lp rest seen)
           (lp (append (filter-map module-file (names file)) rest) (cons file seen)))))))

(define (imports file)
  (call-with-values (lambda () (file-imports file)) (lambda (imports mentions) imports)))
(define (mentions file)
  (append (call-with-values (lambda () (file-imports file)) (lambda (imports mentions) mentions))
          (file-autoloads file)
          (file-lists file)
          (append-map members (file-families file))))

;; The names of the modules whose names are those of FAMILY and one more.
(define (members family)
  (define below (string-join (map symbol->string family) "/"))
  (append-map
   (lambda (dir)
     (filter-map (lambda (file)
                   (and (string-suffix? ".scm" file)
                        (append family (list (string->symbol (string-drop-right file 4))))))
                 (or (scandir (string-append dir "/" below)) '())))
   %load-path))

;; The files that are loaded with PROGRAM, and those that it may load later.
(define (needed program modules)
  (define first (closure (cons program modules) imports))
  (define (own files) (remove library-file? files))
  (define boot (map canonicalize-path (%rvm-boot-files)))
  ;; The program's own files name what they need.  What they name and does
  ;; not exist is not a module's name, or an error of the program.
  (define named (append-map mentions (own (closure first (lambda (f) (append (imports f) (mentions f)))))))
  ;; (A library that imports the compiler itself runs it.)
  (define compiles?
    (or (any compiler? (append named (map file-module modules)))
        (member '(system base compile) (append-map imports first))))
  (define (more file)
    (append (imports file)
            (if (or compiles? (not (library-file? file)))
                (mentions file)
                (remove compiler? (mentions file)))))
  (define evaluator (map %search-load-path '("rvm/memoize" "ice-9/eval")))
  (define later
    (closure (append first boot (map canonicalize-path evaluator)
                     (if compiles? (map canonicalize-path (%rvm-compiler-files)) '()))
             more))
  (values (delete program first)
          (lset-difference equal? later first boot)))

(define (file-module file)
  (match (call-with-input-file file read)
    ((_ (? list? name) . _) name)
    (_ '())))

;; The function that the `#!' lines of FILE name, as text, or #f.
(define (script-entry file)
  (define text (call-with-input-file file get-string-all #:guess-encoding #t))
  (and (string-prefix? "#!" text)
       (let* ((end (or (string-contains text "!#") 0))
              (at (string-contains text " -e " 0 end)))
         (and at (object->string (call-with-input-string (substring text (+ at 4) end) read))))))

;; The form that `-e' stands for (Guile's (ice-9 command-line)): NAME, the
;; `main' of a module, or an expression.  The program may have left another
;; module than (guile-user) the current one.
(define (entry-form text)
  (match (call-with-input-string text read)
    ((? symbol? name) `((@@ (guile-user) ,name) (command-line)))
    ((and exp ((or '@ '@@) _ _)) `(,exp (command-line)))
    (((? symbol? name) ...) `((@@ ,name main) (command-line)))
    (_ (fail "-e takes a function or a module, not " text))))

;; The files at PATH, a file or a directory below ROOT, each followed by its
;; name below ROOT.
(define (data path root)
  (define (name file)
    (if (string-prefix? root file)
        (substring file (string-length root))
        (fail path " is not below the directory of the program, " root)))
  (define file (false-if-exception (canonicalize-path path)))
  (unless file (fail "no such file: " path))
  (file-system-fold (const #t)
                    (lambda (file stat files) (cons* file (name file) files))
                    (lambda (dir stat files) files)
                    (lambda (dir stat files) files)
                    (lambda (path stat files) files)
                    (lambda (path stat errno files) (fail path ": " (strerror errno)))
                    '() file stat))

(define (without-extension file)
  (let ((base (basename file)))
    (match (string-rindex base #\.)
      ((or #f 0) (string-append base ".bundle"))
      (dot (substring base 0 dot)))))

(define (make program out entry modules paths)
  (define root (string-append (string-trim-right (dirname program) #\/) "/"))
  (define entry-file
    (and entry
         (let ((port (mkstemp "/tmp/tera-entry-XXXXXX")))
           (write (entry-form entry) port)
           (close-port port)
           (port-filename port))))
  (call-with-values (lambda () (needed program modules))
    (lambda (first later)
      (dynamic-wind
        (const #t)
        (lambda ()
          (let ((r (%rvm-write-bundle out program entry-file first later
                                      (append-map (lambda (path) (data path root)) paths))))
            (if (string? r) (%rvm-raise-written r))
            (for-each (lambda (w) (format (current-error-port) "tera bundle: warning: ~a~%" w)) r)
            (format #t "~a: ~a modules, ~,1f MB~%" out
                    (+ (length first) (length later))
                    (/ (stat:size (stat out)) 1e6))))
        (lambda () (if entry-file (delete-file entry-file)))))))

(define (bundle args)
  (let lp ((args args) (program #f) (out #f) (entry #f) (path '()) (modules '()) (paths '()))
    (match args
      (((or "-h" "--help") . _) (display usage) 0)
      (("-o" file . rest) (lp rest program file entry path modules paths))
      (("-e" text . rest) (lp rest program out text path modules paths))
      (("-L" dir . rest) (lp rest program out entry (cons dir path) modules paths))
      (("-m" name . rest) (lp rest program out entry path (cons name modules) paths))
      (("-a" file . rest) (lp rest program out entry path modules (cons file paths)))
      (((? (lambda (a) (string-prefix? "-" a)) option) . _)
       (fail "unknown option, or one without its value: " option "\n" usage))
      ((file . rest)
       (if program (fail "one program at a time\n" usage))
       (lp rest file out entry path modules paths))
      (()
       (unless program (fail "no program\n" usage))
       (when (or (not (file-exists? program)) (file-is-directory? program))
         (fail "no such file: " program))
       (set! %load-path (append (reverse path) %load-path))
       (let ((program (canonicalize-path program)))
         (make program
               (or out (without-extension program))
               (or entry (script-entry program))
               (map (lambda (text)
                      (or (match (call-with-input-string text read)
                            (((? symbol? name) ...) (module-file name))
                            (_ #f))
                          (fail "no such module: " text)))
                    modules)
               paths))
       0))))
