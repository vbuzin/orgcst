//! Typed operations, compiled to an [`EditSet`].
//!
//! A caller names a change as an [`Operation`]. [`compile`] validates it
//! against one snapshot and is the only fallible step; [`Document::apply`]
//! then applies the set.
//!
//! The tests check every compiled set against an "envelope": the ranges and
//! insert points of the construct the operation targets, which its edits may
//! not leave.

mod arrange;
mod element;
mod field;
mod headline;
mod insert;
mod items;
mod locate;
mod metadata;
mod object;
mod restructure;
mod structure;
mod tables;
mod text;

#[cfg(test)]
mod envelope;

pub use arrange::{ElementDest, Insertion};
pub use element::{ElementInput, TableRowInput};
pub use insert::ObjectInput;
pub use items::{BulletStyle, BulletTerminator, ItemDest, ItemInput, SplitTo};
pub use locate::{NodeRef, SubtreeDest, apply_locating, payload_start};
pub use restructure::relevel_text;
pub use tables::{ColumnLayout, TableRowDest};

use crate::ast::{
    CheckboxState, CookieValue, Delay, LinkShape, Repeater, TimestampPoint, TimestampShape,
};
use crate::edit::{EditSet, EditSetError};
use crate::writer::{SynthesisError, TimestampProblem, TitleProblem, render_priority};
use crate::{Document, OrgSyntaxKind, PriorityAtom, PriorityProblem, TextRange, TextSize};
use std::fmt;

// ---------------------------------------------------------------------------
// Supporting input types
// ---------------------------------------------------------------------------

/// Three-state property-line edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropertyEdit {
    /// Remove the matching line; the last line removes the drawer.
    Delete,
    /// `None` writes `:KEY:` plus a newline; `Some(v)` writes `:KEY: v`
    /// plus a newline. `Some("")` is invalid.
    Set {
        /// The value to write; `None` writes the key alone.
        value: Option<String>,
    },
    /// `:KEY+: value`, which adds to the value the heading inherits rather
    /// than setting it: the last line of the key takes it, or a new line
    /// is written. An empty value is invalid.
    Append {
        /// The value to add.
        value: String,
    },
}

/// Per-slot patch on a planning line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotPatch<T> {
    /// Leave this slot's last-wins timestamp (or omit a bare keyword).
    Keep,
    /// Drop this slot.
    Clear,
    /// Write this value.
    Set(T),
}

/// Deadline / scheduled / closed patch. Every slot must be filled; there is
/// no default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanningPatch {
    /// Patch for the `DEADLINE:` slot.
    pub deadline: SlotPatch<TimestampInput>,
    /// Patch for the `SCHEDULED:` slot.
    pub scheduled: SlotPatch<TimestampInput>,
    /// Patch for the `CLOSED:` slot.
    pub closed: SlotPatch<TimestampInput>,
}

/// Timestamp to write: shape, civil points, optional repeater / delay / diary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimestampInput {
    /// How the timestamp is written.
    pub shape: TimestampShape,
    /// Date and optional time of the start. Required for every shape except
    /// [`TimestampShape::Diary`], where only its time is written.
    pub start: Option<TimestampPoint>,
    /// For a range shape, the second stamp; for a single stamp, the end of a
    /// time range on the start date, which must carry a time.
    pub end: Option<TimestampPoint>,
    /// Repeater, such as `+1w`. Not allowed on a diary timestamp.
    pub repeater: Option<Repeater>,
    /// Warning or delay period, such as `-2d`. Not allowed on a diary
    /// timestamp.
    pub delay: Option<Delay>,
    /// Sexp of a diary timestamp, written inside `<%%(` and `)>`; only for
    /// [`TimestampShape::Diary`].
    pub diary_sexp: Option<String>,
    /// The day name written after the start's date as given (`Wed`, `Mi`,
    /// whatever the caller's locale names it); `None` writes the date
    /// alone. Org gives the name no meaning: it is read and kept, never
    /// used. Not allowed on a diary timestamp.
    pub day_name: Option<String>,
    /// The day name after the end's date, for a range shape only.
    pub end_day_name: Option<String>,
}

/// A clock line's contents: `CLOCK: [ts]` while it runs, or
/// `CLOCK: [ts]--[ts] =>  H:MM` once it is closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClockInput {
    /// An inactive point for a running clock
    /// ([`TimestampShape::Inactive`]), or an inactive range for a closed one
    /// ([`TimestampShape::InactiveRange`]).
    pub timestamp: TimestampInput,
    /// For a closed clock, the duration written after `=>`, in whole
    /// minutes; `None` for a running one.
    pub minutes: Option<u32>,
}

/// Spec for a newly inserted heading. The level is written as given: compile
/// does not adjust the stars to the destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadingInput {
    /// Star count. `0` is [`OperationError::InvalidLevel`]; `>=` the
    /// snapshot's inline-task minimum is [`OperationError::WouldBreakInlineTask`].
    pub level: usize,
    /// Title text.
    pub title: String,
    /// TODO keyword; it must be in the snapshot's vocabulary.
    pub todo: Option<String>,
    /// Priority cookie value.
    pub priority: Option<PriorityAtom>,
    /// Whether to write the `COMMENT` marker.
    pub commented: bool,
    /// Tags, in order; empty writes no tag group.
    pub tags: Vec<String>,
}

// ---------------------------------------------------------------------------
// Operation / OperationError
// ---------------------------------------------------------------------------

/// A typed edit request. Compile is the only fallible step; apply of the
/// resulting [`EditSet`] is not.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Operation {
    /// Set or clear the TODO keyword. `None` clears. This does not cycle: the
    /// caller picks the next keyword.
    SetTodoState {
        /// The heading, inline task or outline.
        target: NodeRef,
        /// The new keyword; `None` clears it.
        state: Option<String>,
    },
    /// Set or clear the priority cookie. Cookie grammar is
    /// [`OperationError::InvalidPriority`]; a live `#+PRIORITIES:` range is
    /// [`OperationError::PriorityOutOfRange`].
    SetPriority {
        /// The heading, inline task or outline.
        target: NodeRef,
        /// The new priority; `None` removes the cookie.
        priority: Option<PriorityAtom>,
    },
    /// Replace the tag group. Empty `tags` clears it.
    SetTags {
        /// The heading, inline task or outline.
        target: NodeRef,
        /// The new tags, in order.
        tags: Vec<String>,
    },
    /// Replace the title content.
    ///
    /// A title that would re-parse as headline structure is
    /// [`OperationError::InvalidTitle`]. A leading word that looks like a TODO
    /// keyword, priority cookie or `COMMENT` is accepted when that slot is
    /// already filled, since it cannot be read as one.
    ///
    /// Filling an empty title is a zero-width insert, so batching it in
    /// [`compile_all`] with an insert of a missing TODO, priority or
    /// `COMMENT` on the same heading is [`OperationError::ConflictingInserts`].
    /// Apply them one after the other instead.
    SetTitle {
        /// The heading, inline task or outline.
        target: NodeRef,
        /// The new title text.
        title: String,
    },
    /// Set or clear the `COMMENT` marker.
    SetCommented {
        /// The heading, inline task or outline.
        target: NodeRef,
        /// Whether the marker is present afterwards.
        commented: bool,
    },

    /// Insert, update, or delete one property line (last line removes the
    /// drawer).
    ///
    /// A target of kind [`OrgSyntaxKind::DOCUMENT`] (`NodeRef::at(0,
    /// DOCUMENT)`) edits the file's own property drawer, the one before the
    /// first heading that only comments may precede; a new one is written at
    /// the very start of the file.
    SetProperty {
        /// The heading, inline task or outline whose drawer is edited, or
        /// the document for the file's drawer.
        target: NodeRef,
        /// Property key, without the colons.
        key: String,
        /// What to write or delete.
        edit: PropertyEdit,
    },
    /// Patch planning slots. Timestamps under [`SlotPatch::Keep`] are copied
    /// from the source; a rebuilt line uses the canonical keyword spellings.
    SetPlanning {
        /// The heading, inline task or outline whose planning line is patched.
        target: NodeRef,
        /// The change for each slot, boxed: three timestamps are the
        /// largest operation by far.
        patch: Box<PlanningPatch>,
    },

    /// Insert a heading at `at`, at the level given in `heading`. Find the
    /// new heading with [`payload_start`]; mapping the destination offset
    /// does not land on it.
    InsertHeading {
        /// Where to insert the heading.
        at: SubtreeDest,
        /// The heading to write.
        heading: HeadingInput,
    },
    /// Delete an outline's subtree (its full CST extent). Afterwards
    /// [`apply_locating`] on the target returns `None`.
    DeleteSubtree {
        /// The outline, or its heading.
        target: NodeRef,
    },
    /// Move a subtree: re-level its stars for the destination, insert the
    /// copy, delete the source. [`apply_locating`] on the target returns
    /// `None`; find the moved heading with [`payload_start`].
    MoveSubtree {
        /// The outline to move, or its heading.
        target: NodeRef,
        /// Where to move it.
        to: SubtreeDest,
    },
    /// Clone a subtree: re-level like a move, but only insert. The target
    /// still resolves to the original; find the copy with [`payload_start`].
    CloneSubtree {
        /// The outline to copy, or its heading.
        target: NodeRef,
        /// Where to insert the copy.
        to: SubtreeDest,
    },
    /// Remove `by` stars from this heading, or the whole subtree. `by == 0`
    /// is an empty set.
    Promote {
        /// The outline, or its heading.
        target: NodeRef,
        /// Whether the descendants are promoted too.
        with_subtree: bool,
        /// Number of stars to remove.
        by: usize,
    },
    /// Add `by` stars to this heading, or the whole subtree. `by == 0` is
    /// an empty set.
    Demote {
        /// The outline, or its heading.
        target: NodeRef,
        /// Whether the descendants are demoted too.
        with_subtree: bool,
        /// Number of stars to add.
        by: usize,
    },
    /// Split a heading's title at `at`: the title before it stays, the rest
    /// becomes the title of a new heading at the same level after the
    /// subtree. The heading's own text and children stay with it; its TODO
    /// keyword, priority and tags are not copied. Space around the cut is
    /// dropped. `at` must lie in the title's content, ends included
    /// ([`OperationError::InvalidOffset`]); a part that would not read back
    /// as a title is [`OperationError::InvalidTitle`]. Find the new heading
    /// with [`payload_start`] at the outline's `insert_after` point.
    SplitHeading {
        /// The outline, or its heading.
        target: NodeRef,
        /// Where the title is cut, in snapshot coordinates.
        at: TextSize,
    },
    /// Insert Org text holding one or more subtrees at `at`, every heading
    /// shifted by the same number of levels so the shallowest lands at the
    /// destination's level (see [`relevel_text`]). Leading blank lines are
    /// dropped; text before the first heading, or no heading at all, is
    /// [`OperationError::InvalidSubtree`]. Find the first inserted heading
    /// with [`payload_start`].
    InsertSubtree {
        /// Where the subtrees go.
        at: SubtreeDest,
        /// The Org text, read under the snapshot's configuration.
        text: String,
    },
    /// Reorder an outline's direct children: the child at `order[i]` goes
    /// `i`-th. Each child moves with its subtree and trailing blank lines.
    /// `order` must be a permutation of the children's indices
    /// ([`OperationError::InvalidOrder`]); the identity is an empty set.
    ReorderChildren {
        /// The outline, or its heading.
        target: NodeRef,
        /// The new order, as indices into the current children.
        order: Vec<usize>,
    },
    /// Turn a heading into text: its title becomes a paragraph where the
    /// headline was, its TODO keyword, priority, tags, planning line and
    /// property drawer are dropped, its own text stays, and every
    /// descendant is promoted one level. Blank lines keep the paragraph
    /// apart from text before and after it. A title that would not read
    /// back as a paragraph (a list item, a table row, a keyword) is
    /// [`OperationError::InvalidText`]. An empty title writes no paragraph.
    ConvertToText {
        /// The outline, or its heading.
        target: NodeRef,
    },

    /// Cycle an item checkbox. An unchecked box becomes checked and back; a
    /// partial box becomes checked; an item without a box gains a checked
    /// one. Parent checkboxes and statistics cookies are not updated.
    ToggleCheckbox {
        /// The list item.
        target: NodeRef,
    },
    /// Set an item's checkbox: `Some` writes `[ ]`, `[X]` or `[-]`, adding
    /// a box where the item has none; `None` removes the box and the space
    /// after it. Setting the state a box already has is an empty set. Parent
    /// checkboxes and statistics cookies are not updated: what a box counts
    /// toward is the caller's.
    SetCheckbox {
        /// The list item.
        target: NodeRef,
        /// The box's new state, or `None` for no box.
        state: Option<CheckboxState>,
    },
    /// Rewrite a statistics cookie with `value`: `[done/total]`, `[n%]` or
    /// a form with a number left out. The shape follows the value, so a
    /// fraction can become a percentage. Writing what is there is an empty
    /// set.
    SetCookie {
        /// The `STATISTICS_COOKIE` object.
        target: NodeRef,
        /// What the cookie reads.
        value: CookieValue,
    },
    /// Write a new item at `at`. The item takes the bullet of the item it is
    /// written beside, or of its parent when it starts a sub-list, and the
    /// list it joins is written back as Org's list commands write a list
    /// (`org-list-write-struct`): its bullets follow its first item and are
    /// numbered from it or from a counter, each sub-list is indented under
    /// its parent's text, one space follows each bullet, and an item's other
    /// lines move with its text. Parent checkboxes and statistics cookies
    /// are not updated.
    ///
    /// [`OperationError::NotAllowedHere`] when the result would not read
    /// back as the items written; [`OperationError::InvalidText`] for a
    /// term holding a line break.
    InsertItem {
        /// Where the item goes.
        at: ItemDest,
        /// What it holds.
        item: ItemInput,
    },
    /// Split an item at `at`, an offset in its first paragraph's text: what
    /// follows `at` in the paragraph becomes a new item with `checkbox` and
    /// `tag`, written where `to` says. The item keeps its sub-items and
    /// anything after its first paragraph. The list is written back as for
    /// [`Self::InsertItem`].
    ///
    /// [`OperationError::InvalidOffset`] when `at` is not in the first
    /// paragraph's text (before it, in the bullet, the box or the term);
    /// [`OperationError::NotAllowedHere`] as for [`Self::InsertItem`].
    SplitItem {
        /// The item.
        target: NodeRef,
        /// Where it splits.
        at: TextSize,
        /// Where the rest goes.
        to: SplitTo,
        /// The new item's check box.
        checkbox: Option<CheckboxState>,
        /// The new item's term; `Some("")` writes an empty one.
        tag: Option<String>,
    },
    /// Join the item that follows `target` in the document to it: that
    /// item's text, its counter and box left out, is written at the end of
    /// `target`'s last line before it, the blank lines between removed; its
    /// other lines become `target`'s, and its sub-items keep their place,
    /// at most one level under `target`. The list is written back as for
    /// [`Self::InsertItem`].
    ///
    /// [`OperationError::NotAllowedHere`] when no item follows in the list,
    /// or the line before it is not `target`'s own.
    JoinItems {
        /// The item joined into.
        target: NodeRef,
    },
    /// Make an item, with its sub-items, the last sub-item of the item
    /// before it, as `org-indent-item-tree` does. The list is written back
    /// as for [`Self::InsertItem`].
    ///
    /// [`OperationError::NotAllowedHere`] for the first item of a list.
    IndentItem {
        /// The item.
        target: NodeRef,
    },
    /// Move an item, with its sub-items, one level out, after its parent;
    /// the items after it in its list become its sub-items, as
    /// `org-outdent-item-tree` does. The list is written back as for
    /// [`Self::InsertItem`].
    ///
    /// [`OperationError::NotAllowedHere`] for an item in a top-level list.
    OutdentItem {
        /// The item.
        target: NodeRef,
    },
    /// Make an item's first line a line of text where the item was: in its
    /// parent item, or between two lists for a top-level item. What follows
    /// the bullet is kept as written; the item's other lines go with it,
    /// and its sub-items move one level out, into the list after it. The
    /// lists are written back as for [`Self::InsertItem`].
    ///
    /// [`OperationError::NotAllowedHere`] when the result would not read
    /// back as the items left.
    ConvertItemToText {
        /// The item.
        target: NodeRef,
    },
    /// Move an item, with its sub-items, to `to`, an item of the same
    /// outermost list: before it, after it and its sub-items, or as its
    /// first sub-item, at that item's depth or one deeper. Swapped with the
    /// item next to it in its list, the lines between them stay where they
    /// are, as `org-move-item-up` and `-down` write it; moved into another
    /// list or level, it takes the bullet of the item it goes beside or
    /// before. The blank lines that end it stay where they were. The list
    /// is written back as for [`Self::InsertItem`].
    ///
    /// [`OperationError::NotAllowedHere`] when `to` is in another list, in
    /// the item itself, or the result would not read back as the items
    /// moved.
    MoveItem {
        /// The item.
        target: NodeRef,
        /// Where it goes.
        to: ItemDest,
    },
    /// Write a copy of an item, with its sub-items, at `to`, an item of the
    /// same outermost list, as [`Self::MoveItem`] places it. Each line of
    /// the copy sits under its item's text as it did in the original. The
    /// list is written back as for [`Self::InsertItem`].
    ///
    /// [`OperationError::NotAllowedHere`] as for [`Self::MoveItem`].
    CloneItem {
        /// The item.
        target: NodeRef,
        /// Where the copy goes.
        to: ItemDest,
    },
    /// Remove an item with its sub-items. The blank lines after it go with
    /// it, or, for the last item of its list, the blank lines before it.
    /// The list is written back as for [`Self::InsertItem`]; removing the
    /// only item of a list removes the list's lines.
    ///
    /// [`OperationError::NotAllowedHere`] when the result would not read
    /// back as the items left.
    DeleteItem {
        /// The item.
        target: NodeRef,
    },
    /// Make the lines that `range` covers items with `bullet` and
    /// `checkbox`, at their paragraph's indentation, as `org-toggle-item`
    /// makes a region of text items: the lines of a paragraph, or of a run
    /// of sibling paragraphs, blank lines between them kept. In an item,
    /// they become its sub-items. A list just before or after them at the
    /// same indentation takes them in, and the list is written back as for
    /// [`Self::InsertItem`], its own bullets kept. A paragraph's other
    /// lines stay text.
    ///
    /// [`OperationError::InvalidOffset`] when `range` does not start a line
    /// of a paragraph, or reaches past the paragraphs after it into another
    /// element; [`OperationError::NotAllowedHere`] when the lines would not
    /// read back as items.
    ConvertToItems {
        /// The lines, from the start of the first.
        range: TextRange,
        /// Their bullet.
        bullet: BulletStyle,
        /// Their check box.
        checkbox: Option<CheckboxState>,
    },
    /// Give every item of a list `bullet`, numbered from its first item or
    /// a counter, and write the list back as for [`Self::InsertItem`]. Its
    /// sub-lists keep their bullets.
    ///
    /// [`OperationError::NotAllowedHere`] when the list would not read back
    /// with that bullet: a star at column 0, a letter where alphabetical
    /// bullets are not allowed, a number on a list whose items have terms.
    SetListBullet {
        /// The plain list.
        target: NodeRef,
        /// The bullet.
        bullet: BulletStyle,
    },
    /// Write a new row of a table at `at`: a data row holding the given
    /// cells and an empty one for each column it leaves out, or a rule row
    /// of one part per column. It is written unpadded, `| a | b |`,
    /// indented as the table's first row; the other rows are left as
    /// written ([`Document::align_table`] pads them).
    ///
    /// [`OperationError::InvalidText`] for a cell holding a pipe or a line
    /// break; what surrounds a cell's text is padding and is not written.
    /// [`OperationError::NotAllowedHere`] when `at` names a row of another
    /// table.
    InsertTableRow {
        /// Where the row goes.
        at: TableRowDest,
        /// What it holds.
        row: TableRowInput,
    },
    /// Remove a table's row, data or rule, with its line.
    ///
    /// [`OperationError::NotAllowedHere`] for a table's only row: a table
    /// is removed whole as an element.
    DeleteTableRow {
        /// The row.
        target: NodeRef,
    },
    /// Move a table's row, its line as written, to `to`, a row of the same
    /// table, as `org-table-move-row` moves one. Moving it beside itself is
    /// an empty set.
    ///
    /// [`OperationError::NotAllowedHere`] when `to` names a row of another
    /// table.
    MoveTableRow {
        /// The row.
        target: NodeRef,
        /// Where it goes.
        to: TableRowDest,
    },
    /// Write a copy of a table's row, its line as written, at `to`, a row
    /// of the same table.
    ///
    /// [`OperationError::NotAllowedHere`] as for [`Self::MoveTableRow`].
    CloneTableRow {
        /// The row.
        target: NodeRef,
        /// Where the copy goes.
        to: TableRowDest,
    },
    /// Write a run of a table's rows in a new order: `rows` names every row
    /// of a run that follows one another in the table, each once, in the
    /// order they are written. Each row keeps its line as written; a sort
    /// is the caller's order.
    ///
    /// [`OperationError::InvalidOrder`] when `rows` is empty, names a row
    /// twice, rows of two tables, or rows that are not one run.
    ReorderTableRows {
        /// The rows, in their new order.
        rows: Vec<NodeRef>,
    },
    /// Write an empty column into a table before its column `at`, or after
    /// its last when `at` is the number of columns, as
    /// `org-table-insert-column` writes one: every data row is written
    /// with a cell for every column, and every rule row with one part more.
    /// Rows are written as for [`Self::InsertTableRow`].
    ///
    /// [`OperationError::InvalidOffset`] when `at` is past the last column.
    InsertTableColumn {
        /// The table.
        target: NodeRef,
        /// The column it goes before.
        at: usize,
    },
    /// Remove a table's column, the cells in it and a part of every rule
    /// row. Rows are written as for [`Self::InsertTableColumn`].
    ///
    /// [`OperationError::InvalidOffset`] when there is no such column;
    /// [`OperationError::NotAllowedHere`] for a table's only column: a
    /// table is removed whole as an element.
    DeleteTableColumn {
        /// The table.
        target: NodeRef,
        /// The column, from 0.
        column: usize,
    },
    /// Move a table's column so it becomes column `to`. Rows are written as
    /// for [`Self::InsertTableColumn`]; moving a column to where it is is
    /// an empty set.
    ///
    /// [`OperationError::InvalidOffset`] when either column does not exist.
    MoveTableColumn {
        /// The table.
        target: NodeRef,
        /// The column moved, from 0.
        column: usize,
        /// Where it goes, from 0, counted with it taken out.
        to: usize,
    },
    /// Set the text of a data row's cell in `column`, adding empty cells to
    /// reach it in a short row. The row is written as for
    /// [`Self::InsertTableRow`]; writing the text a cell holds is an empty
    /// set. A column's cookie (`<10>`, `<r>`) is a cell's text like any
    /// other ([`crate::ColumnCookie::written`]).
    ///
    /// [`OperationError::InvalidText`] as for [`Self::InsertTableRow`].
    SetTableCell {
        /// The data row.
        target: NodeRef,
        /// The column, from 0.
        column: usize,
        /// The cell's text.
        text: String,
    },
    /// Replace the keyword value. An empty `value` removes it, leaving
    /// `#+KEY:\n`. Newlines are [`OperationError::InvalidKeyword`].
    ///
    /// Setting keywords such as `#+TODO:` are edited like any other keyword;
    /// [`Document::apply`] re-resolves the settings from the new text.
    SetKeyword {
        /// The keyword line.
        target: NodeRef,
        /// The new value.
        value: String,
    },
    /// Remove a keyword line whole: from its start to the end of its line,
    /// its newline included. The blank lines after it stay.
    RemoveKeyword {
        /// The keyword line.
        target: NodeRef,
    },
    /// Change one word of a keyword's value, the value split on ASCII
    /// whitespace as Org splits a setting's value
    /// ([`crate::KeywordValue::words`]): the other words and the space
    /// between them kept as written. A word that is empty or holds
    /// whitespace is [`OperationError::InvalidKeyword`]; an index past the
    /// last word is [`OperationError::InvalidOffset`]. Taking out the only
    /// word leaves `#+KEY:`, as [`Operation::SetKeyword`] leaves an emptied
    /// value.
    EditKeywordWord {
        /// The keyword line.
        target: NodeRef,
        /// The word added, replaced or taken out.
        edit: WordEdit,
    },
    /// Write a keyword line, `#+KEY: value`, at the head of the file: after
    /// the file's own property drawer, if it has one, and after the keyword
    /// lines that lead the file. Org reads a setting anywhere in the file;
    /// the head is where a new one is written. An empty `value` writes
    /// `#+KEY:`, as [`Operation::SetKeyword`] leaves an emptied one. A key
    /// that is empty, holds whitespace or a colon, or a value with a
    /// newline, is [`OperationError::InvalidKeyword`].
    InsertKeyword {
        /// The keyword's key, as written (`TITLE`).
        key: String,
        /// Its value.
        value: String,
    },
    /// Replace the link path. Pass the unescaped path; a bracket link escapes
    /// it on write.
    ///
    /// [`OperationError::InvalidLink`] on an empty path, a newline, `>` in an
    /// angle link, a plain-link path that would re-parse as other syntax
    /// (`*` or `#+` near the start of a line, `[[` or `<` anywhere) or would
    /// not read back as the whole plain link (no registered `TYPE:`, or a
    /// tail such as trailing punctuation that Org leaves outside the link),
    /// or [`LinkShape::Radio`].
    SetLinkPath {
        /// The link.
        target: NodeRef,
        /// The new path, unescaped.
        path: String,
    },
    /// Set or clear a bracket link description. Angle, plain, and radio are
    /// [`OperationError::PartNotApplicable`]. Newlines, `]]`, or a trailing
    /// `]` in `description` are [`OperationError::InvalidLink`].
    SetLinkDescription {
        /// The bracket link.
        target: NodeRef,
        /// The new description; `None` removes it.
        description: Option<String>,
    },
    /// Rebuild the whole link construct as `to`. [`LinkShape::Radio`] is
    /// [`OperationError::InvalidLink`], and so is [`LinkShape::Plain`] when
    /// the path would not read back as the whole plain link. Same shape is a
    /// no-op.
    ///
    /// The writer rejects an angle or plain path that would not survive a
    /// re-parse (empty path, newline, `>` in an angle link, other syntax in a
    /// plain one) with [`OperationError::InvalidLink`].
    ///
    /// This replaces the whole construct in place. [`NodeRef::of`] is
    /// [`crate::Bias::Right`] at construct start, which maps to the end of the
    /// new bytes; to find the rewritten `LINK`, map [`crate::Bias::Left`] at
    /// construct start instead.
    ConvertLinkShape {
        /// The link.
        target: NodeRef,
        /// The shape to write.
        to: LinkShape,
    },

    /// Insert an object at `at`, written from Org's names.
    ///
    /// The object starts at `at` mapped with [`crate::Bias::Left`] through the
    /// set. Refused with [`OperationError::NotAllowedHere`] when the scope at
    /// `at` does not admit the object, or when the text would not read back
    /// with the object exactly there and every other node as it was. On a
    /// blank line, or anywhere else among elements, the object starts a
    /// paragraph of its own; one that would join two paragraphs is refused.
    /// Markup whose contents cannot be written is
    /// [`OperationError::InvalidMarkup`].
    InsertObject {
        /// Where the object is written.
        at: TextSize,
        /// What is written.
        object: ObjectInput,
    },
    /// Make the text in `range` the contents of a new object: a link's
    /// description, a radio target's or a target's text, the contents of
    /// markup, a LaTeX fragment's body. The text itself is not touched.
    /// Code, verbatim and a LaTeX fragment make it their value, so objects in
    /// it become text.
    ///
    /// [`OperationError::CrossesObject`] when the range cuts through another
    /// object; [`OperationError::NotAllowedHere`] when the scope does not
    /// admit the object or the range holds an object the new one's contents
    /// may not (a link inside a link's description); `InvalidLink`,
    /// `InvalidText` or `InvalidMarkup` when the text cannot be the object's
    /// contents (a line break, `]]` in a description, whitespace at the edge
    /// of markup).
    WrapInObject {
        /// The text to wrap.
        range: TextRange,
        /// The object; its own text argument is empty or `None`.
        object: ObjectInput,
    },
    /// Remove a link, a radio target, a target, markup or a LaTeX fragment
    /// and keep its words: a link's description, else its path; a target's
    /// text; the contents of markup, which read as whatever they are without
    /// the markers; a fragment's body, which reads as text (a command is its
    /// body, so nothing changes).
    ///
    /// [`OperationError::InvalidLink`] for a plain link, or a link whose
    /// path would read back as a link anyway (a URL).
    UnwrapObject {
        /// The object.
        target: NodeRef,
    },

    /// Make the elements in `range` the contents of a new block, drawer or
    /// LaTeX environment. `range` runs from the first element's start to the
    /// last one's end, all of them siblings: from its affiliated keywords,
    /// which then go inside, or from its own first line, so that they stay
    /// before the new element and are its. Blank lines after the last one
    /// stay after the new element.
    /// The markers take the first line's indentation. In a src, example or
    /// export block the contents are escaped as code
    /// ([`crate::escape_code`]); a LaTeX environment holds them as written.
    ///
    /// [`OperationError::InvalidOffset`] when `range` does not hold a run of
    /// whole sibling elements; [`OperationError::InvalidText`] when
    /// `element` is not a block, a drawer or a LaTeX environment with empty
    /// contents, or its name cannot be written;
    /// [`OperationError::NotAllowedHere`] when the result would not read
    /// back as the new element holding the run, every other node as it was
    /// (a drawer inside a drawer, a block inside one of its own name, LaTeX
    /// holding its own end line), or the run would not keep its elements
    /// inside it: a verse holds only text, so only paragraphs become its
    /// lines.
    WrapInElement {
        /// The run of elements to wrap.
        range: TextRange,
        /// The block or drawer, its contents empty.
        element: ElementInput,
    },
    /// Make the element right after a block or a drawer part of it: the end
    /// line moves past that element, and the blank lines after it stay
    /// after the block. In a src, example or export block the element's text
    /// is escaped as code.
    ///
    /// [`OperationError::InvalidOffset`] when nothing follows it in its
    /// container; [`OperationError::NotAllowedHere`] when the result would
    /// not read back as the block holding its contents and that element (a
    /// heading, a drawer in a drawer); a dynamic block is
    /// [`OperationError::WrongKind`].
    ExtendElement {
        /// The block or drawer.
        target: NodeRef,
    },
    /// Close a block or a drawer that is never closed, so that it reads as
    /// one: its begin line starts at `at`, where the parser's diagnostic
    /// for it starts, and its end line, by the begin line's name and case,
    /// is written after the text read with the begin line as one paragraph
    /// (up to a blank line, a heading or another element), so the blank
    /// lines after it stay after the element.
    ///
    /// [`OperationError::InvalidOffset`] when no block or drawer that is
    /// never closed begins at `at`; [`OperationError::NotAllowedHere`] when
    /// the result would not read back as that element, closed (a name the
    /// diagnostic holds cut short among them).
    CloseElement {
        /// The start of the begin line.
        at: TextSize,
    },
    /// Remove a block's, a drawer's or a LaTeX environment's begin and end
    /// lines and keep its contents where it was: code with its escaping
    /// undone, Org text and LaTeX as written. Affiliated keywords before it
    /// stay, and so does the blank line after it. A dynamic block is
    /// [`OperationError::WrongKind`].
    UnwrapElement {
        /// The block, drawer or LaTeX environment.
        target: NodeRef,
    },
    /// Rename a block (both its begin and its end line) or a drawer. A block
    /// renamed between a kind that holds code (src, example, export) and one
    /// that holds Org text has its contents escaped or unescaped to match.
    /// A rename whose contents would not keep their elements (a quote holding
    /// a list turned into a verse) is [`OperationError::NotAllowedHere`].
    /// A dynamic block is [`OperationError::WrongKind`]; a name that would
    /// not read back as the block's or the drawer's name (empty, holding
    /// whitespace) is [`OperationError::InvalidText`].
    SetElementName {
        /// The block or drawer.
        target: NodeRef,
        /// The new name.
        name: String,
    },

    /// Turn a block or a LaTeX environment into the block or LaTeX
    /// environment `element` names, its contents empty: what it holds is
    /// kept, code unescaped coming out of a src, example or export block and
    /// escaped going into one ([`crate::escape_code`]), Org text and LaTeX
    /// as written. The begin line is written from `element` (a block's
    /// parameters included) and the end line by its name, both with the
    /// begin line's indentation. Affiliated keywords before it stay, and so
    /// do the blank lines after it.
    ///
    /// A drawer or a dynamic block is [`OperationError::WrongKind`];
    /// [`OperationError::InvalidText`] when `element` is not a block or a
    /// LaTeX environment with empty contents, or its name cannot be written;
    /// [`OperationError::NotAllowedHere`] when the result would not read
    /// back as the new element holding the same text, every other node as
    /// it was: Org text holding a heading line or its own end line, LaTeX
    /// holding `\end{NAME}`, or a body whose elements the new block would
    /// not keep (a list in a verse).
    ConvertElement {
        /// The block or LaTeX environment.
        target: NodeRef,
        /// The block or LaTeX environment it becomes, its contents empty.
        element: ElementInput,
    },
    /// Write `element` on the blank line that starts at `at`, which it
    /// replaces, at that line's indentation. A blank line is written before
    /// or after it only where the element would otherwise not read back as
    /// itself or would join what is beside it. [`Document::insertion`] says
    /// beforehand which container the element joins, or which it ends. The
    /// new element starts at `at`, or one line below when a blank line was
    /// written before it.
    ///
    /// [`OperationError::InvalidOffset`] when `at` does not start a blank
    /// line; [`OperationError::NotAllowedHere`] where elements cannot be
    /// written (inside a src, example, export or comment block, a LaTeX
    /// environment, a property drawer, a table or fixed-width lines) or the
    /// element would not read back as itself with every other element as it
    /// was; [`OperationError::InvalidText`] as [`Document::element_lines`].
    InsertElement {
        /// The start of the blank line.
        at: TextSize,
        /// What is written.
        element: ElementInput,
    },
    /// Remove a run of sibling elements and the blank lines the last one
    /// owns; the blank lines stay when removing them would join what is
    /// left before and after the run. `range` runs from the first element's
    /// start (its affiliated keywords included) to the last one's end, as
    /// for [`Self::WrapInElement`].
    ///
    /// [`OperationError::InvalidOffset`] when `range` is not a run of whole
    /// sibling elements; [`OperationError::NotAllowedHere`] when what is left
    /// would still join.
    DeleteElement {
        /// The run of elements.
        range: TextRange,
    },
    /// Move a run of sibling elements, their affiliated keywords with them,
    /// to `to`, as `org-drag-element-backward` and `-forward` move an
    /// element past its neighbour: the blank lines between the run and the
    /// element it passes stay between them. Anywhere else, the run takes the
    /// blank lines it owns, or the fewest that keep it apart. Find the moved
    /// run where the destination's offset maps to.
    ///
    /// [`OperationError::InvalidOffset`] when `range` is not a run of whole
    /// sibling elements; [`OperationError::WouldContainSelf`] for a
    /// destination inside the run; [`OperationError::NotAllowedHere`] when the
    /// run would not read back as the same elements in that container with
    /// every other element as it was (a list one blank line before another,
    /// a paragraph after a footnote definition or a `#+NAME:` line).
    MoveElement {
        /// The run of elements.
        range: TextRange,
        /// Where it goes.
        to: ElementDest,
    },
    /// Copy a run of sibling elements to `to`, as [`Self::MoveElement`]
    /// writes it, the original kept.
    CloneElement {
        /// The run of elements.
        range: TextRange,
        /// Where the copy goes.
        to: ElementDest,
    },
    /// Make a paragraph in a section a headline of `level`: its first line
    /// is the title, and the rest of it, with every element after it in the
    /// section, is the new headline's section, as Org reads what follows a
    /// headline.
    ///
    /// [`OperationError::WrongKind`] when `target` is not a paragraph;
    /// [`OperationError::NotAllowedHere`] for a paragraph that is not
    /// directly in a section, or has affiliated keywords; the errors of
    /// [`Self::InsertHeading`] for the level and the title.
    ConvertToHeading {
        /// The paragraph.
        target: NodeRef,
        /// The headline's level.
        level: usize,
    },

    /// Replace `range`, inside a src, example or export block's body, with
    /// `replacement` as code: every line the edit leaves whose first
    /// characters after spaces and tabs are `*` or `#+` gains a comma, as
    /// Org escapes code ([`escape_code`](crate::escape_code)), so the block
    /// still holds it. A line already escaped is kept as written, and only
    /// the lines the edit touches are looked at.
    ///
    /// [`OperationError::WrongKind`] when `target` is another kind of
    /// block; [`OperationError::InvalidOffset`] when `range` is not inside
    /// the body; [`OperationError::NotAllowedHere`] when the result would
    /// not read back as the block (its last line joined to its end line).
    ReplaceCode {
        /// The block.
        target: NodeRef,
        /// Bytes to replace, in snapshot coordinates.
        range: TextRange,
        /// Code written in their place, unescaped.
        replacement: String,
    },
    /// Replace what a block's begin line holds after its name: a src
    /// block's language, switches and header arguments, an export block's
    /// backend, a special block's parameters. An empty `data` leaves the
    /// name alone on the line.
    ///
    /// [`OperationError::WrongKind`] for a dynamic block or another node;
    /// [`OperationError::InvalidText`] for a line break;
    /// [`OperationError::NotAllowedHere`] when the begin line would not read
    /// back as the same block with that data.
    SetBlockData {
        /// The block.
        target: NodeRef,
        /// The rest of the begin line, as written.
        data: String,
    },
    /// Set, add or remove an element's affiliated keyword `key` (`NAME`,
    /// `CAPTION`, `HEADER`, `ATTR_<BACKEND>` or another Org affiliates), its
    /// synonyms matched as Org matches them (`#+TBLNAME:` is a `NAME`). With
    /// a value, the last such line takes it, or a new line is written as the
    /// element's last affiliated keyword; with `None`, every such line goes.
    ///
    /// [`OperationError::WrongKind`] when `target` is not an element that
    /// takes affiliated keywords; [`OperationError::InvalidKeyword`] for a
    /// key that is empty or holds whitespace or a colon, or a value with a
    /// line break; [`OperationError::NotAllowedHere`] when the line would not
    /// read back as the element's (a key Org does not affiliate).
    SetAffiliated {
        /// The element.
        target: NodeRef,
        /// The keyword's key, as written (`NAME`).
        key: String,
        /// The value, or `None` to remove the keyword.
        value: Option<String>,
    },
    /// Set, change or remove the argument `key` of an element's
    /// `#+ATTR_<BACKEND>:` line, in the `:key value` notation
    /// ([`set_argument`](crate::set_argument)). The last such line the element
    /// has is changed; with none, a new one is written as the element's last
    /// affiliated keyword. A line left with no argument is removed.
    ///
    /// [`OperationError::WrongKind`] when `target` is not an element that
    /// takes affiliated keywords; [`OperationError::InvalidKeyword`] for a
    /// backend that is empty or holds anything but letters, digits, `-` and
    /// `_`; [`OperationError::InvalidText`] for a key or a value the
    /// notation cannot hold.
    SetAttribute {
        /// The element.
        target: NodeRef,
        /// The backend after `ATTR_`, as written (`html`, `LATEX`).
        backend: String,
        /// The argument's key, without its colon.
        key: String,
        /// The value, or `None` to remove the argument.
        value: Option<String>,
    },

    /// Write a clock line first in the drawer named `drawer` under a heading
    /// or an inline task, as `org-clock-in` writes a new clock first. When
    /// the entry has no such drawer, the drawer is written with the line in
    /// it where a log drawer goes ([`crate::Task::log_drawer_insert_point`]):
    /// after the property drawer, else after the planning line, else after
    /// the heading. The line is written by [`crate::clock`].
    ///
    /// [`OperationError::InvalidClock`] for a clock the writer refuses,
    /// [`OperationError::InvalidTimestamp`] for its stamps, and
    /// [`OperationError::InvalidText`] for a drawer name that would not read
    /// back as one.
    InsertClock {
        /// The heading or inline task.
        target: NodeRef,
        /// The drawer's name, between its colons (`LOGBOOK`).
        drawer: String,
        /// The line.
        clock: ClockInput,
    },

    /// Replace `range` with `replacement`, for typing, pasting or any change
    /// the caller computes itself. Identical bytes compile to an empty set.
    ReplaceText {
        /// Bytes to replace, in snapshot coordinates.
        range: TextRange,
        /// Text written in their place.
        replacement: String,
    },
}

/// One word of a keyword's value changed ([`Operation::EditKeywordWord`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WordEdit {
    /// A word after the last one, a space between them.
    Append(String),
    /// The word at `index` replaced by `word`.
    Replace {
        /// Which word, counting from 0.
        index: usize,
        /// What it becomes.
        word: String,
    },
    /// The word at `index` taken out with the space before it, or after
    /// it for the first word.
    Remove {
        /// Which word, counting from 0.
        index: usize,
    },
}

/// Why [`compile`] / [`compile_all`] rejected an operation.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum OperationError {
    /// `target` does not name a live node of the requested kind.
    StaleTarget,
    /// The node is live but this operation does not accept it.
    WrongKind {
        /// The kinds this operation accepts.
        expected: &'static [OrgSyntaxKind],
        /// The kind of the node found.
        actual: OrgSyntaxKind,
    },
    /// Not in the snapshot's TODO vocabulary, or empty / whitespace.
    UnknownTodoKeyword(String),
    /// Cookie grammar is valid but outside the declared `#+PRIORITIES:` range.
    PriorityOutOfRange(PriorityAtom),
    /// Cookie grammar rejected the atom (letter not A-Z, number above 64).
    InvalidPriority,
    /// Tag name failed [`crate::is_valid_tag_name`].
    InvalidTag(String),
    /// A `#+TAGS:` group that cannot be written: one with neither a group
    /// tag nor its tags excluding each other reads back as another shape.
    InvalidTagGroup,
    /// A name Org cannot read as one TODO keyword on a `#+TODO:` line:
    /// empty, with whitespace, a parenthesis or a bar.
    InvalidTodoKeyword(String),
    /// Three priority atoms that do not make one run.
    InvalidPriorityRange(PriorityProblem),
    /// Title would re-parse as headline structure.
    InvalidTitle(TitleProblem),
    /// Heading level was 0.
    InvalidLevel,
    /// Promote would drop a heading below level 1.
    CannotPromote,
    /// New level would parse as an inline task.
    WouldBreakInlineTask,
    /// Move destination is the source outline or a descendant.
    WouldContainSelf,
    /// Two empty-range inserts at the same offset in one [`compile_all`] batch.
    ConflictingInserts {
        /// Where both inserts land.
        offset: TextSize,
    },
    /// The property key is empty, contains whitespace, ends in `+`, or is
    /// `END`.
    InvalidPropertyKey(String),
    /// The value for this property key is empty or spans more than one line.
    InvalidPropertyValue(String),
    /// Planning line could not be synthesised (empty or duplicate slot).
    InvalidPlanning,
    /// Timestamp spec failed synthesis.
    InvalidTimestamp(TimestampProblem),
    /// A clock line's shape and its duration disagree: a running clock is
    /// an inactive point with no duration, a closed one an inactive range
    /// with one.
    InvalidClock,
    /// Keyword value is not writable.
    InvalidKeyword,
    /// Link path, description, or shape is not writable.
    InvalidLink,
    /// Markup is not writable: its contents, or the characters around the
    /// place it would be written ([`crate::MarkupProblem`]).
    InvalidMarkup(crate::MarkupProblem),
    /// This part cannot exist on the construct's current shape.
    PartNotApplicable,
    /// The offset is not inside the part the operation cuts.
    InvalidOffset,
    /// The text holds no heading, or text before its first one.
    InvalidSubtree,
    /// The order is not a permutation of the children.
    InvalidOrder,
    /// The text would not read back as the construct it is written as.
    InvalidText,
    /// A construct of `kind` may not be written in `scope` (Org's object
    /// restrictions, or what an element may hold), or would not read back
    /// there.
    NotAllowedHere {
        /// The construct.
        kind: OrgSyntaxKind,
        /// The innermost node at the site.
        scope: OrgSyntaxKind,
    },
    /// The range cuts through an object instead of holding it whole.
    CrossesObject,
    /// Coordinate validation failed ([`EditSet::new`]).
    EditSet(EditSetError),
}

impl fmt::Display for OperationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StaleTarget => {
                write!(
                    f,
                    "target no longer names a live node of the requested kind"
                )
            }
            Self::WrongKind { expected, actual } => {
                write!(
                    f,
                    "operation does not accept {actual:?}; expected one of {expected:?}"
                )
            }
            Self::UnknownTodoKeyword(s) => write!(f, "unknown TODO keyword {s:?}"),
            Self::PriorityOutOfRange(atom) => {
                write!(
                    f,
                    "priority {atom:?} is outside the declared #+PRIORITIES: range"
                )
            }
            Self::InvalidPriority => write!(f, "priority cookie is not valid grammar"),
            Self::InvalidTag(s) => write!(f, "invalid tag {s:?}"),
            Self::InvalidTagGroup => write!(
                f,
                "tag group has neither a group tag nor one-at-a-time tags"
            ),
            Self::InvalidTodoKeyword(s) => write!(f, "{s:?} cannot be one TODO keyword"),
            Self::InvalidPriorityRange(p) => write!(f, "priority range is not one run: {p:?}"),
            Self::InvalidTitle(p) => write!(f, "title is not writable: {p:?}"),
            Self::InvalidLevel => write!(f, "heading level must be at least 1"),
            Self::CannotPromote => write!(f, "cannot promote a level-1 heading"),
            Self::WouldBreakInlineTask => {
                write!(f, "new level would parse as an inline task")
            }
            Self::WouldContainSelf => {
                write!(f, "move destination is the source outline or a descendant")
            }
            Self::ConflictingInserts { offset } => {
                write!(f, "conflicting inserts at offset {offset:?}")
            }
            Self::InvalidPropertyKey(s) => write!(f, "invalid property key {s:?}"),
            Self::InvalidPropertyValue(s) => write!(f, "invalid value for property {s:?}"),
            Self::InvalidPlanning => write!(f, "planning line cannot be synthesised"),
            Self::InvalidTimestamp(p) => write!(f, "timestamp is not writable: {p:?}"),
            Self::InvalidClock => write!(f, "clock line's shape and duration disagree"),
            Self::InvalidKeyword => write!(f, "keyword value is not writable"),
            Self::InvalidLink => write!(f, "link cannot be rewritten"),
            Self::InvalidMarkup(p) => write!(f, "markup is not writable: {p:?}"),
            Self::PartNotApplicable => {
                write!(f, "this part is not applicable to the construct")
            }
            Self::InvalidOffset => write!(f, "offset is outside the part being cut"),
            Self::InvalidSubtree => {
                write!(
                    f,
                    "text is not one or more subtrees starting with a heading"
                )
            }
            Self::InvalidOrder => write!(f, "order is not a permutation of the children"),
            Self::InvalidText => {
                write!(f, "text would not read back as the construct written")
            }
            Self::NotAllowedHere { kind, scope } => {
                write!(f, "{kind:?} is not allowed in {scope:?}")
            }
            Self::CrossesObject => write!(f, "range cuts through an object"),
            Self::EditSet(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for OperationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::EditSet(e) => Some(e),
            _ => None,
        }
    }
}

impl From<EditSetError> for OperationError {
    fn from(err: EditSetError) -> Self {
        Self::EditSet(err)
    }
}

pub(super) fn reject_todo(doc: &Document, s: &str) -> Result<(), OperationError> {
    if s.is_empty() || s.contains([' ', '\t', '\n', '\r']) || doc.config().todo_kind(s).is_none() {
        return Err(OperationError::UnknownTodoKeyword(s.to_string()));
    }
    Ok(())
}

pub(super) fn reject_priority(
    doc: &Document,
    atom: PriorityAtom,
) -> Result<String, OperationError> {
    let frag = render_priority(atom).map_err(map_synthesis)?;
    if let Some(range) = doc.priority_range()
        && !range.contains(atom)
    {
        return Err(OperationError::PriorityOutOfRange(atom));
    }
    Ok(frag)
}

pub(super) fn empty_edit_set(src: &str) -> EditSet {
    match EditSet::new(src, Vec::new()) {
        Ok(set) => set,
        Err(_) => unreachable!("empty edit list is always valid"),
    }
}

pub(crate) fn map_synthesis(err: SynthesisError) -> OperationError {
    match err {
        SynthesisError::InvalidTag(s) => OperationError::InvalidTag(s),
        SynthesisError::InvalidTitle(p) => OperationError::InvalidTitle(p),
        SynthesisError::InvalidLevel => OperationError::InvalidLevel,
        SynthesisError::InvalidPropertyKey(s) => OperationError::InvalidPropertyKey(s),
        SynthesisError::InvalidPropertyValue(s) => OperationError::InvalidPropertyValue(s),
        SynthesisError::InvalidPriority => OperationError::InvalidPriority,
        SynthesisError::InvalidTimestamp(p) => OperationError::InvalidTimestamp(p),
        SynthesisError::EmptyPlanning | SynthesisError::DuplicatePlanningSlot => {
            OperationError::InvalidPlanning
        }
        SynthesisError::InvalidLinkPath | SynthesisError::InvalidLinkShape => {
            OperationError::InvalidLink
        }
        SynthesisError::InvalidTodo => {
            unreachable!("compile rejects TODO before render_heading")
        }
    }
}

// ---------------------------------------------------------------------------
// compile / compile_all
// ---------------------------------------------------------------------------

/// Compile one operation against `doc`.
///
/// Validation happens here. Apply the resulting set with
/// [`Document::apply`]; an empty set means there is nothing to do.
///
/// # Errors
///
/// Any [`OperationError`] for this snapshot. A coordinate failure is
/// [`OperationError::EditSet`].
///
/// # Examples
///
/// Set a TODO keyword on an existing headline, then apply the compiled
/// set. Compile does not apply, and this example does not re-resolve the
/// heading afterwards.
///
/// ```
/// use orgcst::{NodeRef, Operation, compile, parse};
///
/// let doc = parse("* TODO Ship it\n");
/// let heading = doc.headings().next().expect("one heading");
/// let op = Operation::SetTodoState {
///     target: NodeRef::of(&heading),
///     state: Some("DONE".to_string()),
/// };
/// let edits = compile(&doc, &op).expect("DONE is in the default vocabulary");
/// assert_eq!(doc.apply(&edits).write(), "* DONE Ship it\n");
/// ```
#[allow(clippy::too_many_lines)] // one arm per operation
pub fn compile(doc: &Document, op: &Operation) -> Result<EditSet, OperationError> {
    match op {
        Operation::SetTodoState { target, state } => {
            headline::compile_set_todo(doc, *target, state.as_deref())
        }
        Operation::SetPriority { target, priority } => {
            headline::compile_set_priority(doc, *target, *priority)
        }
        Operation::SetTags { target, tags } => headline::compile_set_tags(doc, *target, tags),
        Operation::SetTitle { target, title } => headline::compile_set_title(doc, *target, title),
        Operation::SetCommented { target, commented } => {
            headline::compile_set_commented(doc, *target, *commented)
        }
        Operation::SetProperty { target, key, edit } => {
            metadata::compile_set_property(doc, *target, key, edit)
        }
        Operation::SetPlanning { target, patch } => {
            metadata::compile_set_planning(doc, *target, patch)
        }
        Operation::InsertHeading { at, heading } => {
            structure::compile_insert_heading(doc, *at, heading)
        }
        Operation::DeleteSubtree { target } => structure::compile_delete_subtree(doc, *target),
        Operation::MoveSubtree { target, to } => structure::compile_move_subtree(doc, *target, *to),
        Operation::CloneSubtree { target, to } => {
            structure::compile_clone_subtree(doc, *target, *to)
        }
        Operation::Promote {
            target,
            with_subtree,
            by,
        } => structure::compile_relevel(doc, *target, *with_subtree, *by, true),
        Operation::Demote {
            target,
            with_subtree,
            by,
        } => structure::compile_relevel(doc, *target, *with_subtree, *by, false),
        Operation::ToggleCheckbox { target } => object::compile_toggle_checkbox(doc, *target),
        Operation::SetCheckbox { target, state } => {
            object::compile_set_checkbox(doc, *target, *state)
        }
        Operation::SetCookie { target, value } => object::compile_set_cookie(doc, *target, *value),
        Operation::InsertItem { at, item } => items::compile_insert_item(doc, *at, item),
        Operation::SplitItem {
            target,
            at,
            to,
            checkbox,
            tag,
        } => items::compile_split_item(doc, *target, *at, *to, *checkbox, tag.as_deref()),
        Operation::JoinItems { target } => items::compile_join_items(doc, *target),
        Operation::MoveItem { target, to } => items::compile_move_item(doc, *target, *to),
        Operation::CloneItem { target, to } => items::compile_clone_item(doc, *target, *to),
        Operation::DeleteItem { target } => items::compile_delete_item(doc, *target),
        Operation::IndentItem { target } => items::compile_indent_item(doc, *target),
        Operation::OutdentItem { target } => items::compile_outdent_item(doc, *target),
        Operation::ConvertItemToText { target } => {
            items::compile_convert_item_to_text(doc, *target)
        }
        Operation::ConvertToItems {
            range,
            bullet,
            checkbox,
        } => items::compile_convert_to_items(doc, *range, *bullet, *checkbox),
        Operation::SetListBullet { target, bullet } => {
            items::compile_set_list_bullet(doc, *target, *bullet)
        }
        Operation::InsertTableRow { at, row } => tables::compile_insert_row(doc, *at, row),
        Operation::DeleteTableRow { target } => tables::compile_delete_row(doc, *target),
        Operation::MoveTableRow { target, to } => tables::compile_move_row(doc, *target, *to),
        Operation::CloneTableRow { target, to } => tables::compile_clone_row(doc, *target, *to),
        Operation::ReorderTableRows { rows } => tables::compile_reorder_rows(doc, rows),
        Operation::InsertTableColumn { target, at } => {
            tables::compile_insert_column(doc, *target, *at)
        }
        Operation::DeleteTableColumn { target, column } => {
            tables::compile_delete_column(doc, *target, *column)
        }
        Operation::MoveTableColumn { target, column, to } => {
            tables::compile_move_column(doc, *target, *column, *to)
        }
        Operation::SetTableCell {
            target,
            column,
            text,
        } => tables::compile_set_cell(doc, *target, *column, text),
        Operation::SetKeyword { target, value } => object::compile_set_keyword(doc, *target, value),
        Operation::InsertKeyword { key, value } => object::compile_insert_keyword(doc, key, value),
        Operation::RemoveKeyword { target } => object::compile_remove_keyword(doc, *target),
        Operation::EditKeywordWord { target, edit } => {
            object::compile_edit_keyword_word(doc, *target, edit)
        }
        Operation::SetLinkPath { target, path } => {
            object::compile_set_link_path(doc, *target, path)
        }
        Operation::SetLinkDescription {
            target,
            description,
        } => object::compile_set_link_description(doc, *target, description.as_deref()),
        Operation::ConvertLinkShape { target, to } => {
            object::compile_convert_link_shape(doc, *target, *to)
        }
        Operation::InsertObject { at, object } => insert::compile_insert_object(doc, *at, object),
        Operation::InsertClock {
            target,
            drawer,
            clock,
        } => metadata::compile_insert_clock(doc, *target, drawer, clock),
        Operation::WrapInObject { range, object } => {
            insert::compile_wrap_in_object(doc, *range, object)
        }
        Operation::UnwrapObject { target } => insert::compile_unwrap_object(doc, *target),
        Operation::WrapInElement { range, element } => {
            element::compile_wrap_in_element(doc, *range, element)
        }
        Operation::UnwrapElement { target } => element::compile_unwrap_element(doc, *target),
        Operation::ExtendElement { target } => element::compile_extend_element(doc, *target),
        Operation::CloseElement { at } => element::compile_close_element(doc, *at),
        Operation::SetElementName { target, name } => {
            element::compile_set_element_name(doc, *target, name)
        }
        Operation::ConvertElement { target, element } => {
            element::compile_convert_element(doc, *target, element)
        }
        Operation::InsertElement { at, element } => {
            arrange::compile_insert_element(doc, *at, element)
        }
        Operation::DeleteElement { range } => arrange::compile_delete_element(doc, *range),
        Operation::MoveElement { range, to } => arrange::compile_move_element(doc, *range, *to),
        Operation::CloneElement { range, to } => arrange::compile_clone_element(doc, *range, *to),
        Operation::ConvertToHeading { target, level } => {
            arrange::compile_convert_to_heading(doc, *target, *level)
        }
        Operation::ReplaceText { range, replacement } => {
            text::compile_replace_text(doc, *range, replacement)
        }
        Operation::ReplaceCode {
            target,
            range,
            replacement,
        } => element::compile_replace_code(doc, *target, *range, replacement),
        Operation::SetBlockData { target, data } => {
            element::compile_set_block_data(doc, *target, data)
        }
        Operation::SetAttribute {
            target,
            backend,
            key,
            value,
        } => element::compile_set_attribute(doc, *target, backend, key, value.as_deref()),
        Operation::SetAffiliated { target, key, value } => {
            element::compile_set_affiliated(doc, *target, key, value.as_deref())
        }
        Operation::SplitHeading { target, at } => {
            restructure::compile_split_heading(doc, *target, *at)
        }
        Operation::InsertSubtree { at, text } => {
            restructure::compile_insert_subtree(doc, *at, text)
        }
        Operation::ReorderChildren { target, order } => {
            restructure::compile_reorder_children(doc, *target, order)
        }
        Operation::ConvertToText { target } => restructure::compile_convert_to_text(doc, *target),
    }
}

/// Compile independent operations against **this** snapshot and merge them
/// into one [`EditSet`].
///
/// Each op is validated against `doc`, not against a hypothetical post-edit
/// tree. Empty results are dropped. Two empty-range inserts at the same
/// offset are [`OperationError::ConflictingInserts`]. Remaining coordinate
/// failures are [`OperationError::EditSet`]. Several inserts at one point,
/// whose order matters, belong in a single operation rather than this batch.
///
/// # Errors
///
/// Any error from [`compile`], plus [`OperationError::ConflictingInserts`]
/// when two empty-range inserts share an offset, and
/// [`OperationError::EditSet`] when the merged edits fail [`EditSet::new`].
pub fn compile_all(doc: &Document, ops: &[Operation]) -> Result<EditSet, OperationError> {
    let mut edits = Vec::new();
    for op in ops {
        let set = compile(doc, op)?;
        if !set.is_empty() {
            edits.extend_from_slice(set.edits());
        }
    }

    // At equal starts, put an empty-range insert before a replacement so the
    // pair touches rather than overlaps. Co-located empty inserts are then
    // adjacent and rejected: batch order says nothing about the order the
    // syntax needs.
    edits.sort_by_key(|e| (e.range.start(), !e.range.is_empty()));
    if let Some(pair) = edits.windows(2).find(|w| {
        w[0].range.is_empty() && w[1].range.is_empty() && w[0].range.start() == w[1].range.start()
    }) {
        return Err(OperationError::ConflictingInserts {
            offset: pair[0].range.start(),
        });
    }
    Ok(EditSet::new(doc.source(), edits)?)
}

impl Document {
    /// Compile `op` against this snapshot. Same as [`compile`].
    ///
    /// # Errors
    ///
    /// Same as [`compile`].
    pub fn compile(&self, op: &Operation) -> Result<EditSet, OperationError> {
        compile(self, op)
    }

    /// Compile independent ops against this snapshot. Same as [`compile_all`].
    ///
    /// # Errors
    ///
    /// Same as [`compile_all`].
    pub fn compile_all(&self, ops: &[Operation]) -> Result<EditSet, OperationError> {
        compile_all(self, ops)
    }

    /// The headline line [`Operation::InsertHeading`] would write for
    /// `heading` in this snapshot, ending with one `\n`, for a caller that
    /// places the line itself.
    ///
    /// # Errors
    ///
    /// As [`Operation::InsertHeading`]: a level of `0`, a level that would
    /// read as an inline task, a keyword or priority outside the snapshot's
    /// vocabulary, or a title or tag that cannot be written.
    pub fn heading_line(&self, heading: &HeadingInput) -> Result<String, OperationError> {
        structure::render_heading_input(self, heading)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(crate) fn assert_compile_apply(doc: &Document, set: &EditSet) {
    let next = doc.apply(set);
    assert_eq!(next.write(), set.apply_to_text(doc.write()));
    assert!(std::ptr::eq(next.write(), next.source()));
}

/// Compile `op`, check the set against apply and the envelope, and return
/// it with the spliced text.
#[cfg(test)]
pub(crate) fn compile_write(doc: &Document, op: &Operation) -> (EditSet, String) {
    let set = compile(doc, op).expect("compile");
    assert_compile_apply(doc, &set);
    assert_envelope(doc, op, &set);
    let text = set.apply_to_text(doc.source());
    (set, text)
}

#[cfg(test)]
fn dests_of(part: impl IntoIterator<Item = crate::ast::InsertPoint>) -> Vec<TextSize> {
    part.into_iter().map(crate::InsertPoint::offset).collect()
}

#[cfg(test)]
fn assert_edits_within(set: &EditSet, outer: TextRange) {
    for e in set.edits() {
        assert!(
            e.range.start() >= outer.start() && e.range.end() <= outer.end(),
            "edit {:?} is outside envelope {:?}",
            e.range,
            outer
        );
    }
}

#[cfg(test)]
fn assert_edits_allowed(set: &EditSet, allowed: &[TextRange]) {
    for e in set.edits() {
        assert!(
            allowed.contains(&e.range),
            "edit {:?} is outside envelope {allowed:?}",
            e.range
        );
    }
}

#[cfg(test)]
fn assert_empty_inserts_at(set: &EditSet, dests: &[TextSize]) {
    for e in set.edits() {
        if e.range.is_empty() && !e.replacement.is_empty() {
            assert!(
                dests.contains(&e.range.start()),
                "empty-range insert {:?} is not a named dest {dests:?}",
                e.range
            );
        }
    }
}

#[cfg(test)]
fn assert_headline_envelope(
    task: &crate::ast::Task,
    set: &EditSet,
    dests: &[TextSize],
    todo: bool,
) {
    use crate::ast::Headline;
    let line = task.star_line_range();
    assert_edits_within(set, line);
    assert_empty_inserts_at(set, dests);
    if todo {
        for e in set.edits() {
            assert!(
                e.range != line || e.range.is_empty(),
                "SetTodoState must not replace the whole heading line"
            );
        }
    }
}

#[cfg(test)]
fn assert_construct_envelope(set: &EditSet, outer: TextRange, dests: &[TextSize]) {
    assert_edits_within(set, outer);
    assert_empty_inserts_at(set, dests);
}

#[cfg(test)]
fn property_envelope_ranges(doc: &Document, target: NodeRef) -> Vec<TextRange> {
    use crate::ast::AstNode;
    let (drawer, insert) = if target.kind == OrgSyntaxKind::DOCUMENT {
        (
            doc.file_property_drawer(),
            doc.file_property_drawer_insert_point(),
        )
    } else {
        let task = locate::resolve_task(doc, target).expect("live metadata target");
        (task.property_drawer(), task.property_drawer_insert_point())
    };
    let mut allowed = vec![TextRange::empty(insert.offset())];
    if let Some(d) = drawer {
        allowed.push(d.range());
        allowed.push(TextRange::empty(d.new_property_insert_point().offset()));
        for np in d.properties() {
            allowed.push(np.range());
        }
    }
    allowed
}

#[cfg(test)]
fn planning_envelope_ranges(doc: &Document, target: NodeRef) -> Vec<TextRange> {
    use crate::ast::{AstNode, HasParts, PlanningPart};
    let task = locate::resolve_task(doc, target).expect("live metadata target");
    let mut allowed = vec![TextRange::empty(task.planning_insert_point().offset())];
    if let Some(p) = task.planning() {
        allowed.push(p.range());
        for part in [
            PlanningPart::Deadline,
            PlanningPart::Scheduled,
            PlanningPart::Closed,
        ] {
            if let Some(r) = p.part_removal_range(part) {
                allowed.push(r);
            }
            if let Some(ip) = p.part_insert_point(part) {
                allowed.push(TextRange::empty(ip.offset()));
            }
        }
        if let Some(ts) = p.deadline() {
            allowed.push(ts.range());
        }
        if let Some(ts) = p.scheduled() {
            allowed.push(ts.range());
        }
        if let Some(ts) = p.closed() {
            allowed.push(ts.range());
        }
    }
    allowed
}

/// The range of the outermost list holding `target`, an item or a list.
#[cfg(test)]
fn outermost_list_range(doc: &Document, target: NodeRef) -> TextRange {
    let node = target.resolve(doc).expect("live item or list");
    node.ancestors()
        .filter(|n| n.kind() == OrgSyntaxKind::PLAIN_LIST)
        .last()
        .map_or(node.text_range(), |n| n.text_range())
}

/// The rows of the table holding `target`, a table or one of its rows:
/// what a table operation may write.
#[cfg(test)]
fn table_rows_range(doc: &Document, target: NodeRef) -> TextRange {
    let node = target.resolve(doc).expect("live table or row");
    let table = node
        .ancestors()
        .find(|n| n.kind() == OrgSyntaxKind::TABLE)
        .expect("a table");
    let rows: Vec<_> = table
        .children()
        .filter(|n| {
            matches!(
                n.kind(),
                OrgSyntaxKind::TABLE_ROW | OrgSyntaxKind::TABLE_RULE_ROW
            )
        })
        .collect();
    TextRange::new(
        rows.first().expect("a row").text_range().start(),
        rows.last().expect("a row").text_range().end(),
    )
}

/// Every edit must stay inside the operation's envelope, and empty-range
/// inserts may only sit at the insert points the target's view names.
#[cfg(test)]
#[allow(clippy::too_many_lines)] // one arm of the envelope per operation
pub(crate) fn assert_envelope(doc: &Document, op: &Operation, set: &EditSet) {
    use crate::ast::{
        AstNode, HasParts, HeadingPart, Headline, Item, ItemPart, Keyword, KeywordPart, Link,
        LinkPart,
    };
    match op {
        Operation::SetTodoState { target, .. } => {
            let task = locate::resolve_task(doc, *target).expect("live headline target");
            let dests = dests_of(task.part_insert_point(HeadingPart::Todo));
            assert_headline_envelope(&task, set, &dests, true);
        }
        Operation::SetPriority { target, .. } => {
            let task = locate::resolve_task(doc, *target).expect("live headline target");
            let dests = dests_of(task.part_insert_point(HeadingPart::Priority));
            assert_headline_envelope(&task, set, &dests, false);
        }
        Operation::SetTags { target, .. } => {
            let task = locate::resolve_task(doc, *target).expect("live headline target");
            let dests = dests_of(task.part_insert_point(HeadingPart::Tags));
            assert_headline_envelope(&task, set, &dests, false);
        }
        Operation::SetCommented { target, .. } => {
            let task = locate::resolve_task(doc, *target).expect("live headline target");
            let dests = dests_of(task.part_insert_point(HeadingPart::CommentMarker));
            assert_headline_envelope(&task, set, &dests, false);
        }
        Operation::SetTitle { target, .. } => {
            let task = locate::resolve_task(doc, *target).expect("live headline target");
            let mut dests = vec![task.title_fill_insert_point().offset()];
            if let Some(c) = task.part_content_range(HeadingPart::Title)
                && c.is_empty()
            {
                dests.push(c.start());
            }
            assert_headline_envelope(&task, set, &dests, false);
        }
        Operation::SetProperty { target, .. } => {
            assert_edits_allowed(set, &property_envelope_ranges(doc, *target));
        }
        Operation::SetPlanning { target, .. } => {
            assert_edits_allowed(set, &planning_envelope_ranges(doc, *target));
        }
        Operation::InsertHeading { at, .. } | Operation::InsertSubtree { at, .. } => {
            let dest = locate::resolve_subtree_dest(doc, *at).expect("live dest");
            assert_edits_allowed(set, &[TextRange::empty(dest.point.offset())]);
        }
        Operation::DeleteSubtree { target } => {
            let outline = locate::resolve_outline(doc, *target).expect("live outline");
            assert_edits_allowed(set, &[outline.subtree_range()]);
        }
        Operation::MoveSubtree { target, to } => {
            let outline = locate::resolve_outline(doc, *target).expect("live outline");
            let dest = locate::resolve_subtree_dest(doc, *to).expect("live dest");
            assert_edits_allowed(
                set,
                &[
                    outline.subtree_range(),
                    TextRange::empty(dest.point.offset()),
                ],
            );
        }
        Operation::CloneSubtree { to, .. } => {
            let dest = locate::resolve_subtree_dest(doc, *to).expect("live dest");
            assert_edits_allowed(set, &[TextRange::empty(dest.point.offset())]);
        }
        Operation::Promote {
            target,
            with_subtree,
            ..
        }
        | Operation::Demote {
            target,
            with_subtree,
            ..
        } => {
            let outline = locate::resolve_outline(doc, *target).expect("live outline");
            let allowed: Vec<TextRange> = if *with_subtree {
                outline
                    .subtree_headings()
                    .map(|h| h.stars_range())
                    .collect()
            } else {
                vec![outline.heading().stars_range()]
            };
            assert_edits_allowed(set, &allowed);
        }
        Operation::SplitHeading { target, .. } => {
            let outline = locate::resolve_outline(doc, *target).expect("live outline");
            let title = outline.heading().title().range();
            let after = outline.insert_after().offset();
            for e in set.edits() {
                assert!(
                    e.range == TextRange::empty(after)
                        || (e.replacement.is_empty() && title.contains_range(e.range)),
                    "edit {:?} is outside the title and the new heading's point",
                    e.range
                );
            }
        }
        Operation::ReorderChildren { target, .. } => {
            let outline = locate::resolve_outline(doc, *target).expect("live outline");
            let children: Vec<_> = outline.children().collect();
            if let (Some(first), Some(last)) = (children.first(), children.last()) {
                assert_edits_allowed(
                    set,
                    &[TextRange::new(first.range().start(), last.range().end())],
                );
            }
        }
        Operation::ConvertToText { target } => {
            let outline = locate::resolve_outline(doc, *target).expect("live outline");
            let mut allowed: Vec<TextRange> = outline
                .descendants()
                .map(|o| o.heading().stars_range())
                .collect();
            let end = outline
                .property_drawer()
                .map(|p| p.range().end())
                .or_else(|| outline.planning().map(|p| p.range().end()))
                .unwrap_or_else(|| outline.heading().range().end());
            allowed.push(TextRange::new(outline.heading().range().start(), end));
            assert_edits_allowed(set, &allowed);
        }
        Operation::ToggleCheckbox { target } | Operation::SetCheckbox { target, .. } => {
            let item = Item::cast(target.resolve(doc).expect("live item")).expect("ITEM");
            let dests = dests_of(item.part_insert_point(ItemPart::Checkbox));
            assert_construct_envelope(set, item.range(), &dests);
        }
        Operation::SetCookie { target, .. } => {
            let node = target.resolve(doc).expect("live cookie");
            assert_edits_within(set, node.text_range());
        }
        Operation::SetKeyword { target, .. } => {
            let keyword =
                Keyword::cast(target.resolve(doc).expect("live keyword")).expect("KEYWORD");
            let mut dests = vec![keyword.value_fill_insert_point().offset()];
            if let Some(c) = keyword.part_content_range(KeywordPart::Value)
                && c.is_empty()
            {
                dests.push(c.start());
            }
            assert_construct_envelope(set, keyword.range(), &dests);
        }
        Operation::RemoveKeyword { target } => {
            let keyword =
                Keyword::cast(target.resolve(doc).expect("live keyword")).expect("KEYWORD");
            assert_construct_envelope(set, keyword.range(), &[]);
        }
        Operation::EditKeywordWord { target, .. } => {
            let keyword =
                Keyword::cast(target.resolve(doc).expect("live keyword")).expect("KEYWORD");
            // A word is written after the last one, or fills an empty value.
            let mut dests = vec![keyword.value_fill_insert_point().offset()];
            dests.extend(keyword.value().words().last().map(|w| w.range().end()));
            if let Some(c) = keyword.part_content_range(KeywordPart::Value)
                && c.is_empty()
            {
                dests.push(c.start());
            }
            assert_construct_envelope(set, keyword.range(), &dests);
        }
        Operation::InsertKeyword { .. } => {
            // One line, inserted, ending with its newline.
            assert_eq!(set.len(), 1, "one insert");
            let edit = &set.edits()[0];
            assert!(edit.range.is_empty(), "an insert");
            assert!(edit.replacement.ends_with('\n') && edit.replacement.contains("#+"));
        }
        Operation::SetLinkDescription { target, .. } => {
            let link = Link::cast(target.resolve(doc).expect("live link")).expect("LINK");
            let mut dests = dests_of(link.part_insert_point(LinkPart::Description));
            if let Some(c) = link.part_content_range(LinkPart::Description)
                && c.is_empty()
            {
                dests.push(c.start());
            }
            assert_construct_envelope(set, link.range(), &dests);
        }
        Operation::SetLinkPath { target, .. } | Operation::ConvertLinkShape { target, .. } => {
            let link = Link::cast(target.resolve(doc).expect("live link")).expect("LINK");
            assert_construct_envelope(set, link.range(), &[]);
        }
        Operation::InsertClock { target, drawer, .. } => {
            // One line, written first in the drawer, or the drawer with it
            // where a log drawer goes.
            let task = locate::resolve_task(doc, *target).expect("live entry");
            let dest = task.drawer(drawer).map_or_else(
                || task.log_drawer_insert_point(),
                |d| d.log_prepend_insert_point(),
            );
            assert_empty_inserts_at(set, &[dest.offset()]);
        }
        Operation::InsertObject { at, .. } => {
            assert_edits_allowed(set, &[TextRange::empty(*at)]);
        }
        Operation::WrapInObject { range, .. } => {
            assert_edits_allowed(
                set,
                &[
                    TextRange::empty(range.start()),
                    TextRange::empty(range.end()),
                ],
            );
        }
        Operation::UnwrapObject { target } => {
            let node = target.resolve(doc).expect("live object");
            assert_edits_within(set, node.text_range());
        }
        Operation::WrapInElement { range, .. } => {
            assert_edits_within(set, *range);
        }
        Operation::UnwrapElement { target }
        | Operation::SetElementName { target, .. }
        | Operation::ConvertElement { target, .. } => {
            let node = target.resolve(doc).expect("live element");
            assert_edits_within(set, node.text_range());
        }
        Operation::CloseElement { at } => {
            assert_edits_within(set, TextRange::new(*at, TextSize::of(doc.source())));
        }
        Operation::InsertElement { at, .. } => {
            let src = doc.source();
            let end = src[usize::from(*at)..]
                .find('\n')
                .map_or(src.len(), |i| usize::from(*at) + i + 1);
            assert_edits_within(set, TextRange::new(*at, TextSize::from(end as u32)));
        }
        Operation::DeleteElement { range } => assert_edits_within(set, *range),
        Operation::MoveElement { range, .. } | Operation::CloneElement { range, .. } => {
            // Inserts anywhere the destination names; removals only around
            // the run, in the container that holds it.
            let holder = doc
                .root()
                .descendants()
                .filter(|n| n.text_range().contains_range(*range))
                .last()
                .map_or(doc.root().text_range(), |n| n.text_range());
            for e in set.edits() {
                assert!(
                    e.range.is_empty() || holder.contains_range(e.range),
                    "edit {:?} removes outside the run's container",
                    e.range
                );
            }
        }
        Operation::ConvertToHeading { target, .. } => {
            let node = target.resolve(doc).expect("live paragraph");
            assert_edits_within(set, node.text_range());
        }
        Operation::ExtendElement { target } => {
            let node = target.resolve(doc).expect("live element");
            let after = crate::ast::Element::cast(node.clone())
                .and_then(|e| crate::ast::ElementView::next_element(&e))
                .map_or(node.text_range().end(), |e| {
                    crate::ast::ElementView::full_range(&e).end()
                });
            assert_edits_within(set, TextRange::new(node.text_range().start(), after));
        }
        Operation::ReplaceCode { target, .. } | Operation::SetBlockData { target, .. } => {
            let node = target.resolve(doc).expect("live block");
            assert_edits_within(set, node.text_range());
        }
        Operation::SetAttribute { target, .. } | Operation::SetAffiliated { target, .. } => {
            let node = target.resolve(doc).expect("live element");
            let element = crate::ast::Element::cast(node).expect("an element");
            assert_edits_within(set, crate::ast::ElementView::full_range(&element));
        }
        Operation::InsertItem { at, .. } => {
            let (items::ItemDest::Before(target)
            | items::ItemDest::After(target)
            | items::ItemDest::FirstChild(target)) = at;
            assert_edits_within(set, outermost_list_range(doc, *target));
        }
        Operation::SplitItem { target, .. }
        | Operation::JoinItems { target }
        | Operation::IndentItem { target }
        | Operation::OutdentItem { target }
        | Operation::ConvertItemToText { target }
        | Operation::MoveItem { target, .. }
        | Operation::CloneItem { target, .. }
        | Operation::DeleteItem { target }
        | Operation::SetListBullet { target, .. } => {
            assert_edits_within(set, outermost_list_range(doc, *target));
        }
        Operation::InsertTableRow { at, .. } => {
            assert_edits_within(set, table_rows_range(doc, at.row()));
        }
        Operation::DeleteTableRow { target }
        | Operation::MoveTableRow { target, .. }
        | Operation::CloneTableRow { target, .. }
        | Operation::InsertTableColumn { target, .. }
        | Operation::DeleteTableColumn { target, .. }
        | Operation::MoveTableColumn { target, .. }
        | Operation::SetTableCell { target, .. } => {
            assert_edits_within(set, table_rows_range(doc, *target));
        }
        Operation::ReorderTableRows { rows } => {
            assert_edits_within(set, table_rows_range(doc, rows[0]));
        }
        Operation::ConvertToItems { range, .. } => {
            // The paragraph's container: a list beside it may take the
            // lines in and be written back.
            let holder = doc
                .root()
                .descendants()
                .filter(|n| {
                    n.text_range().contains_range(*range)
                        && crate::ast::Container::can_cast(n.kind())
                })
                .last()
                .map_or(doc.root().text_range(), |n| n.text_range());
            assert_edits_within(set, holder);
        }
        Operation::ReplaceText { range, .. } => {
            assert_edits_within(set, *range);
            for e in set.edits() {
                assert_eq!(e.range, *range);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::{Edit, EditSet, EditSetError};
    use crate::parse;
    use rowan::{TextRange, TextSize};

    fn ts(n: u32) -> TextSize {
        TextSize::from(n)
    }

    fn range(start: u32, end: u32) -> TextRange {
        TextRange::new(ts(start), ts(end))
    }

    fn replace(start: u32, end: u32, repl: &str) -> Operation {
        Operation::ReplaceText {
            range: range(start, end),
            replacement: repl.to_string(),
        }
    }

    fn assert_send_sync<T: Send + Sync>() {}
    fn assert_copy<T: Copy>() {}

    #[test]
    fn public_handles_are_send_sync() {
        assert_send_sync::<Operation>();
        assert_send_sync::<OperationError>();
        assert_send_sync::<NodeRef>();
        assert_send_sync::<crate::Anchor>();
        assert_send_sync::<PropertyEdit>();
        assert_send_sync::<PlanningPatch>();
        assert_send_sync::<TimestampInput>();
        assert_send_sync::<HeadingInput>();
        assert_send_sync::<ObjectInput>();
        assert_send_sync::<SubtreeDest>();
        assert_copy::<NodeRef>();
        assert_copy::<SubtreeDest>();
        assert_copy::<SlotPatch<()>>();
    }

    #[test]
    fn compile_all_conflicting_inserts_at_one_offset() {
        let doc = parse("ab");
        let err = compile_all(&doc, &[replace(1, 1, "1"), replace(1, 1, "2")]).unwrap_err();
        assert_eq!(err, OperationError::ConflictingInserts { offset: ts(1) });
        assert!(err.to_string().contains("conflicting inserts"));
    }

    #[test]
    fn compile_all_two_non_overlapping_replace_text() {
        let doc = parse("abcdef");
        let fwd = [replace(0, 2, "XY"), replace(4, 6, "Z")];
        let rev = [replace(4, 6, "Z"), replace(0, 2, "XY")];
        for ops in [&fwd[..], &rev[..]] {
            let set = compile_all(&doc, ops).expect("disjoint replacements");
            assert_eq!(set.apply_to_text(doc.source()), "XYcdZ");
            let via_method = doc.compile_all(ops).expect("Document::compile_all");
            assert_eq!(via_method.apply_to_text(doc.source()), "XYcdZ");
        }
        let next = doc.apply(&compile_all(&doc, &fwd).expect("fwd"));
        assert_eq!(next.write(), "XYcdZ");
    }

    #[test]
    fn compile_all_insert_then_replace_at_equal_start_either_order() {
        let doc = parse("abcdef");
        let insert_then_replace = [replace(2, 2, "XY"), replace(2, 4, "Z")];
        let replace_then_insert = [replace(2, 4, "Z"), replace(2, 2, "XY")];
        for ops in [&insert_then_replace[..], &replace_then_insert[..]] {
            let set = compile_all(&doc, ops).expect("insert before replacement at equal start");
            assert_eq!(set.apply_to_text(doc.source()), "abXYZef");
        }
    }

    #[test]
    fn compile_all_empty_inserts_at_different_offsets() {
        let doc = parse("ab");
        let set = compile_all(&doc, &[replace(2, 2, "2"), replace(1, 1, "1")])
            .expect("distinct insert offsets");
        assert_eq!(set.apply_to_text(doc.source()), "a1b2");
    }

    #[test]
    fn compile_all_overlapping_replace_text_is_editset() {
        let doc = parse("abcdef");
        let err = compile_all(&doc, &[replace(0, 3, "X"), replace(2, 5, "Y")]).unwrap_err();
        assert!(matches!(
            err,
            OperationError::EditSet(EditSetError::Overlap { .. })
        ));
    }

    #[test]
    fn raw_edit_set_still_allows_co_located_inserts() {
        let src = "ab";
        let set = EditSet::new(
            src,
            vec![
                Edit {
                    range: TextRange::empty(ts(1)),
                    replacement: "1".into(),
                },
                Edit {
                    range: TextRange::empty(ts(1)),
                    replacement: "2".into(),
                },
            ],
        )
        .expect("vector order is the tie-break for raw construction");
        assert_eq!(set.apply_to_text(src), "a12b");
        let doc = parse(src);
        assert!(matches!(
            compile_all(&doc, &[replace(1, 1, "1"), replace(1, 1, "2")]).unwrap_err(),
            OperationError::ConflictingInserts { offset } if offset == ts(1)
        ));
    }

    #[test]
    fn compile_all_empty_ops_is_empty_set() {
        let doc = parse("hello");
        let set = compile_all(&doc, &[]).expect("empty batch");
        assert!(set.is_empty());
        assert_eq!(set.apply_to_text(doc.source()), doc.source());
    }

    #[test]
    fn document_compile_matches_free_function() {
        let doc = parse("hello");
        let op = replace(1, 4, "ipp");
        let via_free = compile(&doc, &op).expect("compile");
        let via_method = doc.compile(&op).expect("Document::compile");
        assert_eq!(via_free.apply_to_text(doc.source()), "hippo");
        assert_eq!(
            via_free.apply_to_text(doc.source()),
            via_method.apply_to_text(doc.source())
        );
    }

    #[test]
    fn error_is_std_error() {
        let e = OperationError::ConflictingInserts { offset: ts(0) };
        let _boxed: Box<dyn std::error::Error> = Box::new(e.clone());
        assert!(!e.to_string().is_empty(), "{:?}", e.to_string());
        let wrapped = OperationError::EditSet(EditSetError::OutOfBounds(range(0, 1)));
        assert!(std::error::Error::source(&wrapped).is_some());
    }

    #[test]
    fn error_display_covers_every_arm() {
        let arms = [
            OperationError::StaleTarget,
            OperationError::WrongKind {
                expected: super::locate::TASK_KINDS,
                actual: OrgSyntaxKind::PARAGRAPH,
            },
            OperationError::UnknownTodoKeyword("NEXT".into()),
            OperationError::PriorityOutOfRange(PriorityAtom::Letter('D')),
            OperationError::InvalidPriority,
            OperationError::InvalidTag("a b".into()),
            OperationError::InvalidTitle(TitleProblem::TodoKeyword),
            OperationError::InvalidLevel,
            OperationError::InvalidClock,
            OperationError::CannotPromote,
            OperationError::WouldBreakInlineTask,
            OperationError::WouldContainSelf,
            OperationError::ConflictingInserts { offset: ts(0) },
            OperationError::InvalidPropertyKey("END".into()),
            OperationError::InvalidPropertyValue("KEY".into()),
            OperationError::InvalidPlanning,
            OperationError::InvalidTimestamp(TimestampProblem::MissingStart),
            OperationError::InvalidKeyword,
            OperationError::InvalidLink,
            OperationError::PartNotApplicable,
            OperationError::NotAllowedHere {
                kind: OrgSyntaxKind::LINK,
                scope: OrgSyntaxKind::LINK_DESCRIPTION,
            },
            OperationError::CrossesObject,
        ];
        for e in arms {
            assert!(!e.to_string().is_empty(), "{e:?}");
        }
    }
}
