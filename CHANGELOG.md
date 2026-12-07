# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html). Before 1.0,
a minor release may break the API.

## [0.4.0] - 2026-12-07

The last release: the crate is no longer actively maintained.

### Added

- `Element::accepts_affiliated`: whether Org lets an element carry
  affiliated keywords, every element but a comment, a clock line, an
  inline task and a property drawer (`org-element-elements-no-affiliated`).
- `Bullet::style`: a bullet's style as `SetListBullet` takes it, so a
  caller reads a list's style without reading its punctuation.
- `TodoSettings` and `TodoLog`: what a TODO keyword's parentheses say
  besides its name, its fast-access key and what entering and leaving it
  record (`WAIT(w@/!)`), as `org-set-regexps-and-options` and
  `org-extract-log-state-settings` read them; kept on `TodoSequence`
  (`TodoSequence::with_settings`, `TodoSequence::settings`) and asked of a
  config with `ParseConfig::todo_settings`. A caller's workflow carries them
  as a file's does; they never change the tree.
- `todo_value`, `tags_value` (with `TagInput` and `TagDeclarationInput`)
  and `priorities_value`: the values of a `#+TODO:`, a `#+TAGS:` and a
  `#+PRIORITIES:` line as Org writes them, each read back as written.
  `OperationError::InvalidTodoKeyword`, `InvalidTagGroup` and
  `InvalidPriorityRange` say what cannot be written.
- `PriorityRange::problem` and `PriorityProblem`: whether three priority
  atoms make one run, one kind, the highest first, the default inside.
- `Document::setting_problems`, `SettingProblem` and `SettingProblemKind`:
  a TODO-family line naming no state, and the `#+PRIORITIES:` line Org
  reads when it gives no run; Org reads past both silently.
- `DeclaredTags::entries` and `TagDeclaration`: a file's tags and groups
  in the order its `#+TAGS:` lines write them, each tag with its key.
- `Tag::pattern`: the regular expression a group member written `{P@.+}`
  stands for.

### Changed

- `DeclaredTags::groups` and `DeclaredTags::free` are iterators over the
  ordered entries.

### Fixed

- `#+TAGS: { name : children }` reads as a group tag whose tags exclude
  each other, as `org-tag-string-to-alist` reads it; it read the name and
  the colon as members.
- A group member written as a regular expression (`{P@.+}`) is one tag,
  kept as written; its braces opened and closed a group.

## [0.3.0] - 2026-12-03

### Removed

What fails the scope test (ARCHITECTURE.md, "What the crate covers"): it
is what Org does with a value, not its syntax.

- `Document::header_args` and `HeaderArgsOrigin`: which properties a src
  block reads and how they override is Babel's merge. The pieces stay:
  property drawers, `#+PROPERTY:` lines, `#+HEADER:` lines, the begin
  line's parameters and the `:key value` notation (`arguments`).
- `Document::special`, `EntryFact` and `EntryFactValue`, and
  `EntryFacts::ordered`, `category_property`, `child_todo_keywords`,
  `timestamp` and `timestamp_ia`: Org's special properties are computed by
  Org, not written.
- `Document::address_at` and `InternalAddress`: how a link should point at
  a place is `org-store-link`'s choice.
- `Document::expand`: an editor's expand-selection; `ancestor_ranges` stays.
- `Headline::is_archived`: the archive tag is `org-archive-tag`, an option.

### Fixed

- `WrapInElement` no longer refuses an element other than a paragraph that
  has blank lines after it (a table, a list, a LaTeX environment): the
  check that the run keeps its elements read the element itself as their
  container.

### Changed

- `WrapInObject` over a range that is exactly one object wraps that object,
  so its scope is the object's parent; it used to be the object itself.
- `InsertObject` refuses at once where text would be an element's own (a
  src block's body, blank lines included, or a keyword's line), with
  `NotAllowedHere` as before; a blank line elsewhere, or a place between
  elements, still starts a paragraph.

- A timestamp is written with the day name its `TimestampInput` gives
  (`day_name`, and `end_day_name` for a range), in whatever language, or
  with none; the writer no longer works out an English name from the
  date. A name the parse would not read back, or one where the shape
  takes none, is `TimestampProblem::InvalidDayName`.
- `Operation::SetPlanning` holds its `PlanningPatch` boxed.

- `Operation::SetAttribute` leaves a key one value when an element has
  several `#+ATTR_<backend>:` lines: it is written on the last line and
  taken out of the earlier ones, a line left empty removed; clearing it
  takes it out of every line.

- `Document::property_inherited` and `Declarations::property_inherited`
  return an `InheritedProperty`: every level that gives a part, nearest
  first, with its origin, and the value they fold to. A `KEY+` adds to the
  value inherited from above, as `org-entry-get` reads it, where the walk
  stopped at the nearest level before.

### Added

- Tables written as Org's table editor writes them. `InsertTableRow` (a
  data row or a rule, at a `TableRowDest`), `DeleteTableRow`,
  `MoveTableRow`, `CloneTableRow`, `ReorderTableRows` (a run of rows in a
  new order, which a sort gives), `InsertTableColumn`,
  `DeleteTableColumn`, `MoveTableColumn` and `SetTableCell` write the rows
  they change as `| a | b |`, indented as the first row, and leave the
  others as written. `Document::align_table` writes a table aligned as
  `org-table-align` does, to the width and alignment of each column the
  caller gives (`ColumnLayout`) by the caller's measure of a cell, only
  the rows that change rewritten. `ColumnCookie` reads and writes a
  column's cookie (`<10>`, `<r>`, `<c10>`), `TableCell::cookie` reads one
  from a cell and `TableRow::is_cookie_row` names a row of only cookies.
  Each is checked against what Org's own command leaves, recorded from the
  pinned Org (parity/tables, `src/operation/tables/emacs.json`).
- `escape_cell`: the text a table cell holds that Org reads as the given
  text, each vertical bar written as the entity `\vert{}`, whose braces
  end its name whatever follows.
- `TableRowInput::Line`: a row as a line of text gives it, its spaces at
  the ends left out and its leading `|` written when it has none, as
  `org-capture-place-table-line` writes a template.

- List items written as Org's list commands write a list
  (`org-list-write-struct`): every operation below reads the outermost
  list it touches, changes it, and writes it back with its bullets
  following its first item, numbered from it or from a counter, each
  sub-list indented under its parent's text, one space after each bullet
  and an item's other lines moved with its text; only lines that change
  are touched. Each is checked against what Org's own command writes, by
  cases recorded from the pinned Org (`parity/lists`).
  - `Operation::InsertItem { at, item }`: an item before or after one, or
    as its first sub-item (`ItemDest`), from an `ItemInput` (a box, a
    term, its text).
  - `Operation::SplitItem { target, at, to, checkbox, tag }`: what
    follows `at` in an item's first paragraph becomes a new item, after it
    or as its first sub-item (`SplitTo`); its sub-items stay.
  - `Operation::JoinItems { target }`: the item that follows joined to
    it.
  - `Operation::IndentItem` and `Operation::OutdentItem`, with
    sub-items, as `org-indent-item-tree` and `org-outdent-item-tree`.
  - `Operation::ConvertItemToText { target }`: an item's first line made
    text where it was, its sub-items one level out.
  - `Operation::ConvertToItems { range, bullet, checkbox }`: lines of a
    paragraph made items, taken in by a list beside them.
  - `Operation::SetListBullet { target, bullet }`: a list's bullet
    (`BulletStyle`), refused where Org would not read it.
  - `Operation::MoveItem { target, to }`: an item with its sub-items
    moved within its outermost list to an `ItemDest`, swapped with the
    item next to it as `org-move-item-up` and `-down` write it, taking the
    bullet of the list it joins otherwise.
  - `Operation::CloneItem { target, to }`: a copy of an item with its
    sub-items written at an `ItemDest`.
  - `Operation::DeleteItem { target }`: an item with its sub-items
    removed.

- `Operation::SetCheckbox { target, state }`: an item's box set to
  unchecked, checked or partial, added where the item has none, or
  removed with the space after it (`None`). What the box counts toward is
  the caller's.
- `Operation::SetCookie { target, value }`: a statistics cookie rewritten
  with a `CookieValue`, its shape following the value (`[2/4]`, `[50%]`,
  `[/]`).
- `ObjectInput::StatisticsCookie { value }`: a statistics cookie written
  where Org reads one, in a title or an item's text.

- `Operation::InsertElement { at, element }`: an element written on a
  blank line, which it replaces, at that line's indentation, a blank line
  added before or after it only where it would otherwise not read back as
  itself or would join what is beside it. `Document::insertion` answers the
  same trial beforehand: `Insertion::Inside` the container that holds the
  line, or `Insertion::Ends` the containers it would end (a rule at the
  start of a line in a list item ends the item and its list).
- `Operation::DeleteElement { range }`: a run of sibling elements removed
  with the blank lines the last one owns, which stay when removing them
  would join what is left.
- `Operation::MoveElement { range, to }` and `Operation::CloneElement`: a
  run of sibling elements, affiliated keywords included, written at an
  `ElementDest` (before or after an element, last in an outline's section
  or a container, last in the zeroth section). Past a neighbour the blank
  lines between them stay where they are, as `org-drag-element-backward`
  and `-forward` leave them; anywhere else the run takes its own, or the
  fewest that keep it apart. Refused when it would not read back as the
  same elements in that container, every other element as it was.
- `Operation::ConvertToHeading { target, level }`: a paragraph in a
  section made a headline, its first line the title, the rest and every
  element after it in the section the new headline's section.
- `Operation::ConvertElement { target, element }`: a block or a LaTeX
  environment turned into another block or LaTeX environment, what it
  holds kept (code unescaped coming out of a src, example or export block
  and escaped going in, Org text and LaTeX as written), its affiliated
  keywords and the blank lines after it staying where they are; checked by
  the trial parse, so a body the new element would not hold as it is is
  refused.
- `WrapInElement` takes a LaTeX environment: the run becomes its body, as
  written. A run may start at its first element's own first line, after
  its affiliated keywords, which then stay before the new element and are
  its.
- `UnwrapElement` takes a LaTeX environment too: its begin and end lines
  go and its body stays, as written.
- `ElementInput::LatexEnvironment { name, contents }`: a LaTeX
  environment, `\begin{NAME}` ... `\end{NAME}`, its body written as it is,
  blank lines included, through `element_lines`.
- `builtin_entities`: Org's own entity table (`org-entities`), sorted by
  name, for a caller that lists or shows every entity.
- `ObjectInput::LatexFragment { shape, body }`: a LaTeX fragment written in
  any of its shapes (`\(body\)`, `\[body\]`, `$body$`, `$$body$$`, or a
  command as its body) through `InsertObject`, and around a range through
  `WrapInObject`, the wrapped text its literal body (a command never
  wraps); `UnwrapObject` on a fragment keeps its body. Each is checked by
  the trial parse, so a body that would not read back is refused.
- `LatexFragmentPart` and `HasParts` for `LatexFragment`: its opening
  delimiter, its body and its closing delimiter; a command is all body.
- `LatexEnvironment::latex_range`: the environment as LaTeX reads it,
  from its `\begin` to the end of its `\end{NAME}`.
- `MARKUP_PRE` and `MARKUP_POST`: the characters other than whitespace
  that may stand right before an emphasis opener and right after a closer
  (Org's PRE and POST), the parser's own classes, for a caller that
  decides where typed text lands at a run's edge.
- `ObjectInput::FootnoteReference { label }`: a footnote reference,
  `[fn:LABEL]`, written through `InsertObject` where Org allows one; a
  label Org would not read is `OperationError::InvalidText`.
- `ElementInput::FootnoteDefinition { label, contents }`: a footnote
  definition's lines, `[fn:LABEL] CONTENTS`, through `element_lines`,
  read back as the definition holding what it was given.
- `clock` and `ClockInput`: a clock line as Org writes it, `CLOCK: [ts]`
  while it runs and `CLOCK: [ts]--[ts] =>  H:MM` once closed, the hours in
  two columns as `org-clock-out` writes them. A shape and a duration that
  disagree are `OperationError::InvalidClock`.
- `Operation::InsertClock`: a clock line first in an entry's drawer of a
  given name, the drawer written with it where a log drawer goes when the
  entry has none; read back before it is returned.
- `Clock::minutes`: a clock line's duration in whole minutes.
- `Task::drawer`: an entry's drawer by name, for a heading and an inline
  task alike.
- `ObjectInput::Timestamp(TimestampInput)`: a timestamp written into a
  sentence through `InsertObject`, as `timestamp` writes it (a date, a
  time span, a range of days, a repeater, active or inactive), at any
  place whose objects include one. It holds no text, so `WrapInObject`
  refuses it with `InvalidText`.
- `ObjectInput::Markup { kind, contents }`: bold, italic, underline,
  strike-through, code and verbatim through `InsertObject`, `WrapInObject`
  and `UnwrapObject`. Emphasis contents are Org text; code and verbatim
  contents are the literal value, and wrapping in them makes what is
  wrapped their value. Unwrapping removes the two markers and keeps the
  contents as written.
- `markup(kind, contents)`: markup as Org writes it, its contents checked
  by the parser's own rule; and `MarkupProblem`, carried by the new
  `OperationError::InvalidMarkup`: empty contents, whitespace at either
  edge, a marker inside that would close the form first, or a place whose
  character before cannot precede an opener (`NoPreBefore`) or after
  cannot follow a closer (`NoPostAfter`).
- `MarkupKind::marker`, `MarkupKind::syntax_kind` and
  `MarkupKind::is_recursive`.
- `Document::objects_allowed_at(range)` and a public `ObjectSet`: the
  objects Org allows at a place, as `InsertObject` and `WrapInObject`
  read them (`org-element-object-restrictions`, a paragraph's set among
  elements).

- `Affiliated::attrs_of(backend)`: every `#+ATTR_<backend>:` line of an
  element, in source order; Org reads their arguments as one list.

- `Operation::RemoveKeyword`: a keyword line taken out whole, the blank
  lines after it kept.
- `Operation::EditKeywordWord` and `WordEdit`: one word of a keyword's
  value added, replaced or taken out (`#+STARTUP: overview logdone`), the
  other words and their spacing kept as written.
- `file_property_value`: a `#+PROPERTY:` line's value, `KEY VALUE` or
  `KEY+ VALUE`, as Org writes it; and `Keyword::property`, the property one
  `#+PROPERTY:` line writes, read on its own and not merged, through the
  same reader `Document::file_property_inherited` uses.

- `Document::file_property_inherited`: a property as Org reads it before
  the first heading.
- `Operation::SetAffiliated`: an element's affiliated keyword (`NAME`,
  `CAPTION`, `HEADER`, `ATTR_<BACKEND>`) set, added or removed;
  `SetAttribute` writes through the same rule.
- `PropertyEdit::Append`: a property written as `:KEY+:`, adding to the
  value the heading inherits.
- `argument_words` and `variables`: a header argument's value read as
  words, and a `:var` value as its assignments, as Babel splits them.
- `parity/parity.sh properties`: inherited properties and `#+CATEGORY:`
  checked against `org-entry-get`.
- `Operation::ExtendElement`: the element right after a block or a drawer
  made part of it, its end line moved past that element, code escaped as
  it comes into a src, example or export block. Its edit set touches only
  what changes, so an offset in the element taken in maps to where it is.
- `Block::interior_range`: every line between a block's begin and end
  lines, blank lines included, as `Drawer::body_range` is for a drawer.

### Fixed

- `WrapInElement` and `SetElementName` refuse a result whose block would not
  keep the elements it was given: a verse holds only text, so a list or a
  block wrapped in one, or a quote holding them renamed to one, is
  `NotAllowedHere`.
- Emphasis, code and verbatim are recognised as `org-element` parses them.
  A form may span any number of lines of its paragraph, a verse body or an
  item (the one-line limit was fontification's, not the parser's). A
  marker that cannot close, because the character after it is not POST,
  no longer ends the search: `~a~b~ x` is code holding `a~b`. A marker
  after a line break or an indentation does not close. Whitespace in PRE,
  POST and at both borders is Emacs's whitespace syntax, so U+00A0, U+2000
  to U+200B, U+202F, U+205F, U+3000 and form feed count. A memo of
  closer-free ranges keeps many unclosed openers in one paragraph linear.

## [0.2.0] - 2026-11-24

### Added

- `Block::block_name()`: the name a block is known by, Org's own for its
  seven kinds in lower case, else the name written for a special or
  dynamic block.
- `Document::element_lines()` and `ElementInput`: the lines a block, a
  drawer, a plain list, a table (`TableRowInput`) or a horizontal rule is
  written as, by Org's names, checked by reading them back, for a caller
  that places them itself. Code in a src, example or export block is
  escaped; Org text that would hold a heading or end its block is refused.
- `Operation::WrapInElement`, `Operation::UnwrapElement` and
  `Operation::SetElementName`: a run of sibling elements made the contents
  of a new block or drawer, a block or drawer taken out again keeping its
  contents, and a block or drawer renamed, its contents escaped or
  unescaped when it moves between code and Org text.
- `timestamp()`: a timestamp as Org writes one, from a `TimestampInput`,
  the text the operations that set a timestamp write.
- `Block::value()`: the body of a src, example or export block with its
  comma escaping undone, as `org-element` gives a block's `:value`;
  `unescape_code()` and `escape_code()` are Org's
  `org-unescape-code-in-string` and `org-escape-code-in-string`.
- `Operation::InsertKeyword`: a keyword line written at the head of the
  file, after its own property drawer and the keyword lines that lead it.
- `Document::heading_line()`: the headline line `Operation::InsertHeading`
  would write, checked the same way, for a caller that places the line
  itself.
- `PriorityAtom::from_cookie_value()`: the atom a `[#s]` cookie value names.
- `tag_group()`: a tag group as Org writes one, `:a:b:`.
- `LinkSearch`, with `LinkSearch::parse()`: a search inside a file read by
  its marker (`*` a heading, `#` a custom id, `(name)` a code reference,
  `/regexp/`, digits a line), as Org's `org-link-search` reads it, and
  written back by its `Display`; `file_link_path()` writes a `file:` link's
  path with its search.
- `Operation::InsertObject`, `Operation::WrapInObject` and
  `Operation::UnwrapObject`, with `ObjectInput`: a link, a radio target or a
  target written from Org's names at an offset or around a range, and
  removed again keeping its words. Each insert is checked against Org's
  object restrictions and by a trial parse; refusals are the new
  `OperationError::NotAllowedHere { kind, scope }` and
  `OperationError::CrossesObject`.
- `Operation::SetProperty` on a target of kind `DOCUMENT` edits the file's
  own property drawer, writing a new one at the start of the file.
  `Document::file_property_drawer()` and
  `Document::file_property_drawer_insert_point()` read it.
- `Document::radio_links()`: the text that matches a radio target of the
  file, as Org's syntax reads radio links, with `RadioLink`.
  `RadioTarget::key_range()` and `Target::name_range()`.
- `KeywordValue::words()`: a keyword's value split on ASCII whitespace, as
  Org's `split-string` splits a setting, each `ValueWord` with its text and
  range. The words carry no meaning; what one does is the caller's.

### Removed

- `StatisticsCookie::cookie_data()` and `CookieData`, deprecated in 0.1.5:
  what a property means is the caller's. Read `COOKIE_DATA` from the host
  task's property drawer instead.
- `quote_lesser_body()` and `unquote_lesser_body()`: the same rule as
  `escape_code()` and `unescape_code()`, which are now the one place it
  is written.

### Changed

- `escape_code()` and `unescape_code()` end a line where the parser
  does: at `\r\n`, `\r` or `\n`.

### Fixed

- A block (`#+begin_NAME` or `#+BEGIN:`) no longer ends past the next
  headline: Org finds headlines before anything inside them, so a block
  whose end line lies beyond one is unterminated and its opener reads as
  a paragraph, as Emacs reads it. Checked by the parity corpus
  (`heading-in-block`, `heading-in-dynamic-block`).


## [0.1.4] - 2026-11-12

### Fixed

- A headline's tags must end the line, as in Org: `* a :b: c` is all title,
  and in `* a :b: :c:` only `:c:` is tags. A tag group followed by more text
  was read as tags. `title_problem` no longer refuses a title holding such a
  group, since it reads back as title.

## [0.1.3] - 2026-11-11

### Added

- `Operation::SplitHeading`: the title after an offset becomes the title
  of a new heading at the same level after the subtree; the heading keeps
  its own text and children.
- `Operation::InsertSubtree`: Org text holding one or more subtrees is
  inserted at a `SubtreeDest`, every heading shifted by the same number of
  levels so the shallowest lands at the destination's level.
- `Operation::ReorderChildren`: an outline's direct children reordered by
  a permutation, each with its subtree and trailing blank lines.
- `Operation::ConvertToText`: a heading's title becomes a paragraph where
  the headline was, its metadata is dropped and its descendants are
  promoted one level; a title that would not read back as a paragraph is
  refused.
- `relevel_text`: Org text with every heading shifted so the shallowest is
  at a given level, read under a document's configuration.
- `OperationError::InvalidOffset`, `InvalidSubtree`, `InvalidOrder` and
  `InvalidText` for the new operations.

## [0.1.2] - 2026-11-08

### Fixed

- A missing headline prefix is inserted where Org reads it. Org reads the
  prefixes only in the order keyword, priority, `COMMENT`, but the insert
  point of every missing one was the title's start, so `SetTodoState` on
  `* [#A] Title` wrote `* [#A] TODO Title` (a title starting with `TODO`)
  and `SetPriority` on `* COMMENT Title` wrote `* COMMENT [#A] Title`. A
  missing prefix now goes before the first later prefix that is present:
  `* TODO [#A] Title`, `* [#A] COMMENT Title`.
- An insert at the title's start after a prefix with no space behind it
  (`* TODO`, an empty title) leads with a space, so `SetPriority` writes
  `* TODO [#A]` instead of `* TODO[#A]`.
- Typing or deleting a star in a headline re-nests it at once. The
  incremental reparse counted the star levels of the touched lines on both
  sides, but an empty old span (a pure insertion) counted none, so the
  widening stopped at the outline that was moving: after `** T` became
  `*** T` the heading stayed its parent's sibling until a full parse.

## [0.1.1] - 2026-10-26

### Fixed

- Plain links, inline babel calls (`call_`) and inline source blocks
  (`src_`) start wherever Org's word-start rule allows: after punctuation,
  quotes and brackets, not only after whitespace. `(https://example.com)`,
  `"https://example.com"`, `see:https://example.com` and `(call_f(1))` now
  parse as Org parses them, as does the plain link inside a rejected angle
  link (`<https://x` with `>` starting the next line).
- A plain link's path follows Org's rule for where it ends. Trailing
  punctuation other than `-` and `/` stays outside the link
  (`https://x.com/a*` is `https://x.com/a`), any of `<([` with any of `])>`
  makes a group (`a[1]`, `a(b]`), an unclosed or too-deep group ends the path
  instead of rejecting the link, and a path needs at least two characters.
- `SetLinkPath` on a plain link and `ConvertLinkShape` to a plain link refuse
  a path that would not read back as the whole link, instead of writing a
  shorter one.

## [0.1.0] - 2026-10-23

First public release.

### Added

- Lossless rowan CST parser for Org mode, covering the Org syntax
  specification: outlines, headings, inline tasks, planning, clocks, drawers
  and property drawers, blocks, LaTeX environments and fragments, keywords and
  affiliated keywords, babel calls, plain lists, tables, footnotes, links,
  citations, timestamps, markup, entities, macros, targets, export snippets
  and inline source blocks.
- Diagnostics for recoverable problems; parsing is infallible.
- In-buffer `#+TODO:`, `#+SEQ_TODO:` and `#+TYP_TODO:` vocabularies, plus a
  caller-supplied `ParseConfig`.
- Typed views over the tree, with ranges and insertion points for every part.
- Document queries: TODO state, priorities, tags with inheritance, properties
  with inheritance, macros, link abbreviations, footnotes, IDs.
- `Edit` and `EditSet`, `Document::apply`, and incremental reparse at outline
  granularity.
- Typed `Operation`s that compile to an `EditSet`.
- `PortableDocument` for moving a snapshot across threads.

[0.4.0]: https://github.com/vbuzin/orgcst/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/vbuzin/orgcst/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/vbuzin/orgcst/compare/v0.1.4...v0.2.0
[0.1.4]: https://github.com/vbuzin/orgcst/compare/v0.1.3...v0.1.4
[0.1.3]: https://github.com/vbuzin/orgcst/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/vbuzin/orgcst/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/vbuzin/orgcst/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/vbuzin/orgcst/releases/tag/v0.1.0
