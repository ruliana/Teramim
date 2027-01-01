;;; (teramim errors) -- what an uncaught error prints.
;;;
;;; The report says what went wrong in the program's own terms: the
;;; source as it is written (line numbers, carets), the likely mistake
;;; behind the error, and the calls that led there.  To find the mistake
;;; it uses whatever it can get: the indentation of the source for paren
;;; errors, the shape of the expression that failed, the names that are
;;; defined in the module, the file and the installed modules for an
;;; unbound variable.  Guesses are worded as guesses.
;;;
;;; Loaded when the first uncaught error is printed (kernel.scm,
;;; `%rvm-print-error'); if the report itself fails, the kernel prints
;;; the error as Guile does.

(define-module (teramim errors)
  #:use-module (srfi srfi-1)
  #:use-module (ice-9 match)
  #:use-module (system vm frame)
  #:export (report-error report-stop report-place
            resolve-file
            own-frame-index
            lex lx-type lx-start lx-end lx-line lx-col lx-text matching-close
            text->lines col->index
            paren-diagnosis
            edit-distance similar-names module-names modules-exporting))

;;; ------------------------------------------------------------------
;;; Output

(define (color? port)
  (and (not (getenv "NO_COLOR"))
       (false-if-exception (isatty? port))))

;; Styles: ANSI codes when the port is a terminal.
(define *color* (make-parameter #f))
(define (paint style s)
  (if (*color*)
      (string-append "\x1b[" (case style
                               ((error) "1;31") ((note) "1;36") ((hint) "1;33")
                               ((gutter) "36") ((bold) "1") ((dim) "2") (else "0"))
                     "m" s "\x1b[0m")
      s))

(define (out port . strings) (for-each (lambda (s) (display s port)) strings))

;; A value as the report shows it: written, cut to one short line.
(define (show v)
  (let* ((s (catch #t (lambda () (call-with-output-string (lambda (p) (write v p))))
              (lambda _ "#<unprintable>")))
         (s (string-map (lambda (c) (if (char=? c #\newline) #\space c)) s)))
    (if (> (string-length s) 70)
        (string-append (substring s 0 66) " ...")
        s)))

(define (code s) (string-append "`" s "`"))

(define (plural n one many) (if (= n 1) one many))

;;; ------------------------------------------------------------------
;;; Source text

;; File name of a frame or an error: absolute, or found in the load path.
(define (resolve-file file)
  (and (string? file)
       (cond ((and (absolute-file-name? file) (file-exists? file)) file)
             ((file-exists? file) file)
             (else (%search-load-path file)))))

;; The texts read for this report, by file name; a fluid, since threads
;; report at the same time.  It starts with the code typed at the REPL,
;; whose files only the cache has.
(define text-cache (make-fluid '()))
(define (file-text file)
  (let ((f (if (assoc-ref (fluid-ref text-cache) file) file (resolve-file file))))
    (and f
         (or (assoc-ref (fluid-ref text-cache) f)
             (let ((t (false-if-exception
                       (call-with-input-file f
                         (lambda (p)
                           (set-port-encoding! p (or (false-if-exception (file-encoding p)) "UTF-8"))
                           (let lp ((acc '()))
                             (let ((c (read-char p)))
                               (cond ((eof-object? c) (list->string (reverse acc)))
                                     ;; Not a text: with -c, the program
                                     ;; that runs is tera itself.
                                     ((char=? c #\nul) #f)
                                     (else (lp (cons c acc)))))))))))
               (when t (fluid-set! text-cache (acons f t (fluid-ref text-cache))))
               t)))))

(define (text->lines text)
  (list->vector (string-split text #\newline)))

;; Columns are counted as Guile's ports count them (and the frames and
;; read errors report them): a tab moves to the next multiple of 8.
(define (next-col col c)
  (if (char=? c #\tab) (* 8 (1+ (quotient col 8))) (1+ col)))

(define (col->index line col)
  "The index in LINE of visual column COL."
  (let lp ((i 0) (v 0))
    (if (or (>= v col) (>= i (string-length line)))
        i
        (lp (1+ i) (next-col v (string-ref line i))))))

(define (index->col line idx)
  (let lp ((i 0) (v 0))
    (if (or (>= i idx) (>= i (string-length line)))
        (+ v (max 0 (- idx i)))
        (lp (1+ i) (next-col v (string-ref line i))))))

;;; ------------------------------------------------------------------
;;; Lexer: just enough of the reader to know where each paren, string
;;; and atom is.  A lexeme is #(TYPE START END LINE COL END-LINE): TYPE is
;;; open, close, atom, string, unclosed-string or unclosed-comment; START
;;; and END index the text; LINE (from 0) and COL (Guile's column) are
;;; where it starts, END-LINE the line it ends on.

(define (lx-type l) (vector-ref l 0))
(define (lx-start l) (vector-ref l 1))
(define (lx-end l) (vector-ref l 2))
(define (lx-line l) (vector-ref l 3))
(define (lx-col l) (vector-ref l 4))
(define (lx-end-line l) (vector-ref l 5))
(define (lx-text text l) (substring text (lx-start l) (lx-end l)))
;; The paren of an open or close lexeme (an open may start with #, #u8...).
(define (lx-paren text l) (string-ref text (1- (lx-end l))))

(define (delimiter? c)
  (or (char-whitespace? c) (memv c '(#\( #\) #\[ #\] #\" #\;))))

(define (lex text)
  (define n (string-length text))
  (define i 0)
  (define line 0)
  (define col 0)
  (define acc '())
  (define (peek k) (and (< (+ i k) n) (string-ref text (+ i k))))
  ;; The reader's directive at AT: any other #! starts a comment.
  (define (directive at)
    (let ((name (substring text at (or (string-skip text (lambda (c) (or (char-alphabetic? c) (char-numeric? c) (char=? c #\-))) at) n))))
      (and (member name '("r6rs" "fold-case" "no-fold-case" "curly-infix" "curly-infix-and-bracket-lists"))
           name)))
  (define (bump!)
    (let ((c (string-ref text i)))
      (if (char=? c #\newline)
          (begin (set! line (1+ line)) (set! col 0))
          (set! col (next-col col c)))
      (set! i (1+ i))))
  (define (bump-n! k) (when (and (> k 0) (< i n)) (bump!) (bump-n! (1- k))))
  (define (emit! type start sline scol)
    (set! acc (cons (vector type start i sline scol line) acc)))
  (define (skip-atom!)
    (let lp () (when (and (< i n) (not (delimiter? (string-ref text i)))) (bump!) (lp))))
  (let loop ()
    (if (>= i n)
        (reverse acc)
        (let ((c (string-ref text i)) (start i) (sline line) (scol col))
          (cond
           ((char-whitespace? c) (bump!) (loop))
           ((char=? c #\;)
            (let lp () (when (and (< i n) (not (char=? (string-ref text i) #\newline))) (bump!) (lp)))
            (loop))
           ((and (char=? c #\#) (eqv? (peek 1) #\|))
            (bump-n! 2)
            (let lp ((depth 1))
              (cond ((>= i n) (emit! 'unclosed-comment start sline scol) (reverse acc))
                    ((and (eqv? (peek 0) #\|) (eqv? (peek 1) #\#))
                     (bump-n! 2) (if (= depth 1) (loop) (lp (1- depth))))
                    ((and (eqv? (peek 0) #\#) (eqv? (peek 1) #\|)) (bump-n! 2) (lp (1+ depth)))
                    (else (bump!) (lp depth)))))
           ((and (char=? c #\#) (eqv? (peek 1) #\!) (directive (+ i 2)))
            => (lambda (name) (bump-n! (+ 2 (string-length name))) (loop)))
           ((and (char=? c #\#) (eqv? (peek 1) #\!))
            (bump-n! 2)
            (let lp ()
              (cond ((>= i n) (emit! 'unclosed-comment start sline scol) (reverse acc))
                    ((and (eqv? (peek 0) #\!) (eqv? (peek 1) #\#)) (bump-n! 2) (loop))
                    (else (bump!) (lp)))))
           ((and (char=? c #\#) (eqv? (peek 1) #\;)) (bump-n! 2) (loop))
           ((and (char=? c #\#) (eqv? (peek 1) #\\))
            (bump-n! 3) (skip-atom!) (emit! 'atom start sline scol) (loop))
           ((and (char=? c #\#) (memv (peek 1) '(#\' #\` #\,)))
            (bump-n! 2) (when (eqv? (peek 0) #\@) (bump!)) (loop))
           ((and (char=? c #\#) (eqv? (peek 1) #\{)) ; #{a (symbol}#
            (bump-n! 2)
            (let lp ()
              (cond ((and (eqv? (peek 0) #\}) (eqv? (peek 1) #\#)) (bump-n! 2))
                    ((< i n) (bump-n! (if (eqv? (peek 0) #\\) 2 1)) (lp))))
            (emit! 'atom start sline scol)
            (loop))
           ((or (char=? c #\") (and (char=? c #\|) (memq 'r7rs-symbols (read-options))))
            (bump!)
            (let lp ()
              (cond ((>= i n) (emit! 'unclosed-string start sline scol) (reverse acc))
                    ((char=? (string-ref text i) #\\) (bump-n! 2) (lp))
                    ((char=? (string-ref text i) c)
                     (bump!) (emit! (if (char=? c #\") 'string 'atom) start sline scol) (loop))
                    (else (bump!) (lp)))))
           ((memv c '(#\( #\[)) (bump!) (emit! 'open start sline scol) (loop))
           ((memv c '(#\) #\])) (bump!) (emit! 'close start sline scol) (loop))
           ((memv c '(#\' #\` #\,))
            (bump!) (when (eqv? (peek 0) #\@) (bump!)) (loop))
           (else
            (skip-atom!)
            ;; #( #u8( #vu8( #2f64(: the open of a vector or array.
            (if (and (char=? c #\#) (< i n) (char=? (string-ref text i) #\())
                (begin (bump!) (emit! 'open start sline scol))
                (emit! 'atom start sline scol))
            (loop)))))))

(define (closer-of open-char)
  (case open-char ((#\[) #\]) (else #\))))

;;; ------------------------------------------------------------------
;;; Paren analysis.  The parens give the structure the reader sees; the
;;; indentation gives the structure the writer meant.  A line belongs
;;; inside every paren opened on an earlier line at a column left of its
;;; first character.  Where the two disagree is where the mistake
;;; probably is:
;;;  - late: a line starts at or left of the column of a paren that is
;;;    still open (opened on an earlier line): that paren should have
;;;    been closed before the line, a `)' is missing at the end of the
;;;    line before;
;;;  - early: a line starts right of the column of a paren that the line
;;;    before closed (and left of nothing still open there): it was meant
;;;    to be inside that paren, the line before has a `)' too many.
;;; Lines that start with a close paren say nothing about indentation.

;; The result: (END . EVENTS).  END is one of
;;   (ok)
;;   (eof OPEN-STACK)            innermost first
;;   (unmatched CLOSE LAST-TOP)  LAST-TOP: (OPEN . CLOSE) of the last
;;                               top-level form, or #f
;;   (mismatch OPEN CLOSE)
;;   (unclosed-string LEXEME) (unclosed-comment LEXEME)
;; EVENTS, in source order: (late LINE-FIRST-LEXEME PARENS) and
;; (early LINE-FIRST-LEXEME OPEN CLOSE), and the top-level forms:
;; (top OPEN CLOSE).
(define (analyze text lexemes)
  (let lp ((ls lexemes) (stack '()) (prev-end-line -1) (recent '()) (events '()) (last-top #f))
    (define (done end) (cons end (reverse events)))
    (if (null? ls)
        (done (if (null? stack) '(ok) (list 'eof stack)))
        (let* ((l (car ls))
               (first? (> (lx-line l) prev-end-line))
               (indent (lx-col l))
               (events
                (if (and first? (not (eq? (lx-type l) 'close)))
                    (let* ((late (filter (lambda (o) (and (< (lx-line o) (lx-line l))
                                                          (>= (lx-col o) indent)))
                                         stack))
                           (k (if (null? stack) -1 (lx-col (car stack))))
                           (early (filter (lambda (p) (let ((c (lx-col (car p))))
                                                        (and (> c k) (< c indent))))
                                          recent))
                           (events (if (null? late) events
                                       (cons (list 'late l late) events))))
                      (if (and (null? late) (pair? early))
                          ;; The paren with the rightmost column: the
                          ;; innermost the line was meant to be in.
                          (let ((p (fold (lambda (p best) (if (> (lx-col (car p)) (lx-col (car best))) p best))
                                         (car early) early)))
                            (cons (list 'early l (car p) (cdr p)) events))
                          events))
                    events))
               (recent (if first? '() recent))
               (next-end (max prev-end-line (lx-end-line l))))
          (case (lx-type l)
            ((open) (lp (cdr ls) (cons l stack) next-end recent events last-top))
            ((close)
             (cond
              ((null? stack) (done (list 'unmatched l last-top)))
              ((not (char=? (closer-of (lx-paren text (car stack))) (lx-paren text l)))
               (done (list 'mismatch (car stack) l)))
              (else
               (let* ((o (car stack))
                      (top? (null? (cdr stack))))
                 (lp (cdr ls) (cdr stack) next-end (cons (cons o l) recent)
                     (if top? (cons (list 'top o l) events) events)
                     (if top? (cons o l) last-top))))))
            ((unclosed-string) (done (list 'unclosed-string l)))
            ((unclosed-comment) (done (list 'unclosed-comment l)))
            (else (lp (cdr ls) stack next-end recent events last-top)))))))

;; A diagnosis: a title, marks on the source and notes.
;; A mark: (LINE COL WIDTH LABEL STYLE), LINE from 0.
(define (make-diag title marks notes) (list title marks notes))
(define diag-title car)
(define diag-marks cadr)
(define diag-notes caddr)

(define (mark l label . style)
  (list (lx-line l) (lx-col l) 1 label (if (pair? style) (car style) 'error)))

;; How a paren is named in a message: the start of its form as written.
(define (form-head text lines o)
  (let* ((line (vector-ref lines (lx-line o)))
         (from (col->index line (lx-col o)))
         (s (string-trim-right (substring line (min from (string-length line)))))
         ;; Up to the end of the form's first line, or a few words.
         (s (if (> (string-length s) 32) (string-append (substring s 0 28) " ...") s)))
    (code s)))

(define (pos l) (format #f "~a:~a" (1+ (lx-line l)) (1+ (lx-col l))))

;; The place right after the last lexeme that ends before line LINE.
(define (end-of-code-before lexemes lines line)
  (let ((l (fold (lambda (l best) (if (< (lx-end-line l) line) l best)) #f lexemes)))
    (and l
         (let* ((ln (lx-end-line l))
                (str (vector-ref lines ln))
                (line-start (- (lx-end l) (string-length (string-join (take (vector->list lines) ln) "\n"))
                               (if (> ln 0) 1 0))))
           (list ln (index->col str line-start))))))

(define (between? l from to)
  ;; Lexeme L starts within [FROM, TO] (lexemes or #f for open ends).
  (and (or (not from) (>= (lx-start l) (lx-start from)))
       (or (not to) (<= (lx-start l) (lx-start to)))))

;; Lines whose first lexeme is a symbol followed by others on the same
;; line, as a call written without its open paren: `* x x'.
(define (bare-call-lines text lexemes from to)
  (let lp ((ls lexemes) (prev-line -1) (acc '()))
    (if (null? ls)
        (reverse acc)
        (let* ((l (car ls))
               (first? (> (lx-line l) prev-line))
               (same-line (take-while (lambda (x) (and (= (lx-line x) (lx-line l))
                                                       (not (eq? (lx-type x) 'close))))
                                      ls))
               (acc (if (and first? (between? l from to)
                             (eq? (lx-type l) 'atom)
                             (>= (length same-line) 3)
                             (every (lambda (x) (memq (lx-type x) '(atom string))) same-line)
                             (let ((s (string->symbol (lx-text text l))))
                               (and (module-bound? (current-module) s)
                                    (procedure? (module-ref (current-module) s)))))
                        (cons (cons l (last same-line)) acc)
                        acc)))
          (lp (cdr ls) (max prev-line (lx-end-line l)) acc)))))

;; What the parens of TEXT say is wrong, and where; #f if they are fine.
(define (paren-diagnosis text)
  (let* ((lexemes (lex text))
         (lines (text->lines text))
         (r (analyze text lexemes))
         (end (car r))
         (events (cdr r)))
    (define (head o) (form-head text lines o))
    (define (in-range? e from to) (between? (cadr e) from to))
    (match end
      (('ok) #f)
      (('eof stack)
       (let* ((outer (last stack))
              (late (find (lambda (e) (and (eq? (car e) 'late) (in-range? e outer #f))) events))
              (title (if (= (length stack) 1)
                         (format #f "the file ends before ~a (line ~a) is closed"
                                 (head outer) (1+ (lx-line outer)))
                         (format #f "the file ends with ~a parens still open; the outermost is ~a (line ~a)"
                                 (length stack) (head outer) (1+ (lx-line outer))))))
         (if late
             (let* ((line-l (cadr late))
                    (o (last (caddr late)))
                    (n (length (caddr late)))
                    (at (end-of-code-before lexemes lines (lx-line line-l))))
               (make-diag
                (if at
                    (format #f "a `)` is probably missing at the end of line ~a" (1+ (car at)))
                    title)
                (append
                 (list (mark o (if (eq? o outer) "never closed" "opened here") 'note))
                 (if at
                     (list (list (car at) (cadr at) 1
                                 (format #f "probably missing ~a here"
                                         (if (= n 1) "`)`" (format #f "~a `)`" n)))
                                 'error))
                     '())
                 (list (mark line-l (format #f "indented as outside ~a" (head o)) 'note)))
                (list (format #f "likely cause: ~a (line ~a) ends before line ~a, by its indentation, \
but no `)` closes it there."
                              (head o) (1+ (lx-line o)) (1+ (lx-line line-l)))
                      (if (eq? o outer)
                          "the parens run to the end of the file instead."
                          (format #f "the `)` meant for it closes something else later, \
so ~a stays open to the end of the file, where the reader stopped." (head outer))))))
             (make-diag
              title
              (list (mark outer "never closed"))
              (list "the indentation gives no clue where it should end: \
check the closing parens of this form.")))))
      (('unmatched close last-top)
       (let* ((from (and last-top (car last-top)))
              (early (find (lambda (e) (and (eq? (car e) 'early) (in-range? e from close))) events))
              (bare (if (or early (not from)) '() (bare-call-lines text lexemes from close))))
         (cond
          (early
           (match early
             ((_ line-l o c)
              (make-diag
               "a `)` with nothing to close"
               (list (mark c (format #f "probably one `)` too many: this one closes ~a" (head o)) 'hint)
                     (mark line-l (format #f "but this line is indented as inside ~a" (head o)) 'note)
                     (mark close "nothing left to close here"))
               (list (format #f "likely cause: an extra `)` at the end of line ~a closes ~a (line ~a) too early."
                             (1+ (lx-line c)) (head o) (1+ (lx-line o))))))))
          ((pair? bare)
           (let ((b (car bare)))
             (make-diag
              "a `)` with nothing to close"
              (list (list (lx-line (car b)) (lx-col (car b))
                          (- (lx-end (cdr b)) (lx-start (car b)))
                          "this looks like a call without its `(`" 'hint)
                    (mark close "nothing left to close here"))
              (list (format #f "likely cause: a missing `(`: write (~a) on line ~a."
                            (substring text (lx-start (car b)) (lx-end (cdr b)))
                            (1+ (lx-line (car b))))))))
          (from
           (make-diag
            "a `)` with nothing to close"
            (list (mark from (format #f "~a starts here" (head from)) 'note)
                  (mark (cdr last-top) "and ends here" 'note)
                  (mark close "so this `)` is extra"))
            (list "likely cause: one `)` too many, here or earlier in this form.")))
          (else
           (make-diag "a `)` before any `(`" (list (mark close "nothing to close")) '())))))
      (('mismatch o c)
       (make-diag
        (format #f "`~a` closes a `~a`" (lx-paren text c) (lx-paren text o))
        (list (mark o "opened here" 'note)
              (mark c (format #f "expected `~a`" (closer-of (lx-paren text o)))))
        (list (format #f "`(` closes with `)`, `[` with `]`."))))
      (('unclosed-string l)
       ;; A string that runs over lines and holds a line that looks like
       ;; code: its closing quote is probably missing, and the reader
       ;; paired the quotes after it the wrong way.
       (let* ((suspect
               (find (lambda (s)
                       (and (eq? (lx-type s) 'string)
                            (> (lx-end-line s) (lx-line s))
                            (let ((inner (cdr (string-split (lx-text text s) #\newline))))
                              (any (lambda (ln) (string-prefix? "(" (string-trim ln))) inner))))
                     lexemes)))
         (if (and suspect (< (lx-start suspect) (lx-start l)))
             (make-diag
              "a string is never closed"
              (list (mark suspect "probably a `\"` missing in this string's first line" 'hint)
                    (mark l "the reader sees a string starting here that never ends" 'note))
              (list (format #f "likely cause: the string on line ~a has no closing quote, \
so the quotes after it pair up the wrong way." (1+ (lx-line suspect)))))
             (make-diag
              "a string is never closed"
              (list (mark l "this string never ends"))
              (list "a `\"` inside a string is written `\\\"`.")))))
      (('unclosed-comment l)
       (make-diag "a block comment is never closed"
                  (list (mark l "this comment never ends"))
                  (list "`#|` ends with `|#` (they nest); `#!` ends with `!#`."))))))

;;; ------------------------------------------------------------------
;;; Rendering a diagnosis

(define (render-marks port lines marks)
  (let* ((marks (sort marks (lambda (a b) (or (< (car a) (car b))
                                              (and (= (car a) (car b)) (< (cadr a) (cadr b)))))))
         (shown (delete-duplicates (map car marks)))
         ;; Lines between two shown lines, when the gap is small.
         (shown (let lp ((ls shown) (acc '()))
                  (match ls
                    ((a b . _) (lp (cdr ls) (append (reverse (if (<= (- b a) 3) (iota (- b a) a) (list a))) acc)))
                    ((a) (reverse (cons a acc)))
                    (() '()))))
         (width (string-length (number->string (1+ (apply max 0 shown)))))
         (gutter (lambda (s) (paint 'gutter (string-append (string-pad s width) " | ")))))
    (let lp ((ls shown) (prev #f))
      (unless (null? ls)
        (let* ((n (car ls))
               (line (if (< n (vector-length lines)) (vector-ref lines n) "")))
          (when (and prev (> n (1+ prev)))
            (out port (paint 'gutter (string-append (make-string width #\space) " ...")) "\n"))
          (out port (gutter (number->string (1+ n))) line "\n")
          (for-each
           (lambda (m)
             (match m
               ((_ col w label style)
                (let* ((idx (col->index line col))
                       (pad (string-map (lambda (c) (if (char=? c #\tab) #\tab #\space))
                                        (substring line 0 (min idx (string-length line)))))
                       (pad (string-append pad (make-string (max 0 (- col (index->col line idx))) #\space))))
                  (out port (gutter "") pad (paint style (string-append (make-string (max 1 w) #\^) " " label)) "\n")))))
           (filter (lambda (m) (and (= (car m) n) (list-ref m 3))) marks))
          (lp (cdr ls) n))))))

;; The title and the place ("FILE:LINE:COL, in `F'", or #f) of the last
;; diagnosis printed: what `report-error' returns.
(define summary (make-fluid #f))

(define (render-diag port file lines diag where)
  (fluid-set! summary (list (diag-title diag) where))
  (out port (paint 'error "error") (paint 'bold (string-append ": " (diag-title diag))) "\n")
  (when where (out port (paint 'gutter " --> ") where "\n"))
  (when (and lines (pair? (diag-marks diag)))
    (out port "\n")
    (render-marks port lines (diag-marks diag)))
  (unless (null? (diag-notes diag)) (out port "\n"))
  (for-each (lambda (n)
              (if (string-prefix? "likely cause: " n)
                  (out port (paint 'hint "likely cause") ": " (substring n 14) "\n")
                  (out port (paint 'note "note") ": " n "\n")))
            (diag-notes diag)))

;;; ------------------------------------------------------------------
;;; Frames

(define library-dirs
  (delay
    (filter-map
     (lambda (f)
       (let ((p (false-if-exception (canonicalize-path (%search-load-path f)))))
         (and p (string-append (dirname (dirname p)) "/"))))
     ;; Guile's own modules; Teramim's runtime/lib and runtime/modules.
     '("ice-9/boot-9.scm" "teramim/errors.scm" "rvm/lower.scm"))))
(define runtime-dir
  (delay (let ((p (false-if-exception (canonicalize-path (%search-load-path "teramim/errors.scm")))))
           (and p (string-append (dirname (dirname (dirname p))) "/")))))

(define (library-file? file)
  (let ((f (or (assoc-ref (fluid-ref text-cache) file)
               (false-if-exception (canonicalize-path (resolve-file file))))))
    (or (not f)
        (any (lambda (d) (string-prefix? d f))
             (let ((r (force runtime-dir))) (if r (cons r (force library-dirs)) (force library-dirs)))))))

;; A frame as the report uses it: #(FRAME FILE LINE COL NAME USER?).
(define (frame-info f)
  (let* ((src (false-if-exception (frame-source f)))
         (file (and (pair? src) (cadr src)))
         (name (false-if-exception (frame-procedure-name f))))
    (if (and file (not (library-file? file)))
        (vector f file (caddr src) (cdddr src) name #t)
        ;; A procedure of the program running code that a library macro
        ;; expanded into it (`load'): the program's, with no line.
        (let ((pfile (false-if-exception
                      (let* ((pdi ((@ (system vm debug) find-program-debug-info) (frame-instruction-pointer f)))
                             (src (and pdi ((@ (system vm debug) find-source-for-addr)
                                            ((@ (system vm debug) program-debug-info-addr) pdi)))))
                        (and src ((@ (system vm debug) source-file) src))))))
          (if (and pfile (not (library-file? pfile)))
              (vector f pfile #f #f name #t)
              (vector f file (and file (caddr src)) (and file (cdddr src)) name #f))))))
(define (fi-frame x) (vector-ref x 0))
(define (fi-file x) (vector-ref x 1))
(define (fi-line x) (vector-ref x 2))
(define (fi-col x) (vector-ref x 3))
(define (fi-name x) (vector-ref x 4))
(define (fi-user? x) (vector-ref x 5))

;; The frames of STACK, innermost first.  A stack overflow leaves
;; millions: the innermost and outermost ones are kept, and a gap entry
;; counts the frames between.
(define inner-frames 2000)
(define outer-frames 200)
(define (stack-frames stack)
  (define (infos from to)
    (let lp ((i from) (acc '()))
      (if (>= i to) (reverse acc) (lp (1+ i) (cons (frame-info (stack-ref stack i)) acc)))))
  (if stack
      (let ((n (stack-length stack)))
        (if (<= n (+ inner-frames outer-frames))
            (infos 0 n)
            (append (infos 0 inner-frames)
                    (list (gap-info (- n inner-frames outer-frames)))
                    (infos (- n outer-frames) n))))
      '()))

;; The index in STACK of the innermost frame of the program's own code (0
;; when there is none).  TYPED is what `report-error' takes.
(define (own-frame-index stack typed)
  (with-fluids ((text-cache typed))
    (own-index (stack-frames stack))))
(define (own-index frames)
  ;; Code read from a pipe has lines and no file.
  (define (no-file? fi)
    (match (and (fi-frame fi) (false-if-exception (frame-source (fi-frame fi))))
      ((_ #f . _) #t)
      (_ #f)))
  (or (list-index (lambda (fi) (or (fi-user? fi) (no-file? fi))) frames) 0))

;; The place of N frames left out: no file, not the program's.
(define (gap-info n) (vector #f #f #f #f #f #f n))
(define (fi-gap x) (and (= (vector-length x) 7) (vector-ref x 6)))

(define (where-string file line col name)
  (string-append (or file "?")
                 (if line (string-append ":" (number->string (1+ line)) ":" (number->string (1+ col))) "")
                 (if name (string-append ", in " (code (symbol->string* name))) "")))
(define (symbol->string* x) (if (symbol? x) (symbol->string x) (show x)))

;; The calls that led to the error, outermost first, from the outermost
;; frame of the program's own code (the frames outside it are the
;; runtime starting the program).  Repeats are counted, not listed.
(define (render-backtrace port frames location)
  (let* ((outer (find-tail fi-user? (reverse frames)))
         (frames (if outer outer '()))
         ;; Innermost last.  The error's own place is shown below; the
         ;; frames inside it are the runtime's, or named in the message.
         (frames (cond ((and location (memq location frames))
                        => (lambda (tail) (drop-right frames (length tail))))
                       (else frames)))
         (frames (let lp ((fs frames) (acc '()))
                   (match fs
                     (() (reverse acc))
                     ((f . rest)
                      (let* ((same? (lambda (g) (and (not (fi-gap f)) (not (fi-gap g))
                                                     (equal? (fi-file g) (fi-file f))
                                                     (equal? (fi-line g) (fi-line f))
                                                     (equal? (fi-col g) (fi-col f)))))
                             (run (take-while same? rest)))
                        (lp (drop rest (length run)) (cons (cons f (length run)) acc)))))))
         ;; A run of library frames is one line, with the names it has.
         (frames (let lp ((fs frames) (acc '()))
                   (match fs
                     (() (reverse acc))
                     (((f . n) . rest)
                      (if (or (fi-user? f) (fi-gap f))
                          (lp rest (cons (cons f n) acc))
                          (let* ((run (take-while (lambda (x) (not (or (fi-user? (car x)) (fi-gap (car x))))) fs))
                                 (names (delete-duplicates (filter-map (lambda (x) (fi-name (car x))) run))))
                            (lp (drop fs (length run)) (cons (cons 'library names) acc)))))))))
    (unless (null? frames)
      (out port (paint 'bold "called from") " (outermost first):\n")
      (let* ((n (length frames))
             (frames (if (> n 24)
                         (append (take frames 8) (list (cons #f (- n 20))) (take-right frames 12))
                         frames)))
        (for-each
         (lambda (f+n)
           (let ((f (car f+n)) (n (cdr f+n)))
             (cond
              ((not f) (out port (paint 'dim (format #f "  ... ~a more calls ...\n" n))))
              ((and (vector? f) (fi-gap f))
               (out port (paint 'dim (format #f "  ... ~a more calls ...\n" (thousands (fi-gap f))))))
              ((eq? f 'library)
               (out port (paint 'dim (string-append
                                      "  (library code"
                                      (if (null? n) ""
                                          (string-append ": " (string-join (map (lambda (x) (symbol->string* x)) n) " > ")))
                                      ")\n"))))
              ((fi-user? f)
               (out port "  " (where-string (fi-file f) (fi-line f) (fi-col f) (fi-name f)) "\n")
               (let ((s (and (fi-line f) (call-text (fi-file f) (fi-line f) (fi-col f)))))
                 (when s
                   (out port "      " (paint 'dim (if (> (string-length s) 72) (string-append (substring s 0 68) " ...") s)) "\n"))))
              (else #f))
             (when (and (integer? n) (> n 0))
               (out port (paint 'dim (format #f "      (the same call ~a more ~a: a recursion?)\n"
                                             n (plural n "time" "times")))))))
         frames))
      (out port "\n"))))

;; The source of the call at LINE:COL as written: to its close paren if
;; that is on the same line, else to the end of the line.
(define (call-text file line col)
  (let* ((text (file-text file))
         (lexemes (and text (lex text)))
         (o (and lexemes (lexeme-at lexemes line col)))
         (c (and o (eq? (lx-type o) 'open) (matching-close lexemes o))))
    (cond ((and c (= (lx-line c) line)) (substring text (lx-start o) (lx-end c)))
          (o (let ((ln (vector-ref (text->lines text) line)))
               (string-trim-both (substring ln (min (string-length ln) (col->index ln col))))))
          (else #f))))

;;; ------------------------------------------------------------------
;;; The expression at a place in the source.

;; The lexeme that starts at LINE:COL, and the source's lexemes.
(define (lexeme-at lexemes line col)
  (find (lambda (l) (and (= (lx-line l) line) (= (lx-col l) col))) lexemes))

;; The elements of the list that opens at lexeme O: (FIRST . LAST)
;; lexeme pairs, in order.
(define (list-elements lexemes o)
  (let lp ((ls (cdr (memq o lexemes))) (depth 0) (start #f) (acc '()))
    (if (null? ls)
        (reverse acc)
        (let ((l (car ls)))
          (case (lx-type l)
            ((open) (lp (cdr ls) (1+ depth) (if (= depth 0) l start) acc))
            ((close) (cond ((= depth 0) (reverse acc))
                           ((= depth 1) (lp (cdr ls) 0 #f (cons (cons start l) acc)))
                           (else (lp (cdr ls) (1- depth) start acc))))
            (else (if (= depth 0)
                      (lp (cdr ls) 0 #f (cons (cons l l) acc))
                      (lp (cdr ls) depth start acc))))))))

;; The close lexeme of the list that opens at O.
(define (matching-close lexemes o)
  (let lp ((ls (cdr (memq o lexemes))) (depth 0))
    (cond ((null? ls) #f)
          ((eq? (lx-type (car ls)) 'open) (lp (cdr ls) (1+ depth)))
          ((eq? (lx-type (car ls)) 'close) (if (= depth 0) (car ls) (lp (cdr ls) (1- depth))))
          (else (lp (cdr ls) depth)))))

;; The source of the expression at LINE:COL of FILE: an alist with text,
;; lines, lexemes, the expression's open lexeme and its elements; or #f.
(define (expression-at file line col)
  (let ((text (and file (file-text file))))
    (and text
         (let ((lexemes (lex text)))
           (expression-of text lexemes (lexeme-at lexemes line col))))))

(define (expression-of text lexemes o)
  `((text . ,text) (lines . ,(text->lines text)) (lexemes . ,lexemes)
    (open . ,(and o (eq? (lx-type o) 'open) o))
    (atom . ,(and o (not (eq? (lx-type o) 'open)) o))
    (elements . ,(if (and o (eq? (lx-type o) 'open)) (list-elements lexemes o) '()))))

;; The open lexeme of the first list in the source that reads as FORM.
(define (locate-form text lexemes form)
  (and (pair? form) (symbol? (car form))
       (let ((head (symbol->string (car form)))
             (n (length+ form)))
         (find (lambda (o)
                 (and (eq? (lx-type o) 'open)
                      (let ((els (list-elements lexemes o)))
                        (and n (= (length els) n)
                             (eq? (caar els) (cdar els))
                             (string=? (lx-text text (caar els)) head)
                             (let ((c (matching-close lexemes o)))
                               (and c (equal? (false-if-exception
                                               (call-with-input-string (substring text (lx-start o) (lx-end c)) read))
                                              form)))))))
               lexemes))))

(define (span-text text el) (substring text (lx-start (car el)) (lx-end (cdr el))))
(define (span-width el)
  (if (= (lx-line (car el)) (lx-end-line (cdr el)))
      (- (lx-end (cdr el)) (lx-start (car el)))
      1))
(define (span-mark el label style)
  (list (lx-line (car el)) (lx-col (car el)) (span-width el) label style))

;; Marks that show the lines of the expression (up to N), without carets.
(define (form-lines ex n)
  (let* ((o (assq-ref ex 'open))
         (c (and o (matching-close (assq-ref ex 'lexemes) o))))
    (if c
        (map (lambda (ln) (list ln 0 0 #f 'dim))
             (iota (min n (1+ (- (lx-end-line c) (lx-line o)))) (lx-line o)))
        '())))

;; Marks for the expression itself: underlined when it is on one line.
(define (expression-mark ex label)
  (let ((o (assq-ref ex 'open)) (a (assq-ref ex 'atom)))
    (cond (o (let ((c (matching-close (assq-ref ex 'lexemes) o)))
               (span-mark (cons o (or c o)) label 'error)))
          (a (span-mark (cons a a) label 'error))
          (else #f))))

(define (head-text ex)
  (let ((els (assq-ref ex 'elements)))
    (and (pair? els) (eq? (car (car els)) (cdr (car els)))
         (span-text (assq-ref ex 'text) (car els)))))

;; The values of the frame's variables, by name.
(define (frame-values fi)
  (or (and (fi-frame fi) (false-if-exception
       (filter-map (lambda (b)
                     (let ((v (false-if-exception (binding-ref b))))
                       (and (not (unspecified? v)) (cons (binding-name b) v))))
                   (frame-bindings (fi-frame fi)))))
      '()))

;;; ------------------------------------------------------------------
;;; Likely causes of a bad value

(define lookup-procedures
  '(assoc assq assv member memq memv hash-ref hashq-ref hashv-ref hash-get-handle
    string-index string-rindex string-contains find find-tail list-index
    assoc-ref assq-ref assv-ref string->number getenv vector-index false-if-exception
    char-set-index))

(define* (value-hints value expected arg-text #:optional text)
  (let ((arg-head (and arg-text (string-prefix? "(" arg-text)
                       (let ((s (string-trim (substring arg-text 1))))
                         (string->symbol (car (string-split (string-append s " ") #\space)))))))
    (filter
     identity
     (list
      (and (null? value) (member expected '("pair" "list" "non-empty list"))
           "the list is empty: the code went past its end, or a `null?` check is missing before `car`/`cdr`.")
      (and (eq? value #f)
           (cond
            ((and arg-head (memq arg-head lookup-procedures))
             (format #f "likely cause: ~a returns #f when it finds nothing, and here it found nothing."
                     (code (symbol->string arg-head))))
            ((and text (pair? (lookups-in text)))
             (let ((ls (lookups-in text)))
               (format #f "likely cause: a lookup that found nothing. In this file, ~a can return #f."
                       (string-join (map (lambda (x) (format #f "~a (line ~a)" (code (symbol->string (car x))) (1+ (cdr x))))
                                         (take ls (min 3 (length ls))))
                                    ", "))))
            (else "#f is what lookups (assoc, member, hash-ref, string-index, find ...) return when they find nothing.")))
      (and (unspecified? value)
           (format #f "this value is what an expression with no useful result returns: \
~a, ~a, ~a, ~a, or an `if` without an else branch whose test was false."
                   (code "display") (code "set!") (code "for-each") (code "hash-set!")))
      (and (string? value) (member expected '("number" "integer" "exact integer" "real number"))
           (format #f "a string is not a number: convert it with ~a." (code "string->number")))
      (and (char? value) (member expected '("number" "integer" "exact integer"))
           (format #f "a character is not a number: convert it with ~a." (code "char->integer")))
      (and (symbol? value) (equal? expected "string")
           (format #f "a symbol is not a string: convert it with ~a." (code "symbol->string")))
      (and (number? value) (equal? expected "string")
           (format #f "a number is not a string: convert it with ~a." (code "number->string")))
      (and (string? value) (equal? expected "symbol")
           (format #f "a string is not a symbol: convert it with ~a." (code "string->symbol")))
      (and (vector? value) (member expected '("pair" "list"))
           (format #f "a vector is not a list: use ~a, or convert it with ~a." (code "vector-ref") (code "vector->list")))
      (and (pair? value) (equal? expected "vector")
           (format #f "a list is not a vector: use ~a, or convert it with ~a." (code "list-ref") (code "list->vector")))
      (and (procedure? value) expected (not (equal? expected "procedure"))
           "a procedure, not what it returns: are the parentheses that call it missing?")))))

;;; ------------------------------------------------------------------
;;; Unbound variables

;; Damerau-Levenshtein distance; past LIMIT it may be any number past it.
(define (edit-distance a b limit)
  (let ((n (string-length a)) (m (string-length b)))
    (if (> (abs (- n m)) limit)
        (1+ limit)
        (let ((d (make-array 0 (1+ n) (1+ m))))
          (do ((i 0 (1+ i))) ((> i n)) (array-set! d i i 0))
          (do ((j 0 (1+ j))) ((> j m)) (array-set! d j 0 j))
          (do ((i 1 (1+ i))) ((> i n))
            (do ((j 1 (1+ j))) ((> j m))
              (let* ((cost (if (char=? (string-ref a (1- i)) (string-ref b (1- j))) 0 1))
                     (v (min (1+ (array-ref d (1- i) j))
                             (1+ (array-ref d i (1- j)))
                             (+ cost (array-ref d (1- i) (1- j)))))
                     (v (if (and (> i 1) (> j 1)
                                 (char=? (string-ref a (1- i)) (string-ref b (- j 2)))
                                 (char=? (string-ref a (- i 2)) (string-ref b (1- j))))
                            (min v (+ cost (array-ref d (- i 2) (- j 2))))
                            v)))
                (array-set! d v i j))))
          (array-ref d n m)))))

(define (module-names mod)
  (let ((names '()))
    (for-each (lambda (m)
                (false-if-exception
                 (module-for-each (lambda (sym var) (set! names (cons sym names))) m)))
              (cons mod (module-uses mod)))
    names))

(define (identifier-text? s)
  (and (> (string-length s) 0)
       (not (string->number s))
       (not (memv (string-ref s 0) '(#\# #\" #\: #\|)))))

;; Names close to NAME, nearest first.
(define (similar-names name candidates)
  (let* ((s (symbol->string name))
         (limit (cond ((<= (string-length s) 4) 1) ((<= (string-length s) 8) 2) (else 3)))
         (scored (filter-map
                  (lambda (c)
                    (let ((cs (symbol->string c)))
                      (and (not (eq? c name))
                           ;; Runtime internals (%print) are no suggestion.
                           (or (not (string-prefix? "%" cs)) (string-prefix? "%" s))
                           (let ((d (if (string-ci=? cs s) 0 (edit-distance s cs limit))))
                             (and (<= d limit) (cons d c))))))
                  (delete-duplicates candidates eq?))))
    ;; Only the nearest: a farther name is noise next to a near one.
    (let* ((best (and (pair? scored) (apply min (map car scored))))
           (near (filter (lambda (x) (= (car x) best)) scored)))
      (map cdr (take near (min 3 (length near)))))))

;; Names Schemers from other languages reach for, and what to write.
(define other-language-names
  '((print . "display (or write, or format)") (println . "display then newline")
    (printf . "format #t") (puts . "display then newline") (echo . "display")
    (len . "length, string-length or vector-length") (strlen . "string-length")
    (size . "length, string-length or vector-length") (count . "length (count is srfi-1's)")
    (null . "'() (the empty list)") (nil . "'() (the empty list) or #f") (None . "#f")
    (true . "#t") (false . "#f") (True . "#t") (False . "#f")
    (elif . "cond") (elsif . "cond") (else . "else, which only means something inside cond and case")
    (return . "nothing: the value of the last expression is the result (let/ec escapes early)")
    (fn . "lambda") (func . "lambda") (function . "lambda") (def . "define") (defun . "define")
    (concat . "string-append or append") (str . "string-append, or number->string")
    (substr . "substring") (split . "string-split") (join . "string-join")
    (foreach . "for-each") (nth . "list-ref") (head . "car") (tail . "cdr")
    (push . "cons") (to-string . "object->string") (tostring . "object->string")
    (println! . "display then newline") (assert . "assert, from (rnrs base)")))

;; Definitions in the file: (NAME LINE DEPTH KIND) with KIND define or
;; parameter; DEPTH is how deep in parens the definition is.
(define (file-definitions text lexemes)
  (let lp ((ls lexemes) (depth 0) (acc '()))
    (if (null? ls)
        acc
        (let ((l (car ls)))
          (case (lx-type l)
            ((open)
             (let* ((els (list-elements lexemes l))
                    (head (and (pair? els) (eq? (caar els) (cdar els)) (lx-text text (caar els))))
                    (atoms (lambda (el) ; the symbols of an element that is a list of symbols
                             (if (eq? (car el) (cdr el))
                                 '()
                                 (filter-map (lambda (x) (and (eq? (car x) (cdr x)) (car x)))
                                             (list-elements lexemes (car el))))))
                    (def (lambda (x kind) (list (string->symbol (lx-text text x)) (lx-line x) depth kind)))
                    (found
                     (cond
                      ((not head) '())
                      ((member head '("define" "define*" "define-public" "define-syntax" "define-macro"
                                      "define-syntax-rule" "define-record-type" "define-values"))
                       (if (< (length els) 2)
                           '()
                           (let ((target (cadr els)))
                             (if (eq? (car target) (cdr target))
                                 (list (def (car target) 'define))
                                 (let ((names (atoms target)))
                                   (if (null? names) '()
                                       (cons (def (car names) 'define)
                                             (map (lambda (x) (def x 'parameter)) (cdr names)))))))))
                      ((member head '("lambda" "lambda*"))
                       (if (< (length els) 2) '()
                           (map (lambda (x) (def x 'parameter)) (atoms (cadr els)))))
                      ((member head '("let" "let*" "letrec" "letrec*"))
                       (let ((bindings (and (>= (length els) 2)
                                            (if (and (eq? (car (cadr els)) (cdr (cadr els))) (>= (length els) 3))
                                                (caddr els) ; named let
                                                (cadr els)))))
                         (if (or (not bindings) (eq? (car bindings) (cdr bindings)))
                             '()
                             (filter-map (lambda (b)
                                           (and (not (eq? (car b) (cdr b)))
                                                (let ((inner (list-elements lexemes (car b))))
                                                  (and (pair? inner) (eq? (caar inner) (cdar inner))
                                                       (def (caar inner) 'parameter)))))
                                         (list-elements lexemes (car bindings))))))
                      (else '()))))
               (lp (cdr ls) (1+ depth) (append found acc))))
            ((close) (lp (cdr ls) (max 0 (1- depth)) acc))
            (else (lp (cdr ls) depth acc)))))))

(define (export-option? x)
  ;; #:export, or :export as older modules write it (a symbol here).
  (let ((s (cond ((keyword? x) (symbol->string (keyword->symbol x)))
                 ((symbol? x) (let ((s (symbol->string x)))
                                (and (string-prefix? ":" s) (substring s 1))))
                 (else #f))))
    (and s (member s '("export" "replace" "re-export" "export-syntax" "re-export-syntax")) #t)))

;; The modules among the installed ones that export NAME.
(define (modules-exporting name)
  (define found '())
  (define (scan-file f)
    (let ((form (false-if-exception
                 (call-with-input-file f (lambda (p) (read p))))))
      (match form
        (('define-module (? list? mod) . opts)
         (let lp ((opts opts))
           (match opts
             (((? export-option?) (? list? names) . rest)
              (when (any (lambda (x) (or (eq? x name) (and (pair? x) (eq? (cdr x) name)))) names)
                (set! found (cons mod found)))
              (lp rest))
             ((_ . rest) (lp rest))
             (_ #f))))
        (_ #f))))
  (define (walk dir depth)
    (let ((d (false-if-exception (opendir dir))))
      (when d
        (let lp ()
          (let ((e (readdir d)))
            (unless (eof-object? e)
              (let ((path (string-append dir "/" e)))
                (cond ((member e '("." "..")) #f)
                      ((string-suffix? ".scm" e) (scan-file path))
                      ((and (< depth 4) (eq? 'directory (false-if-exception (stat:type (stat path)))))
                       (walk path (1+ depth)))))
              (lp))))
        (closedir d))))
  (for-each (lambda (d) (walk (string-trim-right d #\/) 0))
            (delete-duplicates (force library-dirs)))
  ;; Short, standard names first: (srfi srfi-1) before (language ...).
  (let ((rank (lambda (m) (+ (length m)
                             (if (memq (car m) '(srfi ice-9 rnrs scheme)) 0 2)))))
    (sort (delete-duplicates found) (lambda (a b) (< (rank a) (rank b))))))

(define (unbound-hints name use-line text)
  (let* ((s (symbol->string name))
         (lexemes (and text (lex text)))
         (defs (if text (file-definitions text lexemes) '()))
         (file-ids (if text
                       (filter-map (lambda (l) (and (eq? (lx-type l) 'atom)
                                                    (identifier-text? (lx-text text l))
                                                    (string->symbol (lx-text text l))))
                                   lexemes)
                       '()))
         (mine (filter (lambda (d) (eq? (car d) name)) defs))
         (later (find (lambda (d) (and (eq? (cadr (cdddr d)) 'define) (= (caddr d) 0)
                                       use-line (> (cadr d) use-line)))
                      (map (lambda (d) (append d (list (cadddr d)))) mine)))
         (local (find (lambda (d) (or (eq? (cadddr d) 'parameter) (> (caddr d) 0))) mine))
         (similar (if (or later local (< (string-length s) 3))
                      '()
                      (similar-names name (append (module-names (current-module))
                                                  (map car defs) file-ids))))
         (other (assq name other-language-names))
         (modules (if (or later local) '() (modules-exporting name)))
         ;; An exact name in a module beats a name two edits away.
         (similar (if (and (pair? modules) (pair? similar)
                           (>= (edit-distance s (symbol->string (car similar)) 3) 2))
                      '()
                      similar)))
    (filter
     identity
     (list
      (and later
           (format #f "likely cause: ~a is defined at line ~a, below this use. Top-level code runs \
in order, so it does not exist yet when this line runs." (code s) (1+ (cadr later))))
      (and (not later) local
           (format #f "likely cause: ~a is ~a at line ~a, and only exists inside that form."
                   (code s) (if (eq? (cadddr local) 'parameter) "a local variable" "defined inside another form")
                   (1+ (cadr local))))
      (and (pair? similar)
           (format #f "likely cause: a typo. Did you mean ~a?"
                   (string-join (map (lambda (x) (code (symbol->string x))) similar) " or ")))
      (and (pair? modules)
           (format #f "likely cause: a missing import. ~a is in ~a: add (use-modules ~a)."
                   (code s)
                   (string-join (map (lambda (m) (show m)) (take modules (min 3 (length modules)))) ", ")
                   (show (car modules))))
      (and other (format #f "in Scheme, ~a is written ~a." (code s) (cdr other)))
      (and (string-index s #\.)
           "a `.` is part of a name in Scheme: there is no field or method access with `.`.")
      (and (string-suffix? ":" s)
           (format #f "~a is a symbol ending in `:`; a keyword is written #:~a."
                   (code s) (string-drop-right s 1)))))))

;;; ------------------------------------------------------------------
;;; Arity

;; The arguments alist of PROC, or of the procedure FRAME runs.
(define (arguments-alist proc frame)
  (or (and (procedure? proc)
           (false-if-exception ((@ (system vm program) program-arguments-alist) proc)))
      (and frame
           (false-if-exception
            ((@ (system vm debug) arity-arguments-alist)
             ((@ (system vm debug) find-program-arity) (frame-instruction-pointer frame)))))))

;; (HOW-MANY . "(PARAMS)") of an arguments alist.
(define (arity-text a)
  (and a
         (let* ((req (or (assq-ref a 'required) '()))
                (opt (or (assq-ref a 'optional) '()))
                (key (or (assq-ref a 'keyword) '()))
                (rest (assq-ref a 'rest))
                (n (length req)))
           (cons
            (cond ((or rest (pair? key)) (format #f "at least ~a ~a" n (plural n "argument" "arguments")))
                  ((pair? opt) (format #f "~a to ~a arguments" n (+ n (length opt))))
                  (else (format #f "~a ~a" n (plural n "argument" "arguments"))))
            (string-append
             "("
             (string-join
              (append (map symbol->string* req)
                      (if (pair? opt) (cons "#:optional" (map symbol->string* opt)) '())
                      (if (pair? key) (cons "#:key" (map (lambda (k) (symbol->string* (if (pair? k) (car k) k))) key)) '())
                      (if rest (list "." (symbol->string* rest)) '()))
              " ")
             ")")))))

;;; ------------------------------------------------------------------
;;; The report

(define (guile-message key args)
  ;; The message as Guile prints it, without the procedure's name.
  (let* ((s (catch #t (lambda () (call-with-output-string (lambda (p) (print-exception p #f key args))))
              (lambda _ (format #f "~s ~s" key args))))
         (s (string-trim-right s))
         (s (if (string-prefix? "In procedure " s)
                (let ((i (string-index s #\:)))
                  (if i (string-trim (substring s (1+ i))) s))
                s)))
    s))

(define (subr-name args)
  (and (pair? args) (or (string? (car args)) (symbol? (car args)))
       (if (symbol? (car args)) (symbol->string (car args)) (car args))))

(define (article s)
  (if (and (> (string-length s) 0) (memv (string-ref s 0) '(#\a #\e #\i #\o #\u)))
      (string-append "an " s)
      (string-append "a " s)))

;; What a primitive's arguments must be, where its message does not say.
(define (expected-of subr)
  (and subr
       (cond ((member subr '("+" "-" "*" "/" "<" ">" "<=" ">=" "=" "abs" "max" "min" "expt" "sqrt"
                             "exp" "log" "sin" "cos" "tan" "zero?" "positive?" "negative?" "1+" "1-"
                             "exact->inexact" "inexact->exact" "exact" "inexact" "floor" "ceiling"
                             "round" "truncate" "number->string"))
              "number")
             ((member subr '("quotient" "remainder" "modulo" "even?" "odd?" "gcd" "lcm"
                             "logand" "logior" "logxor" "ash"))
              "integer")
             (else #f))))

;; The lookups in TEXT that return #f when they find nothing, with the
;; line of their first use.
(define (lookups-in text)
  (let lp ((ls (lex text)) (prev #f) (acc '()))
    (if (null? ls)
        (reverse acc)
        (let* ((l (car ls))
               (name (and prev (eq? (lx-type prev) 'open) (eq? (lx-type l) 'atom)
                          (string->symbol (lx-text text l)))))
          (lp (cdr ls) l
              (if (and name (memq name lookup-procedures) (not (assq name acc)))
                  (acons name (lx-line l) acc)
                  acc))))))

;; The recursion of a stack overflow: (FRAME COUNT OF), the program's
;; call that is most often among the innermost OF frames (before the gap
;; of left-out frames), and how often; #f if no call repeats.
(define (recursion frames)
  (let* ((inner (filter fi-user? (take-while (lambda (f) (not (fi-gap f))) frames)))
         (place (lambda (f) (list (fi-file f) (fi-line f) (fi-col f))))
         (counts (fold (lambda (f acc)
                         (cond ((assoc (place f) acc) => (lambda (e) (set-car! (cdr e) (1+ (cadr e))) acc))
                               (else (cons (list (place f) 1 f) acc))))
                       '() inner))
         (top (and (pair? counts)
                   (fold (lambda (e best) (if (> (cadr e) (cadr best)) e best)) (car counts) counts))))
    (and top (> (cadr top) 1) (list (caddr top) (cadr top) (length inner)))))

(define (thousands n)
  (let lp ((s (number->string n)) (acc ""))
    (if (<= (string-length s) 3)
        (string-append s acc)
        (lp (substring s 0 (- (string-length s) 3))
            (string-append "," (substring s (- (string-length s) 3)) acc)))))

;; The title, marks, notes and place of a runtime error.
(define (runtime-diag key args frames)
  (let* ((users (filter fi-user? frames))
         (innermost (and (pair? frames) (car frames)))
         (subr (subr-name args))
         (fargs (and (>= (length args) 3) (caddr args)))
         (proc (and (eq? key 'wrong-number-of-args) (pair? fargs) (car fargs)))
         (proc-name (and proc (cond ((procedure? proc) (procedure-name proc))
                                    ((string? proc) (string->symbol proc))
                                    ((symbol? proc) proc)
                                    (else #f))))
         ;; The frame of the procedure called with the wrong number of
         ;; arguments: its arity check raised the error.
         (callee (and proc (pair? users)
                      proc-name (eq? (fi-name (car users)) proc-name)
                      (car users)))
         ;; The place: the innermost frame of the program's own code; for
         ;; a call with the wrong number of arguments, the call, not the
         ;; procedure called.
         ;; A stack overflow: the call the innermost frames repeat.
         (rec (and (eq? key 'stack-overflow) (recursion frames)))
         ;; An import of a module that is not there.
         (missing (match (cons key args)
                    (('misc-error _ "~A ~S" ("no code for module" (? pair? name)) . _) name)
                    (_ #f)))
         (loc (cond (rec (car rec))
                    ((and missing (import-place missing)))
                    ((pair? users)
                     (if (and callee (pair? (cdr users))) (cadr users) (car users)))
                    (else (error-call-place key args))))
         (ex (and loc (fi-line loc) (expression-at (fi-file loc) (fi-line loc) (fi-col loc))))
         (text (and ex (assq-ref ex 'text)))
         (els (if ex (assq-ref ex 'elements) '()))
         (head (and ex (head-text ex)))
         (vals (if loc (frame-values loc) '()))
         (inside (and loc innermost (not (eq? loc innermost)) (fi-name innermost)
                      (not (equal? (symbol->string* (fi-name innermost)) head))
                      (fi-name innermost))))
    (define (arg-el n) (and head subr (string=? head subr) (< n (length els)) (list-ref els n)))
    (define (el-text el) (span-text text el))
    ;; The program's variables the expression names, with their values.
    (define (value-notes)
      (if (not ex)
          '()
          (let ((names (filter-map (lambda (l) (and (eq? (lx-type l) 'atom)
                                                    (string->symbol (lx-text text l))))
                                   (let* ((o (assq-ref ex 'open))
                                          (c (and o (matching-close (assq-ref ex 'lexemes) o))))
                                     (if c
                                         (filter (lambda (l) (between? l o c)) (assq-ref ex 'lexemes))
                                         '())))))
            (filter-map (lambda (b) (and (memq (car b) names)
                                         (format #f "~a is ~a" (code (symbol->string (car b))) (show (cdr b)))))
                        (delete-duplicates vals (lambda (a b) (eq? (car a) (car b))))))))
    (define (result title marks notes)
      (list (make-diag title (filter identity marks) (append notes (value-notes))) loc))
    (case key
      ((wrong-type-arg)
       (match fargs
         (((? integer? pos) (? string? expected) value)
          (let ((el (arg-el pos)))
            (result
             (format #f "~a needs ~a as argument ~a, but got ~a" (code subr) (article expected) pos (show value))
             (list (and ex (not el) (expression-mark ex (if inside (format #f "the error is inside ~a, called here" (code (symbol->string* inside))) "here")))
                   (and el (span-mark el (format #f "this is ~a" (show value)) 'error)))
             (value-hints value expected (and el (el-text el)) text))))
         (((? integer? pos) value)
          (let ((el (arg-el pos))
                (expected (expected-of subr)))
            (result (if expected
                        (format #f "~a needs ~a as argument ~a, but got ~a" (code subr) (article expected) pos (show value))
                        (format #f "~a got a value of the wrong type as argument ~a: ~a" (code (or subr "?")) pos (show value)))
                    (list (and ex (not el) (expression-mark ex "here"))
                          (and el (span-mark el (format #f "this is ~a" (show value)) 'error)))
                    (value-hints value expected (and el (el-text el)) text))))
         ((value)
          (let ((apply? (and (pair? args) (string? (cadr args)) (string-prefix? "Wrong type to apply" (cadr args)))))
            (result (if apply?
                        (format #f "~a is not a procedure, but it is called as one" (show value))
                        (format #f "~a got a value of the wrong type: ~a" (code (or subr "?")) (show value)))
                    (list (and ex (pair? els) apply? (span-mark (car els) (format #f "this is ~a" (show value)) 'error))
                          (and ex (not (and apply? (pair? els))) (expression-mark ex "here")))
                    (if apply?
                        (filter identity
                                (list (and (pair? els) (not (eq? (caar els) (cdar els)))
                                           "the first element of a call is called: extra parentheses around an expression call its value.")
                                      (and (pair? els) (eq? (caar els) (cdar els))
                                           (or (number? value) (string? value) (boolean? value) (char? value))
                                           "a `(` before a value makes a call: to make a list write '(...) or (list ...).")))
                        '()))))
         (_ (result (guile-message key args) (list (and ex (expression-mark ex "here"))) '()))))
      ((out-of-range)
       (match fargs
         (((? integer? pos) value)
          (let ((el (arg-el pos)))
            (result
             (format #f "argument ~a of ~a is out of range: ~a" pos (code (or subr "?")) (show value))
             (list (and ex (not el) (expression-mark ex "here"))
                   (and el (span-mark el (format #f "this is ~a" (show value)) 'error)))
             (filter identity
                     (list (and (exact-integer? value) (>= value 0)
                                (let* ((seq-el (arg-el 1))
                                       (seq (and seq-el (eq? (car seq-el) (cdr seq-el))
                                                 (assq (string->symbol (el-text seq-el)) vals)))
                                       (n (and seq (let ((v (cdr seq)))
                                                     (cond ((vector? v) (vector-length v))
                                                           ((string? v) (string-length v))
                                                           ((list? v) (length v))
                                                           ((bytevector? v) (bytevector-length v))
                                                           (else #f))))))
                                  (cond ((and n (zero? n))
                                         (format #f "~a is empty: it has no index at all." (code (el-text seq-el))))
                                        (n (format #f "~a has ~a ~a: its indexes are 0 to ~a." (code (el-text seq-el))
                                                   n (plural n "element" "elements") (1- n)))
                                        (else "indexes count from 0: the last index is the length minus 1."))))
                           (and el (exact-integer? value)
                                (let ((t (el-text el)))
                                  (and (or (string-contains t "length") (string-contains t "size"))
                                       (format #f "likely cause: ~a is the length itself, one past the last index." t)))))))))
         (_ (result (guile-message key args) (list (and ex (expression-mark ex "here"))) '()))))
      ((unbound-variable)
       (let* ((name (and (pair? fargs) (car fargs)))
              (a (and ex name (assq-ref ex 'lexemes)
                      ;; The name in the expression.
                      (let* ((o (or (assq-ref ex 'open) (assq-ref ex 'atom)))
                             (c (if (eq? (lx-type o) 'open) (matching-close (assq-ref ex 'lexemes) o) o)))
                        (find (lambda (l) (and (eq? (lx-type l) 'atom) (between? l o c)
                                               (string=? (lx-text text l) (symbol->string* name))))
                              (assq-ref ex 'lexemes))))))
         (result (format #f "~a is not defined" (code (symbol->string* name)))
                 (list (cond (a (span-mark (cons a a) "not defined" 'error))
                             (ex (expression-mark ex "here"))
                             (else #f)))
                 (if (symbol? name) (unbound-hints name (and loc (fi-line loc)) text) '()))))
      ((wrong-number-of-args)
       (let* ((name proc-name)
              (ar (arity-text (arguments-alist proc (and callee (fi-frame callee)))))
              (call? (and head name (string=? head (symbol->string* name))))
              (passed (and call? (1- (length els)))))
         (result
          (cond ((and ar passed)
                 (format #f "~a takes ~a, but this call passes ~a" (code (symbol->string* name)) (car ar) passed))
                (ar (format #f "~a takes ~a, but was called with a different number" (code (symbol->string* name)) (car ar)))
                (name (format #f "~a was called with the wrong number of arguments" (code (symbol->string* name))))
                (else "a procedure was called with the wrong number of arguments"))
          (list (and ex (expression-mark ex "this call")))
          (filter identity
                  (list (and ar (format #f "~a is ~a~a" (code (symbol->string* name))
                                        (string-append "(" (symbol->string* name)
                                                       (let ((p (cdr ar))) (if (string=? p "()") "" (string-append " " (substring p 1 (1- (string-length p))))))
                                                       ")")
                                        (cond ((false-if-exception (procedure-source-place proc))
                                               => (lambda (src) (string-append ", defined at " src)))
                                              (callee (format #f ", defined at ~a:~a" (fi-file callee) (1+ (fi-line callee))))
                                              (else ""))))
                        (and passed ar (zero? passed)
                             (format #f "a procedure is called with its arguments inside the parens: (~a ARG ...)." (symbol->string* name))))))))
      ((numerical-overflow)
       (result (if (member subr '("/" "quotient" "remainder" "modulo" "floor/" "truncate/" "euclidean/"))
                   (format #f "division by zero in ~a" (code subr))
                   (guile-message key args))
               (list (and ex (expression-mark ex "here")))
               '()))
      ((system-error)
       (let* ((msg (guile-message key args))
              (file (match fargs ((_ (? string? f)) f) (_ #f)))
              (errno (match args ((_ _ _ ((? integer? e) . _)) e) (_ #f))))
         (result msg
                 (list (and ex (expression-mark ex "here")))
                 (if (and file (eqv? errno ENOENT))
                     (filter identity
                             (list (and (not (absolute-file-name? file))
                                        (format #f "a relative file name is found from the current directory, ~a."
                                                (getcwd)))
                                   (let* ((dir (if (string-index file #\/) (dirname file) "."))
                                          (base (basename file))
                                          (near (similar-files dir base)))
                                     (and (pair? near)
                                          (format #f "likely cause: a misspelled name; ~a has ~a."
                                                  (if (string=? dir ".") "the current directory" dir)
                                                  (string-join (map code near) ", "))))))
                     '()))))
      ((stack-overflow)
       (let ((depth (+ (length (remove fi-gap frames)) (apply + (filter-map fi-gap frames)))))
         (result (format #f "stack overflow, ~a calls deep" (thousands depth))
                 (list (and ex (expression-mark ex (if rec "this call recurses" "here"))))
                 (if rec
                     (match rec
                       ((f count of)
                        (list (format #f "likely cause: ~a calls itself again and again: ~a of the innermost ~a calls \
are this one, and the recursion never reaches a case that stops."
                                      (if (fi-name f) (code (symbol->string* (fi-name f))) "a procedure")
                                      count of)
                              "if the recursion is meant to be this deep, make it a loop: a call in tail \
position (the last thing a procedure does) uses no stack.")))
                     (list "likely cause: a recursion that never reaches its base case, or one too deep for the stack.")))))
      (else
       (if missing
           (result (format #f "there is no module ~a" (show missing))
                   (list (and ex (expression-mark ex "not found")))
                   (missing-module-hints missing (and loc (fi-file loc))))
           (result (guile-message key args) (list (and ex (expression-mark ex "here"))) '()))))))

;; A call (error "message" ...) whose frame a tail call replaced: found
;; by its message in the program's file.  A place as `frame-info' makes
;; it, with no frame.
(define (error-call-place key args)
  (match (cons key args)
    (('misc-error _ (? string? msg) fargs . _)
     (let* ((literal (if (and (string-prefix? "~A" msg) (pair? fargs))
                         (car fargs) ; (error "message:" irritant ...)
                         (let lp ((m msg))
                           (if (or (string-suffix? " ~S" m) (string-suffix? " ~A" m))
                               (lp (substring m 0 (- (string-length m) 3)))
                               m))))
            (file (false-if-exception (car (command-line))))
            (text (and file (file-text file))))
       (and text
            (let lp ((ls (lex text)) (prev #f) (prev2 #f))
              (cond ((null? ls) #f)
                    ((and (eq? (lx-type (car ls)) 'string)
                          prev prev2 (eq? (lx-type prev) 'atom) (eq? (lx-type prev2) 'open)
                          (member (lx-text text prev) '("error" "scm-error" "raise-exception"))
                          (equal? (false-if-exception (call-with-input-string (lx-text text (car ls)) read))
                                  literal))
                     (vector #f (resolve-file file) (lx-line prev2) (lx-col prev2) #f #t))
                    (else (lp (cdr ls) (car ls) prev)))))))
    (_ #f)))

;;; A module that is not there: (error "no code for module" NAME), from
;;; an import.  Nothing says which file has the import, so it is looked
;;; for in the program's file and in the files of the program it imports.

(define (list-text? text l)
  (and (eq? (lx-type l) 'open) (char=? (lx-paren text l) #\()))

;; The lists of names in TEXT, each as (NAMES . LEXEME).
(define (name-lists text)
  (define lexemes (lex text))
  (let lp ((ls lexemes) (acc '()))
    (if (null? ls)
        (reverse acc)
        (let ((close (and (list-text? text (car ls)) (matching-close ls (car ls)))))
          (let ((datum (and close
                            (false-if-exception
                             (call-with-input-string (span-text text (cons (car ls) close)) read)))))
            (lp (cdr ls)
                (if (and (pair? datum) (list? datum) (symbol? (car datum))
                         (every (lambda (x) (or (symbol? x) (exact-integer? x))) datum))
                    (acons datum (car ls) acc)
                    acc)))))))

(define (module-file-name name)
  (string-join (map (lambda (x) (format #f "~a" x)) name) "/"))

;; The place of the import of NAME, as `frame-info' makes it.
(define (import-place name)
  (let lp ((files (append (map car (fluid-ref text-cache))
                          (or (false-if-exception (list (car (command-line)))) '())))
           (seen '()))
    (match files
      (() #f)
      ((file . rest)
       (let ((text (and (not (member file seen)) (file-text file))))
         (if (not text)
             (lp rest seen)
             (let ((lists (name-lists text)))
               (cond ((assoc name lists)
                      => (lambda (found)
                           (let ((l (cdr found)))
                             (vector #f (resolve-file file) (lx-line l) (lx-col l) #f #t))))
                     (else
                      (lp (append rest
                                  (filter (lambda (f) (and f (not (library-file? f))))
                                          (map (lambda (x) (%search-load-path (module-file-name (car x))))
                                               lists)))
                          (cons file seen)))))))))))

;; The modules there are below DIR, by their file names.
(define (modules-below dir depth)
  (let walk ((dir (string-trim-right dir #\/)) (names '()) (depth depth))
    (append-map
     (lambda (e)
       (let ((path (string-append dir "/" e)))
         (cond ((string-prefix? "." e) '())
               ((string-suffix? ".scm" e)
                (list (reverse (cons (string->symbol (string-drop-right e 4)) names))))
               ((and (> depth 1) (eq? 'directory (false-if-exception (stat:type (stat path)))))
                (walk path (cons (string->symbol e) names) (1- depth)))
               (else '()))))
     (directory-entries dir))))

(define (directory-entries dir)
  (let ((d (false-if-exception (opendir dir))))
    (if (not d)
        '()
        (let lp ((acc '()))
          (let ((e (readdir d)))
            (if (eof-object? e)
                (begin (closedir d) acc)
                (lp (cons e acc))))))))

(define (missing-module-hints name file)
  (let* ((wanted (string->symbol (format #f "~a" name)))
         (depth (length name))
         (near (similar-names wanted
                              (map (lambda (m) (string->symbol (format #f "~a" m)))
                                   (append-map (lambda (dir) (modules-below dir depth)) %load-path))))
         (tail (string-append (module-file-name name) ".scm"))
         ;; The file may be there, in a directory that is not searched.
         (dir (let lp ((dirs (let up ((d (or (false-if-exception (dirname (canonicalize-path file))) (getcwd))) (n 0))
                               (if (or (= n 4) (string=? d "/"))
                                   (list (getcwd))
                                   (cons* d (string-append d "/src") (string-append d "/lib") (up (dirname d) (1+ n)))))))
                (cond ((null? dirs) #f)
                      ((file-exists? (string-append (car dirs) "/" tail)) (car dirs))
                      (else (lp (cdr dirs)))))))
    (cond (dir (list (format #f "likely cause: ~a is there, but its directory is not searched: start with `tera -L ~a`."
                             (string-append dir "/" tail) dir)))
          ((pair? near)
           (list (format #f "likely cause: a typo. Did you mean ~a?"
                         (string-join (map (lambda (x) (code (symbol->string x))) near) " or "))))
          (else (list (format #f "no directory of the load path has ~a; `-L DIR` adds one." tail))))))

(define (procedure-source-place proc)
  (let ((src ((@ (system vm program) program-source) proc 0)))
    (and src (format #f "~a:~a" (source:file src) (1+ (source:line src))))))

(define (similar-files dir base)
  (let ((d (false-if-exception (opendir dir))))
    (if (not d)
        '()
        (let lp ((acc '()))
          (let ((e (readdir d)))
            (if (eof-object? e)
                (begin (closedir d)
                       (map cdr (take (sort acc (lambda (a b) (< (car a) (car b)))) (min 3 (length acc)))))
                (let ((dist (edit-distance base e 3)))
                  (lp (if (and (<= dist 3) (not (member e '("." ".."))) (< dist (string-length base)))
                          (cons (cons dist e) acc)
                          acc)))))))))

;;; ------------------------------------------------------------------
;;; Read and syntax errors

;; (FILE LINE COL MESSAGE) of "FILE:LINE:COL: MESSAGE" (a read error),
;; LINE and COL from 0.  The first ":N:N:" from the left: file names may
;; hold colons.
(define (string-match* s)
  (let lp ((i 0) (found #f))
    (let ((c1 (string-index s #\: i)))
      (if (not c1)
          found
          (let* ((c2 (string-index s #\: (1+ c1)))
                 (c3 (and c2 (string-index s #\: (1+ c2)))))
            (if (and c2 c3
                     (string->number (substring s (1+ c1) c2))
                     (string->number (substring s (1+ c2) c3)))
                (list (substring s 0 c1)
                      (1- (string->number (substring s (1+ c1) c2)))
                      (1- (string->number (substring s (1+ c2) c3)))
                      (string-trim (substring s (1+ c3))))
                (lp (1+ c1) found)))))))

(define (read-error-report port args frames)
  (let* ((msg (match args ((_ (? string? m) . _) m) (_ #f)))
         (fargs (match args ((_ _ (? list? a) . _) a) (_ '())))
         (msg (and msg (false-if-exception (apply format #f msg fargs))))
         (place (and msg (string-match* msg)))
         (file (and place (car place)))
         (text (and file (file-text file)))
         (diag (and text (paren-error? (cadddr place)) (paren-diagnosis text))))
    (render-backtrace port frames #f)
    (cond
     (diag
      (render-diag port file (text->lines text) diag
                   (let ((m (or (find (lambda (m) (eq? (list-ref m 4) 'error)) (diag-marks diag))
                                (car (diag-marks diag)))))
                     (format #f "~a:~a:~a" file (1+ (car m)) (1+ (cadr m))))))
     (place
      (match place
        ((file line col what)
         (render-diag port file (and text (text->lines text))
                      (make-diag (string-append "the reader stopped: " what)
                                 (list (list line (max 0 (1- col)) 1 "here" 'error))
                                 (read-hints what))
                      (format #f "~a:~a:~a" file (1+ line) col)))))
     (else
      (render-diag port #f #f (make-diag (guile-message 'read-error args) '() '()) #f)))))

(define (paren-error? what)
  (any (lambda (p) (string-prefix? p what))
       '("unexpected end of input while searching" "unexpected \")\"" "unexpected \"]\"" "unexpected \"}\""
         "mismatched close paren" "missing close paren" "unexpected end of input while reading string"
         "unterminated `#|" "unterminated `#!")))

(define (read-hints what)
  (cond
   ((string-prefix? "unknown character name" what)
    (list "characters are written #\\a, #\\space, #\\newline, #\\tab, #\\nul, #\\x41 (hex)."))
   ((or (string-prefix? "unknown # object" what) (string-prefix? "Unknown # object" what))
    (list "after `#` come #t #f #\\char #(vector) #:keyword #u8(bytes) #;datum-comment #|comment|#."))
   ((string-prefix? "invalid character in escape sequence" what)
    (list "inside a string `\\` starts an escape (\\n \\t \\\" \\\\ \\x41;): a backslash itself is written `\\\\`."))
   (else '())))

;; A syntax error: (WHO MESSAGE SOURCE FORM SUBFORM).  SOURCE may give
;; only the file (export.scm adds it), or nothing: then the form is
;; looked for in the file, or in the one the evaluator is running.
(define (syntax-error-report port args frames)
  (match args
    ((who message source form subform . _)
     (let* ((file (if (pair? source)
                      (assq-ref source 'filename)
                      (and=> (current-load-port) port-filename)))
            (line (and (pair? source) (assq-ref source 'line)))
            (col (and (pair? source) (assq-ref source 'column)))
            (text (and file (file-text file)))
            (lexemes (and text (lex text)))
            (o (and lexemes (if (and line col) (lexeme-at lexemes line col) (locate-form text lexemes form))))
            (ex (and o (expression-of text lexemes o)))
            (head (and (pair? form) (car form)))
            (title (cond ((and (string? message)
                               (or (string-prefix? "source expression failed to match" message)
                                   (and (symbol? head) (string=? message (string-append "bad " (symbol->string head))))))
                          (if (symbol? head)
                              (format #f "this ~a form has the wrong shape" (code (symbol->string head)))
                              "this form has the wrong shape"))
                         ((string? message)
                          (string-append message
                                         (if (symbol? head) (format #f " in ~a" (code (symbol->string head))) "")))
                         (else "syntax error")))
            (sub-el (and ex subform (not (equal? subform form)) (find-datum ex subform)))
            ;; The parens may be what is wrong, even if they balance: the
            ;; indentation inside the form says where.
            (indent (and o (eq? (lx-type o) 'open) (indentation-diag text lexemes o)))
            (marks (filter identity
                           (append (list (and ex (expression-mark ex (if sub-el "in this form" "here"))))
                                   (if ex (form-lines ex 8) '())
                                   (list (and sub-el (span-mark sub-el "this part" 'hint)))
                                   (if indent (diag-marks indent) '()))))
            (notes (append (if indent (diag-notes indent) (shape-hints form))
                           (if (and (not ex) form) (list (string-append "the form: " (show form))) '()))))
       (render-backtrace port frames #f)
       (render-diag port file (and ex (assq-ref ex 'lines))
                    (make-diag title marks notes)
                    (and file o (format #f "~a:~a:~a" file (1+ (lx-line o)) (1+ (lx-col o)))))))
    (_ (render-diag port #f #f (make-diag (guile-message 'syntax-error args) '() '()) #f))))

;; Where the indentation inside the form that opens at O disagrees with
;; its parens, as a diagnosis without a title; #f if they agree.
(define (indentation-diag text lexemes o)
  (let* ((lines (text->lines text))
         (events (cdr (analyze text lexemes)))
         ;; The top-level form around O (to the end of the file if it
         ;; does not close): a paren too many inside O shows after it.
         (top (find (lambda (e) (and (eq? (car e) 'top) (between? o (cadr e) (caddr e)))) events))
         (from (if top (cadr top) o))
         (to (and top (caddr top)))
         (e (find (lambda (e) (and (memq (car e) '(early late)) (between? (cadr e) from to))) events)))
    (match e
      (('early line-l p close)
       (make-diag #f
                  (list (mark close (format #f "this `)` closes ~a" (form-head text lines p)) 'hint)
                        (mark line-l (format #f "but this line is indented as inside ~a" (form-head text lines p)) 'note))
                  (list (format #f "likely cause: an extra `)` at the end of line ~a closes ~a (line ~a) too early."
                                (1+ (lx-line close)) (form-head text lines p) (1+ (lx-line p))))))
      (('late line-l parens)
       (let ((p (last parens)))
         (make-diag #f
                    (list (mark line-l (format #f "indented as outside ~a, but inside it by the parens" (form-head text lines p)) 'hint))
                    (list (format #f "likely cause: a `)` missing before line ~a, to close ~a (line ~a)."
                                  (1+ (lx-line line-l)) (form-head text lines p) (1+ (lx-line p)))))))
      (_ #f))))

;; The element of the expression whose text reads as DATUM.
(define (find-datum ex datum)
  (let* ((text (assq-ref ex 'text))
         (lexemes (assq-ref ex 'lexemes))
         (o (assq-ref ex 'open))
         (c (and o (matching-close lexemes o))))
    (and c
         (let lp ((ls (filter (lambda (l) (between? l o c)) lexemes)))
           (cond ((null? ls) #f)
                 ((memq (lx-type (car ls)) '(open atom string))
                  (let* ((l (car ls))
                         (el (cons l (if (eq? (lx-type l) 'open) (or (matching-close lexemes l) l) l)))
                         (s (span-text text el)))
                    (if (and (not (eq? l o))
                             (equal? (false-if-exception (call-with-input-string s read)) datum))
                        el
                        (lp (cdr ls)))))
                 (else (lp (cdr ls))))))))

;; What the form's shape gets wrong, for the forms people get wrong.
(define (shape-hints form)
  (define (binding-hints bindings kw)
    (cond
     ((not (list? bindings))
      (list (format #f "likely cause: ~a needs a list of bindings after it: (~a ((name value) ...) body ...)." (code kw) kw)))
     ((and (pair? bindings) (symbol? (car bindings)))
      (list (format #f "likely cause: the bindings need two parens: (~a ((~a ~a)) ...), not (~a (~a ~a) ...)."
                    kw (car bindings) (if (pair? (cdr bindings)) (show (cadr bindings)) "value")
                    kw (car bindings) (if (pair? (cdr bindings)) (show (cadr bindings)) "value"))))
     (else
      (let ((bad (find (lambda (b) (not (and (list? b) (= (length b) 2) (symbol? (car b))))) bindings)))
        (cond
         ((not bad) '())
         ((and (list? bad) (= (length bad) 1))
          (list (format #f "likely cause: the binding ~a has no value: write (~a VALUE)." (show bad) (show (car bad)))))
         ((and (list? bad) (> (length bad) 2) (symbol? (car bad)))
          (list (format #f "likely cause: the binding ~a has more than one value: a call needs its own parens, (~a (~a))."
                        (show bad) (car bad) (string-join (map show (cdr bad)) " "))))
         ((symbol? bad)
          (list (format #f "likely cause: ~a is a bare name among the bindings: each binding is (name value)." (code (symbol->string bad)))))
         (else
          (list (format #f "likely cause: the binding ~a is not (name value)." (show bad)))))))))
  (match form
    (((and kw (or 'let 'let* 'letrec 'letrec*)) (? symbol?) bindings . body)
     (binding-hints bindings (symbol->string kw)))
    (((and kw (or 'let 'let* 'letrec 'letrec*)) bindings . body)
     (append (binding-hints bindings (symbol->string kw))
             (if (null? body) (list (format #f "~a needs a body after its bindings." (code (symbol->string kw)))) '())))
    (('if . parts)
     (let ((n (length parts)))
       (cond ((< n 2) (list "`if` needs a test and a then-branch: (if TEST THEN [ELSE])."))
             ((> n 3) (list (format #f "likely cause: `if` takes a test and at most two branches, but this one has ~a parts after the test. \
To run several expressions in a branch, wrap them in (begin ...); for several tests, use `cond`." (1- n))))
             (else '()))))
    (('define) (list "`define` needs a name and a value: (define NAME VALUE) or (define (NAME ARG ...) BODY ...)."))
    (('define (? symbol? name)) '())
    (('define (? symbol? name) value extra . _)
     (list (format #f "likely cause: (define ~a ...) takes one value, but has ~a. For a procedure write (define (~a ARG ...) BODY ...)."
                   name (- (length form) 2) name)))
    (('define ((? string? s) . _) . _) (list "a procedure's name is a symbol, not a string."))
    (('lambda) (list "`lambda` needs its parameters and a body: (lambda (ARG ...) BODY ...)."))
    (('lambda params) (list "this `lambda` has no body."))
    (('lambda params . _)
     (if (or (symbol? params) (list? params) (pair? params))
         (let ((bad (and (list? params) (find (lambda (p) (not (or (symbol? p) (keyword? p)))) params))))
           (if bad (list (format #f "the parameter ~a is not a name." (show bad))) '()))
         (list (format #f "the parameters ~a are not a list of names." (show params)))))
    (('cond . clauses)
     (let ((bad (find (lambda (c) (not (pair? c))) clauses)))
       (if bad
           (list (format #f "likely cause: each `cond` clause is in parens, (TEST EXPR ...); ~a is not." (show bad)))
           '())))
    (('case key . clauses)
     (let ((bad (find (lambda (c) (not (and (pair? c) (or (list? (car c)) (eq? (car c) 'else))))) clauses)))
       (if bad
           (list (format #f "likely cause: each `case` clause is ((DATUM ...) EXPR ...); ~a is not (the datums need their own parens)." (show bad)))
           '())))
    (_ '())))

;;; ------------------------------------------------------------------
;;; Entry point

;; Print the error KEY ARGS, raised where STACK (or #f) was made.  TYPED
;; is the source of the code typed at the REPL: an alist from file name
;; to text.  Returns (TITLE PLACE) of the diagnosis, or #f.
;; What the program wrote before comes first, also where its output and
;; its errors go to one pipe.
;; The port is not flushed: what the caller writes next (the REPL, its
;; prompt) goes out with the report, as Guile's does.
(define (report-error port key args stack typed)
  (when (eq? port (current-error-port))
    (false-if-exception (flush-all-ports)))
  (with-fluids ((text-cache typed) (summary #f))
    (parameterize ((*color* (color? port)))
      (let ((frames (stack-frames stack)))
        (case key
          ((read-error) (read-error-report port args frames))
          ((syntax-error) (syntax-error-report port args frames))
          (else
           (match (runtime-diag key args frames)
             ((diag loc)
              (render-backtrace port frames loc)
              (let* ((text (and loc (file-text (fi-file loc)))))
                (render-diag port (and loc (fi-file loc)) (and text (text->lines text)) diag
                             (and loc (where-string (fi-file loc) (fi-line loc) (fi-col loc) (fi-name loc))))
                (when (and (not loc) (pair? frames))
                  (let ((name (fi-name (list-ref frames (own-index frames)))))
                    (when name
                      (out port (paint 'note "note") ": in " (code (symbol->string* name)) "\n")))))))))))
    (fluid-ref summary)))

;;; What the batch debugger prints.

;; Where the program stopped for the reason TITLE, in the frame INDEX of
;; STACK: the calls that led there, and the lines around.
(define (report-stop port title stack index)
  (with-fluids ((text-cache '()))
    (parameterize ((*color* (color? port)))
      (let* ((frames (stack-frames stack))
             (fi (list-ref frames index)))
        (render-backtrace port frames fi)
        (out port (paint 'bold "stopped") ": " title "\n")
        (render-place port fi 2)))))
;; Only the place, for a step.
(define (report-place port frame)
  (with-fluids ((text-cache '()))
    (parameterize ((*color* (color? port)))
      (render-place port (frame-info frame) 0))))

(define (render-place port fi context)
  (let* ((line (fi-line fi))
         (text (and line (file-text (fi-file fi)))))
    (out port (paint 'gutter " --> ") (where-string (fi-file fi) line (fi-col fi) (fi-name fi)) "\n")
    (when text
      (let* ((lines (text->lines text))
             (from (max 0 (- line context)))
             (to (min (1- (vector-length lines)) (+ line context))))
        (out port "\n")
        (render-marks port lines
                      (cons (list line (fi-col fi) 1 "here" 'hint)
                            (map (lambda (n) (list n 0 0 #f #f)) (iota (1+ (- to from)) from))))
        (out port "\n")))))
