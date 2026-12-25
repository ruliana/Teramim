;;; geiser.el -- the checks of tests/geiser/run.sh.  -*- lexical-binding: t -*-
(setq load-prefer-newer t
      geiser-guile-binary (getenv "RVM")
      geiser-active-implementations '(guile)
      geiser-default-implementation 'guile
      geiser-repl-query-on-kill-p nil
      geiser-repl-startup-time 120000
      geiser-repl-use-other-window nil
      geiser-guile-load-path (list default-directory))
(let ((src (getenv "GEISER_SRC")))
  (add-to-list 'load-path (expand-file-name "geiser/elisp" src))
  (add-to-list 'load-path (expand-file-name "guile" src)))
(dolist (m '(geiser geiser-mode geiser-guile geiser-compile geiser-eval))
  (require m))

(defvar failed 0)
(defvar checked (current-time) "When the last check ended.")
(defun check (name got want)
  "GOT, printed, has to match the regular expression WANT."
  (message "time %.1f geiser: %s" (float-time (time-since checked)) name)
  (setq checked (current-time))
  (let ((text (format "%S" got)))
    (if (string-match-p want text)
        (message "ok   %s" name)
      (setq failed (1+ failed))
      (message "FAIL %s\n  want: %s\n  got:  %s" name want text))))

(defun ask (code)
  "What Geiser gets for CODE, a form of its own language."
  (geiser-eval--send/wait code 120000))
(defun evaluate (text)
  (ask `(:eval (:scm ,text))))
(defun result (retort) (geiser-eval--retort-result-str retort ""))

(geiser 'guile)
(defvar repl (current-buffer))
(defvar source (find-file-noselect "shapes.scm"))
(set-buffer source)
(geiser-mode 1)

(defun compile-file (file)
  "Compile and load FILE as C-c C-k does, and what its buffer then says."
  (let ((done nil))
    (advice-add 'geiser-compile--display-result :after (lambda (&rest _) (setq done t))
                '((name . done)))
    (geiser-compile-file (expand-file-name file))
    (with-timeout (120) (while (not done) (accept-process-output nil 0.1)))
    (advice-remove 'geiser-compile--display-result 'done)
    (let ((b (get-buffer "*Geiser Debug*")))
      (if b (with-current-buffer b (buffer-string)) ""))))

;; Evaluate from a buffer.  (An error is worded by tera's report or by Guile.)
(check "value and output" (evaluate "(begin (display \"hi\") (+ 1 2))")
       "(result \"3\").*(output \\. \"hi\")")
(check "error" (evaluate "(car 5)") "needs a pair as argument 1\\|Wrong type argument in position 1")
(check "after an error" (evaluate "(* 6 7)") "(result \"42\")")
(check "several values" (evaluate "(values 1 2)") "(result \"1\" \"2\")")
(check "syntax error" (evaluate "(let ((x)) x)") "wrong shape\\|[Ss]yntax error")

;; Compile and load a file (what it says is its name, and no error), then work in its module.
(check "compile and load" (compile-file "shapes.scm") "^\"Compiling [^:]*\"$")
(check "call" (evaluate "(total '((1 . 2) (3 . 4)))") "(result \"14\")")
(check "documentation" (ask '(:eval (:ge symbol-documentation 'area))) "Return the area of W by H")
(check "arguments" (ask '(:eval (:ge autodoc '(area)))) "required.*w h")
(check "definition" (ask '(:eval (:ge symbol-location 'total)))
       "shapes\\.scm.*line[^0-9]*9)")
(check "definition in the library"
       (ask '(:eval (:ge symbol-location 'par-map) (:module (ice-9 threads))))
       "threads\\.scm.*line[^0-9]*[0-9]")
;; Guile itself answers these three with nothing (docs/guile-bugs.md, G53).
(check "callers" (ask '(:eval (:ge callers 'area))) "signature.*total")
(check "callers of code that has not run" (ask '(:eval (:ge callers 'total)))
       "signature.*never-called")
(check "callees" (ask '(:eval (:ge callees 'total))) "\\(area.*fold\\|fold.*area\\)")
(check "redefine" (evaluate "(define (area w h) (* 100 w h))") "(result")
(check "callers see the new definition" (evaluate "(total '((1 . 2)))") "(result \"200\")")
(check "completion" (ask '(:eval (:ge completions "never-c"))) "never-called")
(check "macro expansion" (ask '(:eval (:ge macroexpand '(when a b)))) "(if a")
(check "a file with an error" (compile-file "broken.scm") "carr.* is not defined\\|Unbound variable: carr")
(check "after a file with an error" (evaluate "(* 6 7)") "(result \"42\")")

;; Type at the prompt.
(with-current-buffer repl
  (dolist (line '("(+ 40 2)" "(car 5)" ",bt" ",q" "(list 1 2)"))
    (goto-char (point-max))
    (insert line)
    (geiser-repl--maybe-send)
    (let ((from (point-max)))
      (with-timeout (60)
        (while (not (save-excursion (goto-char from) (re-search-forward "^scheme@.*> " nil t)))
          (accept-process-output nil 0.1)))))
  (check "REPL" (buffer-substring-no-properties (point-min) (point-max))
         "= 42\\(.\\|\n\\)*\\(needs a pair\\|Wrong type\\)\\(.\\|\n\\)*In current input\\(.\\|\n\\)*= (1 2)"))

(message (if (= failed 0) "Geiser: all checks pass" "Geiser: %d checks failed") failed)
(kill-emacs (min failed 1))
