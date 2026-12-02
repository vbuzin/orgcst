;; What Org's list commands write, for orgcst's item operations
;; (src/operation/items.rs). Each case is a list, `|' where point is, and
;; a form run there; regen.sh writes the text each leaves as JSON to
;; src/operation/items/emacs.json, from the pinned Org image of the
;; parity harness.
(require 'org)
(require 'json)
(defconst list-cases
  '(("insert-after" "1. a|\n2. b\n" (org-insert-item))
    ("split" "- ab|cd\n- e\n" (org-insert-item))
    ("split-box" "- [X] a|\n" (org-insert-item))
    ("split-term" "- t :: d|\n" (org-insert-item))
    ("insert-before" "- |a\n- b\n" (org-insert-item))
    ("counter" "1. [@3] a\n2. b|\n" (org-insert-item))
    ("wide" "1. |x1\n2. x2\n3. x3\n4. x4\n5. x5\n6. x6\n7. x7\n8. x8\n9. x9\n   1. sub\n" (org-insert-item))
    ("indent" "1. a\n2. |b\n   1. c\n3. d\n" (org-indent-item-tree))
    ("indent-lines" "- a\n- |b\n  more of b\n\n  b again\n- c\n" (org-indent-item-tree))
    ("outdent" "- a\n  - b\n  - |c\n  - d\n- e\n" (org-outdent-item-tree))
    ("outdent-star" "- a\n  * |b\n" (org-outdent-item-tree))
    ("bullet" "- |a\n- b\n  - c\n" (org-cycle-list-bullet "1)"))
    ("spaces" "-  a\n- |b\n" (org-insert-item))
    ("move-down" "- |a\n- b\n" (org-move-item-down))
    ("move-up-sub" "- a\n- |b\n  - c\n" (org-move-item-up))
    ("move-numbered" "1. |a\n2. b\n3. c\n" (org-move-item-down))
    ("move-blank" "- a\n\n- |b\n" (org-move-item-up))
    ("move-lines" "- |a\n  more\n- b\n" (org-move-item-down))
    ("move-nested" "- a\n  - b\n  - |c\n- d\n" (org-move-item-up))
    ("move-edge" "- |a\n- b\n" (org-move-item-up))
    ("move-counter" "1. [@3] |a\n2. b\n" (org-move-item-down))
    ("toggle-region" "|a\n\nb\nc\n"
     (progn (transient-mark-mode 1) (push-mark (point-max) t t) (org-toggle-item nil)))
    ("toggle-region-list" "- x\n|a\nb\n"
     (progn (transient-mark-mode 1) (push-mark (point-max) t t) (org-toggle-item nil)))))
(let ((out (make-hash-table :test 'equal)))
  (dolist (c list-cases)
    (with-temp-buffer
      (org-mode)
      (insert (nth 1 c))
      (goto-char (point-min))
      (search-forward "|")
      (delete-char -1)
      (condition-case err
          (progn (eval (nth 2 c) t)
                 (puthash (car c) (buffer-string) out))
        (error (puthash (car c) (format "error: %s" (error-message-string err)) out)))))
  (princ (json-serialize (vector (org-version) out)))
  (princ "\n"))
