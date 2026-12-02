;; What Org's table editor writes, for orgcst's table operations
;; (src/operation/tables.rs). Each case is a table, `@' where point is,
;; and a form run there; regen.sh writes the text each leaves as JSON to
;; src/operation/tables/emacs.json, from the pinned Org image of the
;; parity harness.
(require 'org)
(require 'org-table)
(require 'json)
(defconst table-cases
  '(("align" "|@a|bb|\n|-\n|ccc|1|\n| | 22 |\n" (org-table-align))
    ("align-short" "|@ a | b |\n| c\n" (org-table-align))
    ("align-indent" "  |@ x |\n | y |\n" (org-table-align))
    ("align-cookie" "|@ a | b |\n| <c> |  |\n| xyz | 1 |\n" (org-table-align))
    ("insert-row-above" "| a | bb |\n|---+----|\n| c@ | 1 |\n" (org-table-insert-row))
    ("insert-row-below" "| a | bb |\n|---+----|\n| c@ | 1 |\n" (org-table-insert-row t))
    ("kill-row" "| a | bb |\n|---+----|\n| c@ | 1 |\n| d | 2 |\n" (org-table-kill-row))
    ("kill-rule" "| a | bb |\n|-@--+----|\n| c | 1 |\n" (org-table-kill-row))
    ("move-row-down" "| a | bb |\n| c@ | 1 |\n| d | 2 |\n" (org-table-move-row-down))
    ("move-row-up" "| a | bb |\n| c | 1 |\n| d@ | 2 |\n" (org-table-move-row-up))
    ("insert-hline" "| a@ | bb |\n| c | 1 |\n" (org-table-insert-hline))
    ("insert-column" "| a | b@b |\n|---+----|\n| c | 1 |\n" (org-table-insert-column))
    ("delete-column" "| a@ | bb |\n|---+----|\n| c | 1 |\n" (org-table-delete-column))
    ("move-column-right" "| a@ | bb |\n|---+----|\n| c | 1 |\n" (org-table-move-column-right))
    ("set-cell" "| a | bb |\n| c | 1@ |\n" (progn (org-table-get-field nil "long text") (org-table-align)))
    ("sort" "| h |\n|---|\n| b@ |\n| c |\n| a |\n" (org-table-sort-lines nil ?a))))
(let ((out (make-hash-table :test 'equal)))
  (dolist (c table-cases)
    (with-temp-buffer
      (org-mode)
      (insert (nth 1 c))
      (goto-char (point-min))
      (search-forward "@")
      (delete-char -1)
      (condition-case err
          (progn (eval (nth 2 c) t)
                 (puthash (car c) (buffer-substring-no-properties (point-min) (point-max)) out))
        (error (puthash (car c) (format "error: %s" (error-message-string err)) out)))))
  (princ (json-serialize (vector (org-version) out)))
  (princ "\n"))
