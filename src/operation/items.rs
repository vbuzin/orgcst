//! List items written, split, joined, indented, outdented, made text and
//! made from lines, and a list's bullets set, as Org's list commands write
//! them.
//!
//! Every operation here reads the outermost list it touches as Org reads a
//! list structure (`org-list-struct`): each item's depth, bullet, counter
//! and the lines it owns. The operation changes that structure, and one
//! writer puts it back as `org-list-write-struct` does: bullets made to
//! follow the first item of their list and numbered from it or from a
//! counter (`org-list-struct-fix-bul`), each sub-list indented under its
//! parent's text (`org-list-struct-fix-ind`, `org-list-indent-offset` 0),
//! one space after a bullet (`org-list-bullet-string`), and the body lines
//! of an item shifted by as much as its text moved
//! (`org-list-struct-apply-struct`). A line nothing changed is left as it
//! was, and the edits touch only the lines that change.
//!
//! The result is checked by a trial parse: the region must read back as
//! the items written, at their depths, with their boxes and terms, and no
//! headline may come or go.

use super::locate::resolve_view;
use super::{OperationError, empty_edit_set};
use crate::ast::{
    AstNode, CheckboxState, CounterForm, Element, ElementView, HasElements, Item, PlainList,
};
use crate::edit::{Edit, EditSet};
use crate::{Document, NodeRef, OrgSyntaxKind, TextRange, TextSize};

/// Where a new item is written by
/// [`Operation::InsertItem`](super::Operation::InsertItem).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ItemDest {
    /// Before an item, in its list.
    Before(NodeRef),
    /// After an item and its sub-items, in its list, before the blank lines
    /// that end it.
    After(NodeRef),
    /// As an item's first sub-item: before its first sub-item, or, with
    /// none, in a new sub-list after its own text.
    FirstChild(NodeRef),
}

/// Where [`Operation::SplitItem`](super::Operation::SplitItem) writes the
/// rest of the item it splits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SplitTo {
    /// The next item: after the item and its sub-items, which stay with
    /// it, as [`Operation::SplitHeading`](super::Operation::SplitHeading)
    /// writes a heading's rest after its subtree.
    After,
    /// The item's first sub-item: before its sub-items, or as one when it
    /// has none.
    FirstChild,
}

/// A new item's contents, written after its bullet.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ItemInput {
    /// A check box, written after the bullet.
    pub checkbox: Option<CheckboxState>,
    /// A term, `TAG :: `, which makes the item descriptive; an empty term
    /// is written as ` :: ` with nothing before it, as Org's `M-RET` writes
    /// one in a description list.
    pub tag: Option<String>,
    /// The item's text. Its first line follows the bullet; any other line
    /// is written under it, indented to the item's text.
    pub text: String,
}

/// What ends an ordered bullet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BulletTerminator {
    /// `1.`
    Period,
    /// `1)`
    Parenthesis,
}

/// A bullet, as Org's `org-cycle-list-bullet` offers them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BulletStyle {
    /// `-`
    Hyphen,
    /// `+`
    Plus,
    /// `*`, which Org reads as a bullet only when indented.
    Asterisk,
    /// `1.` or `1)`.
    Number(BulletTerminator),
    /// `a.` or `a)`, read as a bullet only where alphabetical bullets are
    /// allowed ([`crate::ParseConfig::with_list_alphabetical`]).
    LowerLetter(BulletTerminator),
    /// `A.` or `A)`, as [`Self::LowerLetter`].
    UpperLetter(BulletTerminator),
}

impl BulletStyle {
    fn written(self) -> String {
        let end = |t: BulletTerminator| match t {
            BulletTerminator::Period => '.',
            BulletTerminator::Parenthesis => ')',
        };
        match self {
            Self::Hyphen => "-".to_owned(),
            Self::Plus => "+".to_owned(),
            Self::Asterisk => "*".to_owned(),
            Self::Number(t) => format!("1{}", end(t)),
            Self::LowerLetter(t) => format!("a{}", end(t)),
            Self::UpperLetter(t) => format!("A{}", end(t)),
        }
    }
}

const ITEM_KINDS: &[OrgSyntaxKind] = &[OrgSyntaxKind::ITEM];
const LIST_KINDS: &[OrgSyntaxKind] = &[OrgSyntaxKind::PLAIN_LIST];
const PARAGRAPH_KINDS: &[OrgSyntaxKind] = &[OrgSyntaxKind::PARAGRAPH];

// ---------------------------------------------------------------------------
// The structure: what a region of lines holds
// ---------------------------------------------------------------------------

/// One line of the region before the change.
#[derive(Debug, Clone)]
struct SrcLine {
    start: TextSize,
    /// The line without its line break.
    text: String,
    has_newline: bool,
}

type Id = u32;

/// An item's first line.
#[derive(Debug, Clone)]
struct Head {
    id: Id,
    depth: usize,
    /// The bullet without the spaces after it.
    bullet: String,
    /// The bullet's value from a counter, `[@3]` giving `3`.
    counter: Option<String>,
    /// What follows the bullet and its spaces on the line.
    rest: String,
    /// Before the change: the indentation as written, its column, and the
    /// bullet with the spaces after it.
    old: Option<OldHead>,
    /// What a trial parse must find on the item.
    checkbox: bool,
    tag: bool,
}

#[derive(Debug, Clone)]
struct OldHead {
    indent: String,
    column: usize,
    bullet: String,
}

/// A line that is not an item's first line.
#[derive(Debug, Clone)]
struct Body {
    /// The item whose text the line is, or `None` for a line outside every
    /// item (a paragraph between lists).
    owner: Option<Id>,
    /// The line after its indentation; empty for a blank line.
    text: String,
    blank: bool,
    /// The element the line belongs to, by its start, to tell an item's
    /// first paragraph from what follows it.
    element: Option<TextSize>,
    /// Before the change: the column of its text and the item that owned
    /// it, and that item's text column then.
    old: Option<OldBody>,
}

#[derive(Debug, Clone)]
struct OldBody {
    indent: String,
    column: usize,
    owner: Option<Id>,
    owner_text: usize,
}

#[derive(Debug, Clone)]
enum Kind {
    Head(Head),
    Body(Body),
}

#[derive(Debug, Clone)]
struct Entry {
    kind: Kind,
    /// The source line it was read from.
    src: Option<usize>,
}

/// A run of whole lines read as Org's list structure.
struct Region {
    start: TextSize,
    end: TextSize,
    lines: Vec<SrcLine>,
    entries: Vec<Entry>,
    /// The column of the region's top-level items and paragraphs.
    base: usize,
    next_id: Id,
    /// Each item's text column before the change, by id.
    old_text: Vec<(Id, usize)>,
    /// The first paragraph of each item before the change, by id.
    first_paragraph: Vec<(Id, Option<TextSize>)>,
}

fn column_of(indent: &str) -> usize {
    let mut col = 0;
    for c in indent.chars() {
        if c == '\t' {
            col = (col / 8 + 1) * 8;
        } else {
            col += 1;
        }
    }
    col
}

fn split_indent(text: &str) -> (&str, &str) {
    let rest = text.trim_start_matches([' ', '\t']);
    (&text[..text.len() - rest.len()], rest)
}

fn to_size(n: usize) -> TextSize {
    TextSize::try_from(n).unwrap_or(TextSize::from(u32::MAX))
}

impl Region {
    fn lines_of(doc: &Document, range: TextRange) -> Vec<SrcLine> {
        let src = doc.slice(range);
        let mut out = Vec::new();
        let mut at = 0usize;
        while at < src.len() {
            let end = src[at..].find('\n').map_or(src.len(), |i| at + i);
            let has_newline = end < src.len();
            out.push(SrcLine {
                start: range.start() + to_size(at),
                text: src[at..end].to_owned(),
                has_newline,
            });
            at = if has_newline { end + 1 } else { end };
        }
        out
    }

    fn line_index(&self, offset: TextSize) -> Option<usize> {
        self.lines
            .iter()
            .rposition(|l| l.start <= offset)
            .filter(|&i| offset <= self.lines[i].start + to_size(self.lines[i].text.len()))
    }

    /// Read `elements`, a run of sibling lists and paragraphs.
    fn read(doc: &Document, elements: &[Element]) -> Self {
        let start = elements.first().map_or(TextSize::from(0), |e| {
            line_start(doc, e.full_range().start())
        });
        let end = elements.last().map_or(start, |e| region_end(doc, e));
        let lines = Self::lines_of(doc, TextRange::new(start, end));
        let mut region = Self {
            start,
            end,
            lines,
            entries: Vec::new(),
            base: 0,
            next_id: 0,
            old_text: Vec::new(),
            first_paragraph: Vec::new(),
        };
        let mut base = None;
        let mut cursor = 0usize;
        for e in elements {
            if let Element::PlainList(list) = e {
                if base.is_none()
                    && let Some(first) = list.items().next()
                {
                    base = Some(column_of(&indent_of(doc, &first)));
                }
                cursor = region.read_list(doc, list, 0, None, cursor);
                continue;
            }
            let end = region_end(doc, e);
            while cursor < region.lines.len() && region.lines[cursor].start < end {
                let text = region.lines[cursor].text.clone();
                if base.is_none() && !text.trim().is_empty() {
                    base = Some(column_of(split_indent(&text).0));
                }
                region.push_body(cursor, None, 0, Some(e.full_range().start()));
                cursor += 1;
            }
        }
        while cursor < region.lines.len() {
            region.push_body(cursor, None, 0, None);
            cursor += 1;
        }
        region.base = base.unwrap_or(0);
        region
    }

    fn push_body(
        &mut self,
        line: usize,
        owner: Option<Id>,
        owner_text: usize,
        element: Option<TextSize>,
    ) {
        let text = &self.lines[line].text;
        let (indent, rest) = split_indent(text);
        let blank = rest.is_empty();
        self.entries.push(Entry {
            kind: Kind::Body(Body {
                owner,
                text: if blank { text.clone() } else { rest.to_owned() },
                blank,
                element,
                old: Some(OldBody {
                    indent: indent.to_owned(),
                    column: column_of(indent),
                    owner,
                    owner_text,
                }),
            }),
            src: Some(line),
        });
    }

    /// Read `list`'s items from line `cursor` on; returns the line after it.
    fn read_list(
        &mut self,
        doc: &Document,
        list: &PlainList,
        depth: usize,
        parent: Option<(Id, usize)>,
        mut cursor: usize,
    ) -> usize {
        let end = list.range().end();
        for item in list.items() {
            let item_start = item.range().start();
            // Lines before the item that are the list's (none, as a rule).
            while cursor < self.lines.len() && self.lines[cursor].start < item_start {
                self.push_body(cursor, parent.map(|p| p.0), parent.map_or(0, |p| p.1), None);
                cursor += 1;
            }
            let id = self.next_id;
            self.next_id += 1;
            let line = &self.lines[cursor].text;
            let (indent, after) = split_indent(line);
            let bullet = item.bullet();
            let bullet_text = bullet.text().to_owned();
            let after_bullet = &after[bullet_text.len().min(after.len())..];
            let mut rest = after_bullet.trim_start_matches([' ', '\t']);
            let mut spaces = &after_bullet[..after_bullet.len() - rest.len()];
            // An empty term, `-  :: text`: the bullet takes one space and the
            // term's ` ::` the rest, as Org's item regexp backtracks.
            if spaces.len() >= 2
                && rest.starts_with("::")
                && rest[2..]
                    .chars()
                    .next()
                    .is_none_or(|c| c == ' ' || c == '\t')
            {
                spaces = &after_bullet[..1];
                rest = &after_bullet[1..];
            }
            let column = column_of(indent);
            let text_column = column + bullet_text.len() + spaces.len();
            self.old_text.push((id, text_column));
            let first_para = item.elements().next().and_then(|e| {
                (e.syntax().kind() == OrgSyntaxKind::PARAGRAPH
                    && e.full_range().start() < line_end(doc, item_start))
                .then(|| e.full_range().start())
            });
            self.first_paragraph.push((id, first_para));
            self.entries.push(Entry {
                kind: Kind::Head(Head {
                    id,
                    depth,
                    bullet: bullet_text.clone(),
                    counter: item.counter().and_then(|c| match c.form() {
                        Some(CounterForm::Number(n)) => Some(n.to_string()),
                        Some(CounterForm::Letter(c)) => Some(c.to_string()),
                        None => None,
                    }),
                    rest: rest.to_owned(),
                    old: Some(OldHead {
                        indent: indent.to_owned(),
                        column,
                        bullet: format!("{bullet_text}{spaces}"),
                    }),
                    checkbox: item.checkbox().is_some(),
                    tag: item.tag().is_some(),
                }),
                src: Some(cursor),
            });
            cursor += 1;
            let item_end = item.range().end();
            let sublists: Vec<PlainList> = item.sublists().collect();
            while cursor < self.lines.len() && self.lines[cursor].start < item_end {
                let at = self.lines[cursor].start;
                if let Some(sub) = sublists.iter().find(|s| s.range().contains(at)) {
                    cursor = self.read_list(doc, sub, depth + 1, Some((id, text_column)), cursor);
                    continue;
                }
                let element = item
                    .elements()
                    .find(|e| e.full_range().contains(at))
                    .map(|e| e.full_range().start());
                self.push_body(cursor, Some(id), text_column, element);
                cursor += 1;
            }
        }
        while cursor < self.lines.len() && self.lines[cursor].start < end {
            self.push_body(cursor, parent.map(|p| p.0), parent.map_or(0, |p| p.1), None);
            cursor += 1;
        }
        cursor
    }

    fn new_id(&mut self) -> Id {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn head_index(&self, id: Id) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| matches!(&e.kind, Kind::Head(h) if h.id == id))
    }

    fn head(&self, index: usize) -> &Head {
        match &self.entries[index].kind {
            Kind::Head(h) => h,
            Kind::Body(_) => unreachable!("index names an item's first line"),
        }
    }

    /// The index of the item whose first line is at `offset`.
    fn item_at(&self, item: &Item) -> Option<usize> {
        let line = self.line_index(item.range().start())?;
        self.entries
            .iter()
            .position(|e| e.src == Some(line) && matches!(e.kind, Kind::Head(_)))
    }

    /// The ids of the item at `index` and every item under it.
    fn subtree_ids(&self, index: usize) -> Vec<Id> {
        let depth = self.head(index).depth;
        let mut ids = vec![self.head(index).id];
        for e in &self.entries[index + 1..] {
            match &e.kind {
                Kind::Head(h) if h.depth > depth => ids.push(h.id),
                Kind::Head(_) => break,
                Kind::Body(b) => {
                    if !b.owner.is_some_and(|o| ids.contains(&o)) {
                        break;
                    }
                }
            }
        }
        ids
    }

    /// One past the last entry of the item at `index` and its sub-items.
    fn subtree_end(&self, index: usize) -> usize {
        let ids = self.subtree_ids(index);
        let mut end = index + 1;
        while end < self.entries.len() {
            let inside = match &self.entries[end].kind {
                Kind::Head(h) => ids.contains(&h.id),
                Kind::Body(b) => b.owner.is_some_and(|o| ids.contains(&o)),
            };
            if !inside {
                break;
            }
            end += 1;
        }
        end
    }

    /// `end` moved back over blank lines, to before the blank lines that end
    /// what precedes it.
    fn before_blanks(&self, start: usize, mut end: usize) -> usize {
        while end > start + 1 && matches!(&self.entries[end - 1].kind, Kind::Body(b) if b.blank) {
            end -= 1;
        }
        end
    }

    fn shift_depth(&mut self, from: usize, to: usize, up: bool, by: usize) {
        for e in &mut self.entries[from..to] {
            if let Kind::Head(h) = &mut e.kind {
                h.depth = if up {
                    h.depth.saturating_sub(by)
                } else {
                    h.depth + by
                };
            }
        }
    }
}

fn indent_of(doc: &Document, item: &Item) -> String {
    let start = line_start(doc, item.range().start());
    let line = doc.slice(TextRange::new(start, line_end(doc, start)));
    split_indent(line).0.to_owned()
}

fn line_start(doc: &Document, at: TextSize) -> TextSize {
    let src = doc.source();
    let at = usize::from(at).min(src.len());
    to_size(src[..at].rfind('\n').map_or(0, |i| i + 1))
}

fn line_end(doc: &Document, at: TextSize) -> TextSize {
    let src = doc.source();
    let at = usize::from(at).min(src.len());
    to_size(src[at..].find('\n').map_or(src.len(), |i| at + i))
}

/// Where a region holding `element` ends: the end of its last line, before
/// the blank lines a list owns after its last item.
fn region_end(doc: &Document, element: &Element) -> TextSize {
    if let Element::PlainList(list) = element {
        return list
            .items()
            .last()
            .map_or(list.range().end(), |i| i.range().end());
    }
    let range = element.full_range();
    let text = doc.slice(range);
    let kept = text.trim_end_matches(['\n', ' ', '\t']);
    let end = range.start() + to_size(kept.len());
    let line = line_end(doc, end);
    if usize::from(line) < doc.source().len() {
        line + TextSize::from(1)
    } else {
        line
    }
}

/// The outermost list `item` belongs to.
fn top_list(item: &Item) -> PlainList {
    let mut list = item.list();
    while let Some(parent) = list.syntax().parent().and_then(Item::cast) {
        list = parent.list();
    }
    list
}

// ---------------------------------------------------------------------------
// Writing the structure back: org-list-write-struct
// ---------------------------------------------------------------------------

/// A bullet's value: digits, or one letter.
fn ordinal(bullet: &str) -> Option<(usize, usize)> {
    let start = bullet.find(|c: char| c.is_ascii_alphanumeric())?;
    let len = if bullet[start..].starts_with(|c: char| c.is_ascii_digit()) {
        bullet[start..]
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(bullet.len() - start)
    } else {
        1
    };
    Some((start, len))
}

fn has_digits(s: &str) -> bool {
    s.chars().any(|c| c.is_ascii_digit())
}

fn has_letter(s: &str) -> bool {
    s.chars().any(|c| c.is_ascii_alphabetic())
}

/// `org-list-inc-bullet-maybe`.
fn increment(bullet: &str) -> String {
    if let Some(i) = bullet.find(|c: char| c.is_ascii_digit()) {
        let len = bullet[i..]
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(bullet.len() - i);
        let n: u64 = bullet[i..i + len].parse().unwrap_or(0);
        return format!("{}{}{}", &bullet[..i], n + 1, &bullet[i + len..]);
    }
    if let Some(i) = bullet.find(|c: char| c.is_ascii_alphabetic()) {
        let c = bullet[i..].chars().next().unwrap_or('a');
        let next = char::from_u32(c as u32 + 1).unwrap_or(c);
        return format!("{}{}{}", &bullet[..i], next, &bullet[i + 1..]);
    }
    bullet.to_owned()
}

/// Replace the first run that `pred` names in `bullet` with `with`.
fn replace_ordinal(bullet: &str, with: &str) -> String {
    match ordinal(bullet) {
        Some((start, len)) => format!("{}{}{}", &bullet[..start], with, &bullet[start + len..]),
        None => bullet.to_owned(),
    }
}

fn matching_case(counter: &str, like: &str) -> String {
    if like.chars().any(|c| c.is_ascii_lowercase()) {
        counter.to_ascii_lowercase()
    } else {
        counter.to_ascii_uppercase()
    }
}

/// One item's bullet by `org-list-struct-fix-bul`.
fn fix_bullet(
    prev: Option<&str>,
    counter: Option<&str>,
    bullet: &str,
    alphabetical: bool,
) -> String {
    let alpha_counter = counter.filter(|c| has_letter(c));
    let num_counter = counter.filter(|c| has_digits(c));
    if let (Some(p), Some(c)) = (prev, alpha_counter)
        && has_letter(p)
    {
        return replace_ordinal(p, &matching_case(c, p));
    }
    if let (Some(p), Some(c)) = (prev, num_counter)
        && has_digits(p)
    {
        return replace_ordinal(p, c);
    }
    if let Some(p) = prev {
        return increment(p);
    }
    if let Some(c) = alpha_counter
        && alphabetical
        && has_letter(bullet)
    {
        return replace_ordinal(bullet, &matching_case(c, bullet));
    }
    if let Some(c) = num_counter
        && has_digits(bullet)
    {
        return replace_ordinal(bullet, c);
    }
    if alphabetical && bullet.chars().any(|c| c.is_ascii_uppercase()) {
        return replace_ordinal(bullet, "A");
    }
    if alphabetical && bullet.chars().any(|c| c.is_ascii_lowercase()) {
        return replace_ordinal(bullet, "a");
    }
    if ordinal(bullet).is_some() {
        return replace_ordinal(bullet, "1");
    }
    bullet.to_owned()
}

/// What the writer computed for an item.
#[derive(Debug, Clone)]
struct Placed {
    column: usize,
    bullet: String,
}

impl Placed {
    fn text_column(&self) -> usize {
        self.column + self.bullet.len() + 1
    }
}

/// A line of the result, and the source line it came from.
struct OutLine {
    src: Option<usize>,
    text: String,
}

impl Region {
    /// Bullets and columns for every item, as `org-list-write-struct` sets
    /// them, and the lines that result.
    #[allow(clippy::too_many_lines)] // Org's passes over the structure, then the lines
    fn render(
        &self,
        alphabetical_allowed: bool,
    ) -> Result<(Vec<OutLine>, Vec<Placed>), OperationError> {
        let n = self.entries.len();
        // Parents and the previous item of each item's list.
        let mut parent: Vec<Option<usize>> = vec![None; n];
        let mut prev: Vec<Option<usize>> = vec![None; n];
        let mut stack: Vec<usize> = Vec::new();
        let mut last_at: Vec<Option<usize>> = Vec::new();
        for (i, e) in self.entries.iter().enumerate() {
            match &e.kind {
                Kind::Head(h) => {
                    while stack.last().is_some_and(|&j| self.head(j).depth >= h.depth) {
                        stack.pop();
                    }
                    match stack.last() {
                        Some(&j) if self.head(j).depth + 1 == h.depth => parent[i] = Some(j),
                        None if h.depth == 0 => {}
                        _ => {
                            return Err(OperationError::NotAllowedHere {
                                kind: OrgSyntaxKind::ITEM,
                                scope: OrgSyntaxKind::PLAIN_LIST,
                            });
                        }
                    }
                    if last_at.len() <= h.depth {
                        last_at.resize(h.depth + 1, None);
                    }
                    prev[i] = last_at[h.depth];
                    last_at[h.depth] = Some(i);
                    last_at.truncate(h.depth + 1);
                    stack.push(i);
                }
                Kind::Body(b) => {
                    if b.blank {
                        continue;
                    }
                    // A line in an item's text ends every list deeper than
                    // the item; a line outside every item ends them all.
                    let keep = match b.owner {
                        Some(o) => self.head_index(o).map_or(0, |j| self.head(j).depth + 1),
                        None => 0,
                    };
                    last_at.truncate(keep);
                }
            }
        }
        // Whether each list may use letters: `org-list-use-alpha-bul-p`.
        let alphabetical = |first: usize| -> bool {
            if !alphabetical_allowed {
                return false;
            }
            let mut ascii: u32 = 64;
            let mut at = Some(first);
            while let Some(i) = at {
                match self.head(i).counter.as_deref() {
                    Some(c) if has_letter(c) => {
                        ascii = c
                            .to_ascii_uppercase()
                            .chars()
                            .next()
                            .map_or(ascii, |ch| ch as u32);
                    }
                    _ => ascii += 1,
                }
                if ascii > 90 {
                    return false;
                }
                at = (i + 1..n).find(|&j| prev[j] == Some(i));
            }
            true
        };
        let mut bullets: Vec<String> = vec![String::new(); n];
        for i in 0..n {
            if let Kind::Head(h) = &self.entries[i].kind {
                let p = prev[i].map(|j| bullets[j].clone());
                let alpha = p.is_none() && alphabetical(i);
                bullets[i] = fix_bullet(p.as_deref(), h.counter.as_deref(), &h.bullet, alpha);
            }
        }
        // Columns: `org-list-struct-fix-ind`.
        let mut placed: Vec<Option<Placed>> = vec![None; n];
        for i in 0..n {
            if matches!(self.entries[i].kind, Kind::Head(_)) {
                let column = match parent[i] {
                    Some(j) => placed[j].as_ref().map_or(self.base, Placed::text_column),
                    None => self.base,
                };
                let mut bullet = bullets[i].clone();
                // An item at column 0 cannot have a star: it would be a
                // headline (`org-list-indent-item-generic`).
                if column == 0 && bullet == "*" {
                    "-".clone_into(&mut bullet);
                }
                bullets[i].clone_from(&bullet);
                placed[i] = Some(Placed { column, bullet });
            }
        }
        let text_of = |id: Option<Id>| -> (usize, usize) {
            // The owner's text column and its column, or the base.
            match id.and_then(|o| self.head_index(o)) {
                Some(j) => placed[j]
                    .as_ref()
                    .map_or((self.base, self.base), |p| (p.text_column(), p.column)),
                None => (self.base, self.base),
            }
        };
        let old_text_of = |id: Id| -> Option<usize> {
            self.old_text
                .iter()
                .find(|(i, _)| *i == id)
                .map(|(_, c)| *c)
        };
        let mut out = Vec::with_capacity(n);
        for (i, e) in self.entries.iter().enumerate() {
            match &e.kind {
                Kind::Head(h) => {
                    let p = placed[i].as_ref().expect("every item is placed");
                    let indent = match &h.old {
                        Some(old) if old.column == p.column => old.indent.clone(),
                        _ => " ".repeat(p.column),
                    };
                    let bullet = match &h.old {
                        Some(old)
                            if old.bullet.trim_end() == p.bullet
                                && old.bullet.len() == p.bullet.len() + 1
                                && old.bullet.ends_with(' ') =>
                        {
                            old.bullet.clone()
                        }
                        _ => format!("{} ", p.bullet),
                    };
                    let text = if h.rest.is_empty() {
                        format!("{indent}{bullet}")
                    } else {
                        format!("{indent}{bullet}{}", h.rest)
                    };
                    out.push(OutLine { src: e.src, text });
                }
                Kind::Body(b) => {
                    if b.blank {
                        out.push(OutLine {
                            src: e.src,
                            text: b.text.clone(),
                        });
                        continue;
                    }
                    let (owner_text, owner_column) = text_of(b.owner);
                    let floor = if b.owner.is_some() {
                        owner_column + 1
                    } else {
                        0
                    };
                    let column = match &b.old {
                        Some(old) if old.owner == b.owner => {
                            let before = b.owner.and_then(old_text_of).unwrap_or(old.owner_text);
                            if owner_text == before {
                                old.column
                            } else {
                                (old.column + owner_text).saturating_sub(before).max(floor)
                            }
                        }
                        Some(old) => {
                            let relative = old.column.saturating_sub(old.owner_text);
                            (owner_text + relative).max(floor)
                        }
                        None => owner_text.max(floor),
                    };
                    let indent = match &b.old {
                        Some(old) if old.column == column => old.indent.clone(),
                        _ => " ".repeat(column),
                    };
                    out.push(OutLine {
                        src: e.src,
                        text: format!("{indent}{}", b.text),
                    });
                }
            }
        }
        Ok((out, placed.into_iter().flatten().collect()))
    }

    /// The edits that turn the region's lines into `out`, touching only what
    /// changes.
    fn edits(&self, out: &[OutLine]) -> Vec<Edit> {
        let mut raw: Vec<Edit> = Vec::new();
        let line_end = |i: usize| -> TextSize {
            let l = &self.lines[i];
            l.start + to_size(l.text.len())
        };
        let next_start = |i: usize| -> TextSize {
            if i < self.lines.len() {
                self.lines[i].start
            } else {
                self.end
            }
        };
        let mut last_kept: Option<usize> = None;
        let mut p = 0usize;
        let ends_without_newline = self.lines.last().is_some_and(|l| !l.has_newline);
        for line in out {
            let kept = line.src.filter(|&s| last_kept.is_none_or(|k| s > k));
            match kept {
                Some(s) => {
                    if p < s {
                        raw.push(Edit {
                            range: TextRange::new(next_start(p), next_start(s)),
                            replacement: String::new(),
                        });
                    }
                    let old = &self.lines[s].text;
                    if *old != line.text {
                        let (a, b) = common_ends(old, &line.text);
                        raw.push(Edit {
                            range: TextRange::new(
                                self.lines[s].start + to_size(a),
                                line_end(s) - to_size(b),
                            ),
                            replacement: line.text[a..line.text.len() - b].to_owned(),
                        });
                    }
                    last_kept = Some(s);
                    p = s + 1;
                }
                None => {
                    if p >= self.lines.len() && ends_without_newline {
                        raw.push(Edit {
                            range: TextRange::empty(self.end),
                            replacement: format!("\n{}", line.text),
                        });
                    } else {
                        raw.push(Edit {
                            range: TextRange::empty(next_start(p)),
                            replacement: format!("{}\n", line.text),
                        });
                    }
                }
            }
        }
        if p < self.lines.len() {
            let mut start = next_start(p);
            // A last line with no line break takes the one before it.
            if ends_without_newline && p > 0 && last_kept == Some(p - 1) {
                start = line_end(p - 1);
            }
            raw.push(Edit {
                range: TextRange::new(start, self.end),
                replacement: String::new(),
            });
        }
        // Each edit kept apart, an insertion apart from the line it stands
        // before, so what was on that line maps past the lines written above
        // it, never over them.
        raw
    }

    /// Write the region back and check it reads as `self` says.
    fn compile(&self, doc: &Document) -> Result<EditSet, OperationError> {
        let refused = OperationError::NotAllowedHere {
            kind: OrgSyntaxKind::ITEM,
            scope: OrgSyntaxKind::PLAIN_LIST,
        };
        let (out, _) = self.render(doc.config().list_alphabetical())?;
        let edits = self.edits(&out);
        if edits.is_empty() {
            return Ok(empty_edit_set(doc.source()));
        }
        let set = EditSet::new(doc.source(), edits)?;
        let next = doc.apply(&set);
        if next.headings().count() != doc.headings().count() {
            return Err(refused);
        }
        let added: usize = set.edits().iter().map(|e| e.replacement.len()).sum();
        let removed: usize = set.edits().iter().map(|e| usize::from(e.range.len())).sum();
        let end = to_size((usize::from(self.end) + added).saturating_sub(removed));
        let found = items_in(&next, TextRange::new(self.start, end));
        let want: Vec<(usize, bool, bool)> = self
            .entries
            .iter()
            .filter_map(|e| match &e.kind {
                Kind::Head(h) => Some((h.depth, h.checkbox, h.tag)),
                Kind::Body(_) => None,
            })
            .collect();
        if found != want {
            return Err(refused);
        }
        Ok(set)
    }
}

fn common_ends(a: &str, b: &str) -> (usize, usize) {
    let mut pre = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    while !a.is_char_boundary(pre) || !b.is_char_boundary(pre) {
        pre -= 1;
    }
    let max = a.len().min(b.len()) - pre;
    let mut suf = a
        .bytes()
        .rev()
        .zip(b.bytes().rev())
        .take(max)
        .take_while(|(x, y)| x == y)
        .count();
    while !a.is_char_boundary(a.len() - suf) || !b.is_char_boundary(b.len() - suf) {
        suf -= 1;
    }
    (pre, suf)
}

/// Every item that starts in `range`, in order, with its depth among them,
/// whether it has a box and whether it has a term.
fn items_in(doc: &Document, range: TextRange) -> Vec<(usize, bool, bool)> {
    doc.root()
        .descendants()
        .filter_map(Item::cast)
        .filter(|i| range.contains(i.range().start()))
        .map(|i| {
            let depth = i
                .syntax()
                .ancestors()
                .skip(1)
                .filter_map(Item::cast)
                .filter(|a| range.contains(a.range().start()))
                .count();
            (depth, i.checkbox().is_some(), i.tag().is_some())
        })
        .collect()
}

fn refused() -> OperationError {
    OperationError::NotAllowedHere {
        kind: OrgSyntaxKind::ITEM,
        scope: OrgSyntaxKind::PLAIN_LIST,
    }
}

fn read_around(doc: &Document, item: &Item) -> Result<(Region, usize), OperationError> {
    let top = top_list(item);
    let region = Region::read(doc, &[Element::PlainList(top)]);
    let index = region.item_at(item).ok_or_else(refused)?;
    Ok((region, index))
}

/// What follows the bullet of a new item: its box, its term and its text's
/// first line; and the rest of its lines.
fn render_input(input: &ItemInput) -> Result<(String, Vec<String>), OperationError> {
    if input
        .tag
        .as_deref()
        .is_some_and(|t| t.contains(['\n', '\r']))
    {
        return Err(OperationError::InvalidText);
    }
    let mut lines = input.text.split('\n').map(|l| l.trim_end_matches('\r'));
    let first = lines.next().unwrap_or("");
    let mut head = String::new();
    if let Some(state) = input.checkbox {
        head.push_str(match state {
            CheckboxState::Unchecked => "[ ] ",
            CheckboxState::Checked => "[X] ",
            CheckboxState::Partial => "[-] ",
        });
    }
    if let Some(tag) = &input.tag {
        if tag.is_empty() {
            head.push_str(" :: ");
        } else {
            head.push_str(tag);
            head.push_str(" :: ");
        }
    }
    head.push_str(first);
    let rest = lines
        .map(|l| l.trim_start_matches([' ', '\t']).to_owned())
        .collect();
    Ok((head, rest))
}

impl Region {
    fn new_item(
        &mut self,
        at: usize,
        depth: usize,
        bullet: String,
        input: &ItemInput,
    ) -> Result<Id, OperationError> {
        let (rest, more) = render_input(input)?;
        let id = self.new_id();
        let mut added = vec![Entry {
            kind: Kind::Head(Head {
                id,
                depth,
                bullet,
                counter: None,
                rest,
                old: None,
                checkbox: input.checkbox.is_some(),
                // An empty term is written as Org writes it, and reads as no
                // term until one is written before its `::`.
                tag: input.tag.as_deref().is_some_and(|t| !t.is_empty()),
            }),
            src: None,
        }];
        for line in more {
            let blank = line.is_empty();
            added.push(Entry {
                kind: Kind::Body(Body {
                    owner: Some(id),
                    text: line,
                    blank,
                    element: None,
                    old: None,
                }),
                src: None,
            });
        }
        self.entries.splice(at..at, added);
        Ok(id)
    }
}

// ---------------------------------------------------------------------------
// The operations
// ---------------------------------------------------------------------------

pub(super) fn compile_insert_item(
    doc: &Document,
    at: ItemDest,
    input: &ItemInput,
) -> Result<EditSet, OperationError> {
    let (ItemDest::Before(target) | ItemDest::After(target) | ItemDest::FirstChild(target)) = at;
    let item = resolve_view::<Item>(doc, target, ITEM_KINDS)?;
    let (mut region, index) = read_around(doc, &item)?;
    let head = region.head(index).clone();
    let (pos, depth) = match at {
        ItemDest::Before(_) => (index, head.depth),
        ItemDest::After(_) => {
            let end = region.subtree_end(index);
            (region.before_blanks(index, end), head.depth)
        }
        ItemDest::FirstChild(_) => {
            let end = region.subtree_end(index);
            let first_child = (index + 1..end).find(
                |&j| matches!(&region.entries[j].kind, Kind::Head(h) if h.depth == head.depth + 1),
            );
            match first_child {
                Some(j) => (j, head.depth + 1),
                None => (region.before_blanks(index, end), head.depth + 1),
            }
        }
    };
    region.new_item(pos, depth, head.bullet.clone(), input)?;
    region.compile(doc)
}

pub(super) fn compile_split_item(
    doc: &Document,
    target: NodeRef,
    at: TextSize,
    to: SplitTo,
    checkbox: Option<CheckboxState>,
    tag: Option<&str>,
) -> Result<EditSet, OperationError> {
    let item = resolve_view::<Item>(doc, target, ITEM_KINDS)?;
    let (mut region, index) = read_around(doc, &item)?;
    let head = region.head(index).clone();
    let first_para = region
        .first_paragraph
        .iter()
        .find(|(i, _)| *i == head.id)
        .and_then(|(_, p)| *p);
    // The lines of the item's first paragraph: its first line and the body
    // lines of that paragraph after it.
    let mut para_end = index + 1;
    while para_end < region.entries.len() {
        match &region.entries[para_end].kind {
            Kind::Body(b)
                if b.owner == Some(head.id)
                    && !b.blank
                    && first_para.is_some()
                    && b.element == first_para =>
            {
                para_end += 1;
            }
            _ => break,
        }
    }
    // Where `at` falls: the first line's text, or a later line of the paragraph.
    let line = region.line_index(at).ok_or(OperationError::InvalidOffset)?;
    let src = |j: usize| region.entries[j].src;
    let at_entry = (index..para_end)
        .find(|&j| src(j) == Some(line))
        .ok_or(OperationError::InvalidOffset)?;
    let line_text = &region.lines[line].text;
    let col = usize::from(at - region.lines[line].start);
    if !line_text.is_char_boundary(col) {
        return Err(OperationError::InvalidOffset);
    }
    let (kept, moved_first) = if at_entry == index {
        // On the first line: `at` must be in its text, after the bullet,
        // box and term.
        let text_start = text_start_on_first_line(&item, doc, region.lines[line].start)
            .ok_or(OperationError::InvalidOffset)?;
        if col < text_start || col > line_text.len() {
            return Err(OperationError::InvalidOffset);
        }
        let prefix_len = line_text.len() - head.rest.len();
        (
            line_text[prefix_len..col].to_owned(),
            line_text[col..].to_owned(),
        )
    } else {
        let Kind::Body(b) = &region.entries[at_entry].kind else {
            return Err(OperationError::InvalidOffset);
        };
        let indent = line_text.len() - b.text.len();
        if col < indent || col > line_text.len() {
            return Err(OperationError::InvalidOffset);
        }
        (
            line_text[indent..col].to_owned(),
            line_text[col..].to_owned(),
        )
    };
    // The text that moves: the rest of `at`'s line, and the paragraph's
    // lines after it.
    let mut moved = vec![moved_first];
    for e in &region.entries[at_entry + 1..para_end] {
        if let Kind::Body(b) = &e.kind {
            moved.push(b.text.clone());
        }
    }
    match &mut region.entries[at_entry].kind {
        Kind::Head(h) => h.rest = kept,
        Kind::Body(b) => b.text = kept,
    }
    region.entries.drain(at_entry + 1..para_end);
    let end = region.subtree_end(index);
    let first_child = (index + 1..end)
        .find(|&j| matches!(&region.entries[j].kind, Kind::Head(h) if h.depth == head.depth + 1));
    let (pos, depth) = match (to, first_child) {
        (SplitTo::FirstChild, Some(j)) => (j, head.depth + 1),
        (SplitTo::FirstChild, None) => (region.before_blanks(index, end), head.depth + 1),
        (SplitTo::After, _) => (region.before_blanks(index, end), head.depth),
    };
    let input = ItemInput {
        checkbox,
        tag: tag.map(str::to_owned),
        text: moved.join("\n"),
    };
    region.new_item(pos, depth, head.bullet.clone(), &input)?;
    region.compile(doc)
}

/// The column where an item's text starts on its first line: after the
/// bullet, the counter, the box and the term.
fn text_start_on_first_line(item: &Item, doc: &Document, line: TextSize) -> Option<usize> {
    let line_end = line_end(doc, line);
    let mut end = item.bullet().range().end();
    for kind in [OrgSyntaxKind::COUNTER, OrgSyntaxKind::CHECKBOX] {
        if let Some(n) = item.syntax().children().find(|n| n.kind() == kind) {
            end = end.max(n.text_range().end());
        }
    }
    if let Some(tag) = item.tag() {
        // The term's `::`, and the spaces after it.
        let after = doc.slice(TextRange::new(tag.range().end(), line_end));
        let colons = after.find("::")? + 2;
        end = tag.range().end() + to_size(colons);
    }
    let rest = doc.slice(TextRange::new(end, line_end));
    let spaces = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    Some(usize::from(end - line) + spaces)
}

pub(super) fn compile_join_items(
    doc: &Document,
    target: NodeRef,
) -> Result<EditSet, OperationError> {
    let item = resolve_view::<Item>(doc, target, ITEM_KINDS)?;
    let (mut region, index) = read_around(doc, &item)?;
    let head = region.head(index).clone();
    let next = (index + 1..region.entries.len())
        .find(|&j| matches!(region.entries[j].kind, Kind::Head(_)))
        .ok_or_else(refused)?;
    // The last line before the next item, blank lines aside, must be the
    // target's own.
    let mut last = next - 1;
    while last > index && matches!(&region.entries[last].kind, Kind::Body(b) if b.blank) {
        last -= 1;
    }
    let own = match &region.entries[last].kind {
        Kind::Head(h) => h.id == head.id,
        Kind::Body(b) => b.owner == Some(head.id),
    };
    if !own {
        return Err(refused());
    }
    let joined = region.head(next).clone();
    let shift = joined.depth.saturating_sub(head.depth);
    // The joined item's text without its counter and box.
    let joined_text = strip_counter_and_box(&joined.rest);
    match &mut region.entries[last].kind {
        Kind::Head(h) => h.rest.push_str(&joined_text),
        Kind::Body(b) => b.text.push_str(&joined_text),
    }
    let end = region.subtree_end(next);
    // The joined item's own lines are the target's now; its sub-items keep
    // their place, at most one level under the target.
    for e in &mut region.entries[next + 1..end] {
        if let Kind::Body(b) = &mut e.kind
            && b.owner == Some(joined.id)
        {
            b.owner = Some(head.id);
        }
    }
    region.shift_depth(next + 1, end, true, shift);
    region.entries.drain(last + 1..=next);
    region.compile(doc)
}

fn strip_counter_and_box(rest: &str) -> String {
    let mut s = rest;
    if s.starts_with("[@")
        && let Some(i) = s.find(']')
    {
        s = s[i + 1..].trim_start_matches([' ', '\t']);
    }
    for box_ in ["[ ]", "[X]", "[x]", "[-]"] {
        if let Some(after) = s.strip_prefix(box_) {
            s = after.trim_start_matches([' ', '\t']);
            break;
        }
    }
    s.to_owned()
}

pub(super) fn compile_indent_item(
    doc: &Document,
    target: NodeRef,
) -> Result<EditSet, OperationError> {
    let item = resolve_view::<Item>(doc, target, ITEM_KINDS)?;
    if item.prev_sibling().is_none() {
        return Err(refused());
    }
    let (mut region, index) = read_around(doc, &item)?;
    let end = region.subtree_end(index);
    region.shift_depth(index, end, false, 1);
    region.compile(doc)
}

pub(super) fn compile_outdent_item(
    doc: &Document,
    target: NodeRef,
) -> Result<EditSet, OperationError> {
    let item = resolve_view::<Item>(doc, target, ITEM_KINDS)?;
    if item.parent_item().is_none() {
        return Err(refused());
    }
    let (mut region, index) = read_around(doc, &item)?;
    let end = region.subtree_end(index);
    // The item and its sub-items go one level out; the items after it in
    // its list, one level deeper than it now, become its sub-items, as
    // `org-list-struct-outdent` reparents them.
    region.shift_depth(index, end, true, 1);
    region.compile(doc)
}

pub(super) fn compile_convert_item_to_text(
    doc: &Document,
    target: NodeRef,
) -> Result<EditSet, OperationError> {
    let item = resolve_view::<Item>(doc, target, ITEM_KINDS)?;
    let (mut region, index) = read_around(doc, &item)?;
    let head = region.head(index).clone();
    let parent = item
        .parent_item()
        .and_then(|p| region.item_at(&p))
        .map(|j| region.head(j).id);
    let end = region.subtree_end(index);
    for e in &mut region.entries[index + 1..end] {
        if let Kind::Body(b) = &mut e.kind
            && b.owner == Some(head.id)
        {
            b.owner = parent;
        }
    }
    region.shift_depth(index + 1, end, true, 1);
    let old_text = region
        .old_text
        .iter()
        .find(|(i, _)| *i == head.id)
        .map_or(0, |(_, c)| *c);
    let old = head.old.as_ref();
    region.entries[index].kind = Kind::Body(Body {
        owner: parent,
        text: head.rest.clone(),
        blank: head.rest.is_empty(),
        element: None,
        old: old.map(|_| OldBody {
            indent: String::new(),
            column: old_text,
            owner: Some(head.id),
            owner_text: old_text,
        }),
    });
    if head.rest.is_empty() {
        region.entries[index].kind = Kind::Body(Body {
            owner: parent,
            text: String::new(),
            blank: true,
            element: None,
            old: None,
        });
    }
    region.compile(doc)
}

#[allow(clippy::too_many_lines)] // the paragraph's two homes, then its lines
pub(super) fn compile_convert_to_items(
    doc: &Document,
    range: TextRange,
    bullet: BulletStyle,
    checkbox: Option<CheckboxState>,
) -> Result<EditSet, OperationError> {
    let paragraph = doc
        .root()
        .descendants()
        .filter_map(Element::cast)
        .filter(|e| e.syntax().kind() == OrgSyntaxKind::PARAGRAPH)
        .find(|e| {
            e.syntax().text_range().contains_range(range)
                || e.syntax().text_range().start() == range.start()
        })
        .ok_or(OperationError::WrongKind {
            expected: PARAGRAPH_KINDS,
            actual: OrgSyntaxKind::DOCUMENT,
        })?;
    if line_start(doc, range.start()) != range.start() {
        return Err(OperationError::InvalidOffset);
    }
    // The paragraphs the range reaches, the first and its siblings after
    // it, as a region of lines `org-toggle-item` reads.
    let mut paragraphs = vec![paragraph.clone()];
    while let Some(next) = paragraphs.last().and_then(ElementView::next_element) {
        if next.syntax().kind() != OrgSyntaxKind::PARAGRAPH
            || next.syntax().text_range().start() >= range.end()
        {
            break;
        }
        paragraphs.push(next);
    }
    let starts: Vec<TextSize> = paragraphs.iter().map(|p| p.full_range().start()).collect();
    let in_item = paragraph.syntax().parent().and_then(Item::cast);
    let (mut region, owner_depth) = if let Some(item) = &in_item {
        let (region, index) = read_around(doc, item)?;
        let depth = region.head(index).depth + 1;
        let id = region.head(index).id;
        (region, Some((id, depth)))
    } else {
        {
            let indent = {
                let start = paragraph.syntax().text_range().start();
                let line = doc.slice(TextRange::new(start, line_end(doc, start)));
                column_of(split_indent(line).0)
            };
            let mut run = Vec::new();
            let same_column = |list: &PlainList| {
                list.items()
                    .next()
                    .is_some_and(|i| column_of(&indent_of(doc, &i)) == indent)
            };
            if let Some(Element::PlainList(prev)) = paragraph.prev_element()
                && same_column(&prev)
            {
                run.push(Element::PlainList(prev));
            }
            run.extend(paragraphs.iter().cloned());
            if let Some(Element::PlainList(next)) =
                paragraphs.last().and_then(ElementView::next_element)
                && same_column(&next)
            {
                run.push(Element::PlainList(next));
            }
            (Region::read(doc, &run), None)
        }
    };
    let (owner, depth) = match owner_depth {
        Some((id, depth)) => (Some(id), depth),
        None => (None, 0),
    };
    let first = region
        .line_index(range.start())
        .ok_or(OperationError::InvalidOffset)?;
    // A range reaching into the blank lines a paragraph owns ends with
    // its text.
    let end = paragraphs.last().map_or(range.end(), |p| {
        range.end().min(super::element::content_end(doc, p))
    });
    let last = region
        .line_index(if end <= range.start() {
            range.start()
        } else {
            end - TextSize::from(1)
        })
        .ok_or(OperationError::InvalidOffset)?;
    let mut converted = 0;
    let written = bullet.written();
    for e in &mut region.entries {
        let Some(s) = e.src else { continue };
        if s < first || s > last {
            continue;
        }
        let Kind::Body(b) = &e.kind else {
            return Err(OperationError::InvalidOffset);
        };
        if b.owner != owner || !b.element.is_some_and(|e| starts.contains(&e)) {
            return Err(OperationError::InvalidOffset);
        }
        if b.blank {
            continue;
        }
        let mut rest = String::new();
        if let Some(state) = checkbox {
            rest.push_str(match state {
                CheckboxState::Unchecked => "[ ] ",
                CheckboxState::Checked => "[X] ",
                CheckboxState::Partial => "[-] ",
            });
        }
        rest.push_str(&b.text);
        let id = region.next_id;
        region.next_id += 1;
        e.kind = Kind::Head(Head {
            id,
            depth,
            bullet: written.clone(),
            counter: None,
            rest,
            old: None,
            checkbox: checkbox.is_some(),
            tag: false,
        });
        converted += 1;
    }
    if converted == 0 {
        return Err(OperationError::InvalidOffset);
    }
    region.compile(doc)
}

/// The item `to` names, in the same outermost list as `item`, and the
/// depth an item written there takes.
fn destination(
    doc: &Document,
    region: &Region,
    item: &Item,
    to: ItemDest,
) -> Result<(usize, usize, ItemDest), OperationError> {
    let (ItemDest::Before(target) | ItemDest::After(target) | ItemDest::FirstChild(target)) = to;
    let dest = resolve_view::<Item>(doc, target, ITEM_KINDS)?;
    if top_list(&dest).syntax() != top_list(item).syntax() {
        return Err(refused());
    }
    let index = region.item_at(&dest).ok_or_else(refused)?;
    let depth = match to {
        ItemDest::FirstChild(_) => region.head(index).depth + 1,
        ItemDest::Before(_) | ItemDest::After(_) => region.head(index).depth,
    };
    Ok((index, depth, to))
}

impl Region {
    /// Where an item written at `to` (whose item is at `index`) goes among
    /// the entries.
    fn position(&self, index: usize, to: ItemDest) -> usize {
        let depth = self.head(index).depth;
        match to {
            ItemDest::Before(_) => index,
            ItemDest::After(_) => self.before_blanks(index, self.subtree_end(index)),
            ItemDest::FirstChild(_) => {
                let end = self.subtree_end(index);
                (index + 1..end)
                    .find(
                        |&j| matches!(&self.entries[j].kind, Kind::Head(h) if h.depth == depth + 1),
                    )
                    .unwrap_or_else(|| self.before_blanks(index, end))
            }
        }
    }

    /// The id of the item whose sub-item the item at `index` is.
    fn parent_id(&self, index: usize) -> Option<Id> {
        let depth = self.head(index).depth;
        (0..index).rev().find_map(|j| match &self.entries[j].kind {
            Kind::Head(h) if h.depth + 1 == depth => Some(Some(h.id)),
            Kind::Head(h) if h.depth < depth => Some(None),
            _ => None,
        })?
    }

    /// The parent and the bullet an item written at `to` (whose item is at
    /// `index`) has there: the bullet of the item it is written beside, or
    /// of the first sub-item it goes before.
    fn joins(&self, index: usize, to: ItemDest) -> (Option<Id>, Option<String>) {
        match to {
            ItemDest::Before(_) | ItemDest::After(_) => {
                (self.parent_id(index), Some(self.head(index).bullet.clone()))
            }
            ItemDest::FirstChild(_) => {
                let at = self.position(index, to);
                let bullet = match self.entries.get(at).map(|e| &e.kind) {
                    Some(Kind::Head(h)) if h.depth == self.head(index).depth + 1 => {
                        Some(h.bullet.clone())
                    }
                    _ => None,
                };
                (Some(self.head(index).id), bullet)
            }
        }
    }

    /// The index of the item before or after the item at `index` in its
    /// list.
    fn sibling(&self, index: usize, after: bool) -> Option<usize> {
        let depth = self.head(index).depth;
        let found = if after {
            (self.subtree_end(index)..self.entries.len())
                .find(|&j| matches!(&self.entries[j].kind, Kind::Head(h) if h.depth <= depth))
        } else {
            (0..index)
                .rev()
                .find(|&j| matches!(&self.entries[j].kind, Kind::Head(h) if h.depth <= depth))
        }?;
        // A line of the parent's text between them ends the list.
        let (from, to) = if after {
            (index, found)
        } else {
            (found, index)
        };
        let parent = self.parent_id(index);
        let broken = self.entries[from..to]
            .iter()
            .any(|e| matches!(&e.kind, Kind::Body(b) if !b.blank && b.owner == parent));
        (self.head(found).depth == depth && !broken).then_some(found)
    }

    /// The entries of the item at `index` and its sub-items, without the
    /// blank lines that end them, which stay where they are, as
    /// `org-list-swap-items` leaves them.
    fn chunk(&self, index: usize) -> std::ops::Range<usize> {
        index..self.before_blanks(index, self.subtree_end(index))
    }
}

pub(super) fn compile_move_item(
    doc: &Document,
    target: NodeRef,
    to: ItemDest,
) -> Result<EditSet, OperationError> {
    let item = resolve_view::<Item>(doc, target, ITEM_KINDS)?;
    let (mut region, index) = read_around(doc, &item)?;
    let (dest, depth, to) = destination(doc, &region, &item, to)?;
    let chunk = region.chunk(index);
    // Never into itself.
    if (index..region.subtree_end(index)).contains(&dest) {
        return Err(refused());
    }
    let head = region.head(index).clone();
    let (parent, bullet) = region.joins(dest, to);
    let same_list = parent == region.parent_id(index) && depth == head.depth;
    // A swap with the sibling next to it keeps the lines between them
    // where they are, as `org-move-item-up` and `-down` write it.
    let sibling_before = matches!(to, ItemDest::Before(_))
        && same_list
        && region.sibling(index, false) == Some(dest);
    let sibling_after =
        matches!(to, ItemDest::After(_)) && same_list && region.sibling(index, true) == Some(dest);
    if sibling_before || sibling_after {
        let (first, second) = if sibling_before {
            (region.chunk(dest), chunk)
        } else {
            (chunk, region.chunk(dest))
        };
        let a: Vec<Entry> = region.entries[first.clone()].to_vec();
        let between: Vec<Entry> = region.entries[first.end..second.start].to_vec();
        let b: Vec<Entry> = region.entries[second.clone()].to_vec();
        let swapped: Vec<Entry> = b.into_iter().chain(between).chain(a).collect();
        region.entries.splice(first.start..second.end, swapped);
        return region.compile(doc);
    }
    let mut moved: Vec<Entry> = region.entries.drain(chunk.clone()).collect();
    let delta = depth.cast_signed() - head.depth.cast_signed();
    for e in &mut moved {
        if let Kind::Head(h) = &mut e.kind {
            h.depth = h.depth.saturating_add_signed(delta);
        }
    }
    if !same_list
        && let Some(bullet) = bullet
        && let Some(Entry {
            kind: Kind::Head(h),
            ..
        }) = moved.first_mut()
    {
        h.bullet = bullet;
    }
    let dest = if dest > index {
        dest - (chunk.end - chunk.start)
    } else {
        dest
    };
    let at = region.position(dest, to);
    region.entries.splice(at..at, moved);
    region.compile(doc)
}

pub(super) fn compile_clone_item(
    doc: &Document,
    target: NodeRef,
    to: ItemDest,
) -> Result<EditSet, OperationError> {
    let item = resolve_view::<Item>(doc, target, ITEM_KINDS)?;
    let (mut region, index) = read_around(doc, &item)?;
    let (dest, depth, to) = destination(doc, &region, &item, to)?;
    if (index + 1..region.subtree_end(index)).contains(&dest) {
        return Err(refused());
    }
    let head = region.head(index).clone();
    let (parent, bullet) = region.joins(dest, to);
    let same_list = parent == region.parent_id(index) && depth == head.depth;
    let delta = depth.cast_signed() - head.depth.cast_signed();
    // New ids for the copy, each line keeping where it sat under its item.
    let chunk = region.chunk(index);
    let mut ids: Vec<(Id, Id)> = Vec::new();
    let mut copy: Vec<Entry> = Vec::new();
    let original: Vec<Entry> = region.entries[chunk].to_vec();
    for e in original {
        match e.kind {
            Kind::Head(mut h) => {
                let id = region.new_id();
                ids.push((h.id, id));
                let text = region
                    .old_text
                    .iter()
                    .find(|(i, _)| *i == h.id)
                    .map(|(_, c)| *c);
                if let Some(c) = text {
                    region.old_text.push((id, c));
                }
                h.id = id;
                h.depth = h.depth.saturating_add_signed(delta);
                h.old = None;
                copy.push(Entry {
                    kind: Kind::Head(h),
                    src: None,
                });
            }
            Kind::Body(mut b) => {
                let owner = b
                    .owner
                    .map(|o| ids.iter().find(|(old, _)| *old == o).map_or(o, |(_, n)| *n));
                b.owner = owner;
                b.old = b.old.map(|mut old| {
                    old.owner = owner;
                    old
                });
                copy.push(Entry {
                    kind: Kind::Body(b),
                    src: None,
                });
            }
        }
    }
    if !same_list
        && let Some(bullet) = bullet
        && let Some(Entry {
            kind: Kind::Head(h),
            ..
        }) = copy.first_mut()
    {
        h.bullet = bullet;
    }
    let at = region.position(dest, to);
    region.entries.splice(at..at, copy);
    region.compile(doc)
}

pub(super) fn compile_delete_item(
    doc: &Document,
    target: NodeRef,
) -> Result<EditSet, OperationError> {
    let item = resolve_view::<Item>(doc, target, ITEM_KINDS)?;
    let (mut region, index) = read_around(doc, &item)?;
    let end = region.subtree_end(index);
    // The blank lines after it go with it while something follows in the
    // region, so the items around it keep their spacing; after the last,
    // the blank lines before it go, so no gap is left at the list's end.
    let range = if end < region.entries.len() {
        index..end
    } else {
        let mut start = index;
        while start > 0 && matches!(&region.entries[start - 1].kind, Kind::Body(b) if b.blank) {
            start -= 1;
        }
        start..region.before_blanks(index, end)
    };
    region.entries.drain(range);
    region.compile(doc)
}

pub(super) fn compile_set_list_bullet(
    doc: &Document,
    target: NodeRef,
    bullet: BulletStyle,
) -> Result<EditSet, OperationError> {
    let list = resolve_view::<PlainList>(doc, target, LIST_KINDS)?;
    let first = list.items().next().ok_or_else(refused)?;
    let (mut region, index) = read_around(doc, &first)?;
    let written = bullet.written();
    // Every item of the list takes the bullet, so the writer numbers them
    // from it.
    let depth = region.head(index).depth;
    let mut j = index;
    loop {
        if let Kind::Head(h) = &mut region.entries[j].kind {
            h.bullet.clone_from(&written);
        }
        let end = region.subtree_end(j);
        match region.entries.get(end) {
            Some(Entry {
                kind: Kind::Head(h),
                ..
            }) if h.depth == depth => j = end,
            _ => break,
        }
    }
    let set = region.compile(doc)?;
    // A bullet Org would not read here (a star at column 0, a letter where
    // letters are not allowed, a number on an item with a term) fails the
    // trial above; check the first item took it.
    let next = doc.apply(&set);
    let ok = next
        .root()
        .descendants()
        .filter_map(Item::cast)
        .find(|i| i.range().start() == set.map_offset(first.range().start(), crate::Bias::Left))
        .is_some_and(|i| {
            let b = i.bullet();
            let t = b.text();
            match bullet {
                BulletStyle::Hyphen => t == "-",
                BulletStyle::Plus => t == "+",
                BulletStyle::Asterisk => t == "*",
                BulletStyle::Number(_) => has_digits(t),
                BulletStyle::LowerLetter(_) => t.chars().any(|c| c.is_ascii_lowercase()),
                BulletStyle::UpperLetter(_) => t.chars().any(|c| c.is_ascii_uppercase()),
            }
        });
    if !ok {
        return Err(refused());
    }
    Ok(set)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operation::Operation;
    use crate::{ParseConfig, parse, parse_with};
    use std::fmt::Write as _;

    fn at(src: &str, needle: &str) -> TextSize {
        TextSize::try_from(src.find(needle).expect("needle in source")).expect("small")
    }

    fn item(doc: &Document, needle: &str) -> NodeRef {
        let off = at(doc.source(), needle);
        let i = doc
            .root()
            .descendants()
            .filter_map(Item::cast)
            .filter(|i| i.range().contains(off))
            .last()
            .expect("an item");
        NodeRef::of(&i)
    }

    fn list(doc: &Document, needle: &str) -> NodeRef {
        let off = at(doc.source(), needle);
        let l = doc
            .root()
            .descendants()
            .filter_map(PlainList::cast)
            .filter(|l| l.range().contains(off))
            .last()
            .expect("a list");
        NodeRef::of(&l)
    }

    fn run(doc: &Document, op: &Operation) -> Result<String, OperationError> {
        crate::compile(doc, op).map(|set| doc.apply(&set).source().to_owned())
    }

    fn input(text: &str) -> ItemInput {
        ItemInput {
            text: text.to_owned(),
            ..ItemInput::default()
        }
    }

    #[test]
    fn an_item_after_another_takes_its_bullet_and_the_list_is_renumbered() {
        let doc = parse("1. a\n2. b\n");
        let op = Operation::InsertItem {
            at: ItemDest::After(item(&doc, "a")),
            item: input("new"),
        };
        assert_eq!(run(&doc, &op).unwrap(), "1. a\n2. new\n3. b\n");
    }

    #[test]
    fn an_item_after_one_with_sub_items_goes_after_them() {
        let doc = parse("- a\n  - b\n- c\n");
        let op = Operation::InsertItem {
            at: ItemDest::After(item(&doc, "a")),
            item: input("new"),
        };
        assert_eq!(run(&doc, &op).unwrap(), "- a\n  - b\n- new\n- c\n");
    }

    #[test]
    fn a_first_child_goes_before_the_sub_items_or_starts_a_list() {
        let doc = parse("- a\n  - b\n");
        let op = Operation::InsertItem {
            at: ItemDest::FirstChild(item(&doc, "a")),
            item: input("new"),
        };
        assert_eq!(run(&doc, &op).unwrap(), "- a\n  - new\n  - b\n");
        let doc = parse("1. a\n2. b\n");
        let op = Operation::InsertItem {
            at: ItemDest::FirstChild(item(&doc, "a")),
            item: input("new"),
        };
        assert_eq!(run(&doc, &op).unwrap(), "1. a\n   1. new\n2. b\n");
    }

    #[test]
    fn an_item_before_the_first_takes_the_first_number() {
        let doc = parse("1. a\n2. b\n");
        let op = Operation::InsertItem {
            at: ItemDest::Before(item(&doc, "a")),
            item: input(""),
        };
        assert_eq!(run(&doc, &op).unwrap(), "1. \n2. a\n3. b\n");
    }

    #[test]
    fn a_new_item_writes_its_box_and_term() {
        let doc = parse("- [ ] a\n");
        let op = Operation::InsertItem {
            at: ItemDest::After(item(&doc, "a")),
            item: ItemInput {
                checkbox: Some(CheckboxState::Unchecked),
                tag: None,
                text: String::new(),
            },
        };
        assert_eq!(run(&doc, &op).unwrap(), "- [ ] a\n- [ ] \n");
        let doc = parse("- t :: d\n");
        let op = Operation::InsertItem {
            at: ItemDest::After(item(&doc, "d")),
            item: ItemInput {
                checkbox: None,
                tag: Some("u".to_owned()),
                text: "e".to_owned(),
            },
        };
        assert_eq!(run(&doc, &op).unwrap(), "- t :: d\n- u :: e\n");
    }

    #[test]
    fn splitting_moves_the_rest_and_keeps_the_sub_items() {
        let doc = parse("- abcd\n- e\n");
        let op = Operation::SplitItem {
            target: item(&doc, "abcd"),
            at: at(doc.source(), "cd"),
            to: SplitTo::After,
            checkbox: None,
            tag: None,
        };
        assert_eq!(run(&doc, &op).unwrap(), "- ab\n- cd\n- e\n");
        let doc = parse("1. abcd\n   1. x\n2. e\n");
        let op = Operation::SplitItem {
            target: item(&doc, "abcd"),
            at: at(doc.source(), "cd"),
            to: SplitTo::FirstChild,
            checkbox: None,
            tag: None,
        };
        assert_eq!(run(&doc, &op).unwrap(), "1. ab\n   1. cd\n   2. x\n2. e\n");
        let op = Operation::SplitItem {
            target: item(&doc, "abcd"),
            at: at(doc.source(), "cd"),
            to: SplitTo::After,
            checkbox: None,
            tag: None,
        };
        assert_eq!(run(&doc, &op).unwrap(), "1. ab\n   1. x\n2. cd\n3. e\n");
    }

    #[test]
    fn splitting_at_the_end_makes_an_empty_item_with_a_box() {
        let doc = parse("- [X] a\n");
        let op = Operation::SplitItem {
            target: item(&doc, "a"),
            at: at(doc.source(), "a") + TextSize::from(1),
            to: SplitTo::After,
            checkbox: Some(CheckboxState::Unchecked),
            tag: None,
        };
        assert_eq!(run(&doc, &op).unwrap(), "- [X] a\n- [ ] \n");
    }

    #[test]
    fn splitting_a_second_line_takes_it_and_the_lines_after() {
        let doc = parse("- one\n  two three\n  four\n- z\n");
        let op = Operation::SplitItem {
            target: item(&doc, "one"),
            at: at(doc.source(), "three"),
            to: SplitTo::After,
            checkbox: None,
            tag: None,
        };
        assert_eq!(
            run(&doc, &op).unwrap(),
            "- one\n  two \n- three\n  four\n- z\n"
        );
    }

    #[test]
    fn joining_takes_the_next_items_text() {
        let doc = parse("1. a\n2. b\n3. c\n");
        let op = Operation::JoinItems {
            target: item(&doc, "a"),
        };
        assert_eq!(run(&doc, &op).unwrap(), "1. ab\n2. c\n");
        let doc = parse("- a\n  - b\n    - c\n");
        let op = Operation::JoinItems {
            target: item(&doc, "a"),
        };
        assert_eq!(run(&doc, &op).unwrap(), "- ab\n  - c\n");
    }

    #[test]
    fn indenting_makes_an_item_a_sub_item_of_the_one_above() {
        let doc = parse("1. a\n2. b\n   1. c\n3. d\n");
        let op = Operation::IndentItem {
            target: item(&doc, "b"),
        };
        assert_eq!(run(&doc, &op).unwrap(), "1. a\n   1. b\n      1. c\n2. d\n");
    }

    #[test]
    fn the_first_item_cannot_be_indented() {
        let doc = parse("- a\n- b\n");
        let op = Operation::IndentItem {
            target: item(&doc, "a"),
        };
        assert!(matches!(
            run(&doc, &op),
            Err(OperationError::NotAllowedHere { .. })
        ));
    }

    #[test]
    fn outdenting_takes_the_later_siblings_as_sub_items() {
        let doc = parse("- a\n  - b\n  - c\n  - d\n- e\n");
        let op = Operation::OutdentItem {
            target: item(&doc, "c"),
        };
        assert_eq!(run(&doc, &op).unwrap(), "- a\n  - b\n- c\n  - d\n- e\n");
    }

    #[test]
    fn a_top_level_item_cannot_be_outdented() {
        let doc = parse("- a\n");
        let op = Operation::OutdentItem {
            target: item(&doc, "a"),
        };
        assert!(run(&doc, &op).is_err());
    }

    #[test]
    fn an_item_made_text_splits_its_list_and_hands_up_its_sub_items() {
        let doc = parse("1. a\n2. b\n3. c\n");
        let op = Operation::ConvertItemToText {
            target: item(&doc, "b"),
        };
        assert_eq!(run(&doc, &op).unwrap(), "1. a\nb\n1. c\n");
        let doc = parse("- a\n- b\n  - c\n");
        let op = Operation::ConvertItemToText {
            target: item(&doc, "b"),
        };
        assert_eq!(run(&doc, &op).unwrap(), "- a\nb\n- c\n");
        let doc = parse("- a\n  - b\n  - c\n");
        let op = Operation::ConvertItemToText {
            target: item(&doc, "b"),
        };
        assert_eq!(run(&doc, &op).unwrap(), "- a\n  b\n  - c\n");
    }

    #[test]
    fn a_line_becomes_an_item_and_joins_the_list_above() {
        let src = "- a\nb\n";
        let doc = parse(src);
        let op = Operation::ConvertToItems {
            range: TextRange::new(at(src, "b"), TextSize::of(src)),
            bullet: BulletStyle::Hyphen,
            checkbox: None,
        };
        assert_eq!(run(&doc, &op).unwrap(), "- a\n- b\n");
        let src = "1. a\n\nb\n";
        let doc = parse(src);
        let op = Operation::ConvertToItems {
            range: TextRange::new(at(src, "b"), TextSize::of(src)),
            bullet: BulletStyle::Hyphen,
            checkbox: None,
        };
        assert_eq!(run(&doc, &op).unwrap(), "1. a\n\n2. b\n");
        let src = "text\nmore\n";
        let doc = parse(src);
        let op = Operation::ConvertToItems {
            range: TextRange::new(at(src, "more"), TextSize::of(src)),
            bullet: BulletStyle::Number(BulletTerminator::Parenthesis),
            checkbox: Some(CheckboxState::Unchecked),
        };
        assert_eq!(run(&doc, &op).unwrap(), "text\n1) [ ] more\n");
    }

    #[test]
    fn a_paragraph_s_whole_range_becomes_items_its_blank_lines_kept() {
        let src = "one\ntwo\n\nafter\n";
        let doc = parse(src);
        let op = Operation::ConvertToItems {
            range: TextRange::new(TextSize::from(0), at(src, "after")),
            bullet: BulletStyle::Number(BulletTerminator::Period),
            checkbox: None,
        };
        assert_eq!(run(&doc, &op).unwrap(), "1. one\n2. two\n\nafter\n");
    }

    #[test]
    fn a_list_takes_a_bullet_and_is_renumbered() {
        let doc = parse("- a\n- b\n  - c\n");
        let op = Operation::SetListBullet {
            target: list(&doc, "a"),
            bullet: BulletStyle::Number(BulletTerminator::Parenthesis),
        };
        assert_eq!(run(&doc, &op).unwrap(), "1) a\n2) b\n   - c\n");
    }

    #[test]
    fn a_numbered_bullet_on_terms_and_a_letter_not_allowed_are_refused() {
        let doc = parse("- t :: a\n- u :: b\n");
        let op = Operation::SetListBullet {
            target: list(&doc, "a"),
            bullet: BulletStyle::Number(BulletTerminator::Period),
        };
        assert!(run(&doc, &op).is_err());
        let doc = parse("- a\n");
        let op = Operation::SetListBullet {
            target: list(&doc, "a"),
            bullet: BulletStyle::LowerLetter(BulletTerminator::Period),
        };
        assert!(run(&doc, &op).is_err());
        let doc = parse_with(
            "- a\n- b\n",
            &ParseConfig::default().with_list_alphabetical(true),
        );
        let op = Operation::SetListBullet {
            target: list(&doc, "a"),
            bullet: BulletStyle::LowerLetter(BulletTerminator::Period),
        };
        assert_eq!(run(&doc, &op).unwrap(), "a. a\nb. b\n");
    }

    #[test]
    fn a_split_in_a_description_list_gives_an_empty_term() {
        let doc = parse("- t :: d\n");
        let op = Operation::SplitItem {
            target: item(&doc, "d"),
            at: at(doc.source(), "d") + TextSize::from(1),
            to: SplitTo::After,
            checkbox: None,
            tag: Some(String::new()),
        };
        assert_eq!(run(&doc, &op).unwrap(), "- t :: d\n-  :: \n");
    }

    #[test]
    fn an_empty_top_level_item_made_text_leaves_an_empty_line() {
        let doc = parse("- a\n- \n");
        let off = at(doc.source(), "- \n");
        let i = doc
            .root()
            .descendants()
            .filter_map(Item::cast)
            .find(|i| i.range().start() == off)
            .expect("the empty item");
        let op = Operation::ConvertItemToText {
            target: NodeRef::of(&i),
        };
        assert_eq!(run(&doc, &op).unwrap(), "- a\n\n");
    }

    #[test]
    fn a_counter_sets_the_number_and_the_rest_follows() {
        let doc = parse("1. [@3] a\n2. b\n");
        let op = Operation::InsertItem {
            at: ItemDest::After(item(&doc, "b")),
            item: input("c"),
        };
        assert_eq!(run(&doc, &op).unwrap(), "3. [@3] a\n4. b\n5. c\n");
    }

    #[test]
    fn a_wider_number_moves_the_sub_items_and_the_text_under_it() {
        let mut src = String::new();
        for n in 1..=9 {
            let _ = writeln!(src, "{n}. x{n}");
        }
        src.push_str("   1. sub\n");
        let doc = parse(&src);
        let op = Operation::InsertItem {
            at: ItemDest::Before(item(&doc, "x1")),
            item: input("new"),
        };
        let out = run(&doc, &op).unwrap();
        assert!(out.ends_with("10. x9\n    1. sub\n"), "{out}");
    }

    #[test]
    fn only_lines_that_change_are_touched() {
        let doc = parse("- a\n- b\n- c\n");
        let set = crate::compile(
            &doc,
            &Operation::InsertItem {
                at: ItemDest::After(item(&doc, "b")),
                item: input("x"),
            },
        )
        .unwrap();
        assert_eq!(set.edits().len(), 1);
        assert_eq!(set.edits()[0].replacement, "- x\n");
    }

    #[test]
    fn an_indented_item_takes_its_text_lines_with_it() {
        let doc = parse("* H\n- a\n- b\n  more of b\n\n  b again\n- c\n");
        let op = Operation::IndentItem {
            target: item(&doc, "b\n"),
        };
        assert_eq!(
            run(&doc, &op).unwrap(),
            "* H\n- a\n  - b\n    more of b\n\n    b again\n- c\n"
        );
    }

    #[test]
    fn a_list_at_the_end_with_no_line_break() {
        let doc = parse("- a\n- b");
        let op = Operation::InsertItem {
            at: ItemDest::After(item(&doc, "b")),
            item: input("c"),
        };
        assert_eq!(run(&doc, &op).unwrap(), "- a\n- b\n- c");
        let op = Operation::ConvertItemToText {
            target: item(&doc, "b"),
        };
        assert_eq!(run(&doc, &op).unwrap(), "- a\nb");
    }

    #[test]
    fn an_empty_term_is_kept_through_another_write() {
        let doc = parse("- t :: d\n-  :: \n");
        let op = Operation::InsertItem {
            at: ItemDest::Before(item(&doc, "t ::")),
            item: input("x"),
        };
        assert_eq!(run(&doc, &op).unwrap(), "- x\n- t :: d\n-  :: \n");
    }

    #[test]
    fn a_star_brought_to_column_zero_becomes_a_hyphen() {
        let doc = parse("- a\n  * b\n");
        let op = Operation::OutdentItem {
            target: item(&doc, "b"),
        };
        assert_eq!(run(&doc, &op).unwrap(), "- a\n- b\n");
    }

    /// The text a case leaves in Emacs, from `items/emacs.json`.
    fn moved(src: &str, what: &str, to: fn(NodeRef) -> ItemDest, dest: &str) -> String {
        let doc = parse(src);
        let op = Operation::MoveItem {
            target: item(&doc, what),
            to: to(item(&doc, dest)),
        };
        run(&doc, &op).unwrap_or_else(|e| format!("error: {e}"))
    }

    #[test]
    fn an_item_swaps_with_its_sibling_and_takes_its_sub_items() {
        assert_eq!(moved("- a\n- b\n", "a", ItemDest::After, "b"), "- b\n- a\n");
        assert_eq!(
            moved("- a\n- b\n  - c\n", "b", ItemDest::Before, "a"),
            "- b\n  - c\n- a\n"
        );
        assert_eq!(
            moved("1. a\n2. b\n3. c\n", "a", ItemDest::After, "b"),
            "1. b\n2. a\n3. c\n"
        );
        // The lines between them stay where they are.
        assert_eq!(
            moved("- a\n\n- b\n", "b", ItemDest::Before, "a"),
            "- b\n\n- a\n"
        );
        assert_eq!(
            moved("- a\n  more\n- b\n", "a", ItemDest::After, "b"),
            "- b\n- a\n  more\n"
        );
    }

    #[test]
    fn an_item_moved_to_another_level_takes_its_bullet() {
        assert_eq!(
            moved("- a\n- b\n  - c\n- d\n", "d", ItemDest::FirstChild, "b"),
            "- a\n- b\n  - d\n  - c\n"
        );
        assert_eq!(
            moved("- a\n  1. x\n- b\n", "b", ItemDest::After, "x"),
            "- a\n  1. x\n  2. b\n"
        );
        assert_eq!(
            moved("- a\n  - b\n- c\n", "b", ItemDest::After, "a"),
            "- a\n- b\n- c\n"
        );
        assert_eq!(
            moved("1. a\n   - x\n     more\n2. b\n", "x", ItemDest::After, "b"),
            "1. a\n2. b\n3. x\n   more\n"
        );
        // A box stays.
        assert_eq!(
            moved("- [ ] a\n- b\n  - c\n", "a", ItemDest::After, "c"),
            "- b\n  - c\n  - [ ] a\n"
        );
    }

    #[test]
    fn an_item_never_moves_into_itself_or_another_list() {
        assert!(moved("- a\n  - b\n", "a", ItemDest::FirstChild, "b").starts_with("error"));
        assert!(moved("- a\n  - b\n", "a", ItemDest::After, "b").starts_with("error"));
        assert!(moved("- a\n\ntext\n\n- b\n", "a", ItemDest::Before, "b").starts_with("error"));
    }

    #[test]
    fn a_copy_keeps_its_sub_items_and_lines() {
        let cloned = |src: &str, what: &str, to: fn(NodeRef) -> ItemDest, dest: &str| {
            let doc = parse(src);
            let op = Operation::CloneItem {
                target: item(&doc, what),
                to: to(item(&doc, dest)),
            };
            run(&doc, &op).unwrap_or_else(|e| format!("error: {e}"))
        };
        assert_eq!(
            cloned("- a\n  - b\n- c\n", "a", ItemDest::After, "a"),
            "- a\n  - b\n- a\n  - b\n- c\n"
        );
        assert_eq!(
            cloned("1. a\n   more\n", "a", ItemDest::After, "a"),
            "1. a\n   more\n2. a\n   more\n"
        );
        assert_eq!(
            cloned("- a\n  1. x\n", "x", ItemDest::After, "a"),
            "- a\n  1. x\n- x\n"
        );
        assert_eq!(
            cloned(
                "- a\n  - b\n    #+begin_src sh\n    echo\n    #+end_src\n",
                "b",
                ItemDest::After,
                "b"
            ),
            "- a\n  - b\n    #+begin_src sh\n    echo\n    #+end_src\n  - b\n    #+begin_src sh\n    echo\n    #+end_src\n"
        );
    }

    #[test]
    fn a_removed_item_takes_its_sub_items_and_closes_up() {
        let deleted = |src: &str, what: &str| {
            let doc = parse(src);
            let op = Operation::DeleteItem {
                target: item(&doc, what),
            };
            run(&doc, &op).unwrap_or_else(|e| format!("error: {e}"))
        };
        assert_eq!(deleted("1. a\n2. b\n3. c\n", "b"), "1. a\n2. c\n");
        assert_eq!(deleted("- a\n\n- b\n\n- c\n", "b"), "- a\n\n- c\n");
        assert_eq!(deleted("- a\n\n- b\n\nText\n", "b"), "- a\n\nText\n");
        assert_eq!(deleted("- a\n  - b\n- c\n", "b"), "- a\n- c\n");
        assert_eq!(deleted("- a\n  - b\n- c\n", "a"), "- c\n");
        assert_eq!(deleted("Text\n\n- a\n\nMore\n", "a"), "Text\n\n\nMore\n");
    }

    fn emacs(case: &str) -> String {
        let json = include_str!("items/emacs.json");
        let key = format!("\"{case}\":\"");
        let start = json.find(&key).expect("case in emacs.json") + key.len();
        let mut out = String::new();
        let mut chars = json[start..].chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => match chars.next() {
                    Some('n') => out.push('\n'),
                    Some(c) => out.push(c),
                    None => break,
                },
                c => out.push(c),
            }
        }
        out
    }

    /// The case's text with `|` taken out, and where it was.
    fn point(text: &str) -> (Document, TextSize) {
        let at = text.find('|').expect("a point");
        (parse(&text.replace('|', "")), to_size(at))
    }

    fn item_at(doc: &Document, off: TextSize) -> NodeRef {
        let i = doc
            .root()
            .descendants()
            .filter_map(Item::cast)
            .filter(|i| i.range().contains(off))
            .last()
            .expect("an item at the point");
        NodeRef::of(&i)
    }

    type Case = fn(&Document, TextSize) -> Operation;

    fn to_the_end(d: &Document, p: TextSize) -> Operation {
        Operation::ConvertToItems {
            range: TextRange::new(p, d.root().text_range().end()),
            bullet: BulletStyle::Hyphen,
            checkbox: None,
        }
    }
    fn sibling(d: &Document, p: TextSize, next: bool) -> (NodeRef, NodeRef) {
        let i = Item::cast(item_at(d, p).resolve(d).expect("live")).expect("an item");
        let s = if next {
            i.next_sibling()
        } else {
            i.prev_sibling()
        }
        .expect("a sibling");
        (NodeRef::of(&i), NodeRef::of(&s))
    }
    fn move_down(d: &Document, p: TextSize) -> Operation {
        let (target, next) = sibling(d, p, true);
        Operation::MoveItem {
            target,
            to: ItemDest::After(next),
        }
    }
    fn move_up(d: &Document, p: TextSize) -> Operation {
        let (target, prev) = sibling(d, p, false);
        Operation::MoveItem {
            target,
            to: ItemDest::Before(prev),
        }
    }

    /// Each operation writes what Org's own command writes there, as
    /// `parity/lists/regen.sh` recorded it from the pinned Org.
    #[test]
    #[allow(clippy::too_many_lines)] // one row per case recorded from Org
    fn org_writes_the_same() {
        let cases: &[(&str, &str, Case)] = &[
            ("insert-after", "1. a|\n2. b\n", |d, p| {
                Operation::InsertItem {
                    at: ItemDest::After(item_at(d, p)),
                    item: ItemInput::default(),
                }
            }),
            ("split", "- ab|cd\n- e\n", |d, p| Operation::SplitItem {
                target: item_at(d, p),
                at: p,
                to: SplitTo::After,
                checkbox: None,
                tag: None,
            }),
            ("split-box", "- [X] a|\n", |d, p| Operation::SplitItem {
                target: item_at(d, p),
                at: p,
                to: SplitTo::After,
                checkbox: None,
                tag: None,
            }),
            ("split-term", "- t :: d|\n", |d, p| Operation::SplitItem {
                target: item_at(d, p),
                at: p,
                to: SplitTo::After,
                checkbox: None,
                tag: Some(String::new()),
            }),
            ("insert-before", "- |a\n- b\n", |d, p| {
                Operation::InsertItem {
                    at: ItemDest::Before(item_at(d, p)),
                    item: ItemInput::default(),
                }
            }),
            ("counter", "1. [@3] a\n2. b|\n", |d, p| {
                Operation::InsertItem {
                    at: ItemDest::After(item_at(d, p)),
                    item: ItemInput::default(),
                }
            }),
            (
                "wide",
                "1. |x1\n2. x2\n3. x3\n4. x4\n5. x5\n6. x6\n7. x7\n8. x8\n9. x9\n   1. sub\n",
                |d, p| Operation::InsertItem {
                    at: ItemDest::Before(item_at(d, p)),
                    item: ItemInput::default(),
                },
            ),
            ("indent", "1. a\n2. |b\n   1. c\n3. d\n", |d, p| {
                Operation::IndentItem {
                    target: item_at(d, p),
                }
            }),
            (
                "indent-lines",
                "- a\n- |b\n  more of b\n\n  b again\n- c\n",
                |d, p| Operation::IndentItem {
                    target: item_at(d, p),
                },
            ),
            ("outdent", "- a\n  - b\n  - |c\n  - d\n- e\n", |d, p| {
                Operation::OutdentItem {
                    target: item_at(d, p),
                }
            }),
            ("outdent-star", "- a\n  * |b\n", |d, p| {
                Operation::OutdentItem {
                    target: item_at(d, p),
                }
            }),
            ("bullet", "- |a\n- b\n  - c\n", |d, p| {
                let i = d
                    .root()
                    .descendants()
                    .filter_map(Item::cast)
                    .find(|i| i.range().contains(p))
                    .expect("an item");
                Operation::SetListBullet {
                    target: NodeRef::of(&i.list()),
                    bullet: BulletStyle::Number(BulletTerminator::Parenthesis),
                }
            }),
            ("spaces", "-  a\n- |b\n", |d, p| Operation::InsertItem {
                at: ItemDest::Before(item_at(d, p)),
                item: ItemInput::default(),
            }),
            ("move-down", "- |a\n- b\n", move_down),
            ("move-up-sub", "- a\n- |b\n  - c\n", move_up),
            ("move-numbered", "1. |a\n2. b\n3. c\n", move_down),
            ("move-blank", "- a\n\n- |b\n", move_up),
            ("move-lines", "- |a\n  more\n- b\n", move_down),
            ("move-nested", "- a\n  - b\n  - |c\n- d\n", move_up),
            ("move-counter", "1. [@3] |a\n2. b\n", move_down),
            ("toggle-region", "|a\n\nb\nc\n", to_the_end),
            ("toggle-region-list", "- x\n|a\nb\n", to_the_end),
        ];
        for (case, text, op) in cases {
            let (doc, p) = point(text);
            let got = run(&doc, &op(&doc, p)).unwrap_or_else(|e| format!("error: {e}"));
            assert_eq!(got, emacs(case), "case {case}");
        }
    }

    /// Every operation on every item of awkward lists either writes lists
    /// that read back or refuses; none panics.
    #[test]
    fn every_operation_on_every_item_reads_back_or_refuses() {
        let corpus = [
            "- a\n- b\n",
            "1. a\n\n2. b\n\n\n3. c\n",
            "-\ta\n  -  b\n\t- c\n- d",
            "- a\n  #+begin_src sh\n  echo\n  #+end_src\n  - b\n- c\n",
            "* H\n  - a [1/2]\n    - [X] b\n    - [ ] c\n  text\n",
            "- t :: d\n  more\n-  :: \n- [-] u :: e\n",
            "1) [@5] a\n2) b\n   + c\n     * d\n",
            "- é ü\n  - 日本\n- ß\n",
            "- a\n  b\n\n  c\n  - d\n  e\n- f\n",
            "text\n- a\nmore\n- b\n",
        ];
        for src in corpus {
            let doc = parse(src);
            let items: Vec<Item> = doc.root().descendants().filter_map(Item::cast).collect();
            for i in &items {
                let r = NodeRef::of(i);
                let text_at = i.range().start() + to_size(i.bullet().text().len() + 1);
                let mut ops = vec![
                    Operation::InsertItem {
                        at: ItemDest::Before(r),
                        item: input("n"),
                    },
                    Operation::InsertItem {
                        at: ItemDest::After(r),
                        item: input("n\nm"),
                    },
                    Operation::InsertItem {
                        at: ItemDest::FirstChild(r),
                        item: ItemInput {
                            checkbox: Some(CheckboxState::Unchecked),
                            tag: Some(String::new()),
                            text: String::new(),
                        },
                    },
                    Operation::JoinItems { target: r },
                    Operation::IndentItem { target: r },
                    Operation::OutdentItem { target: r },
                    Operation::ConvertItemToText { target: r },
                    Operation::DeleteItem { target: r },
                    Operation::SetListBullet {
                        target: NodeRef::of(&i.list()),
                        bullet: BulletStyle::Number(BulletTerminator::Period),
                    },
                ];
                for other in &items {
                    let o = NodeRef::of(other);
                    for to in [
                        ItemDest::Before(o),
                        ItemDest::After(o),
                        ItemDest::FirstChild(o),
                    ] {
                        ops.push(Operation::MoveItem { target: r, to });
                        ops.push(Operation::CloneItem { target: r, to });
                    }
                }
                for to in [SplitTo::After, SplitTo::FirstChild] {
                    ops.push(Operation::SplitItem {
                        target: r,
                        at: text_at,
                        to,
                        checkbox: None,
                        tag: None,
                    });
                }
                for op in ops {
                    if let Ok(set) = crate::compile(&doc, &op) {
                        let next = doc.apply(&set);
                        assert_eq!(
                            next.headings().count(),
                            doc.headings().count(),
                            "{op:?} on {src:?}"
                        );
                    }
                }
            }
            // Each line made an item.
            let mut at = 0;
            for line in src.split_inclusive('\n') {
                let range = TextRange::at(to_size(at), to_size(line.len()));
                let _ = crate::compile(
                    &doc,
                    &Operation::ConvertToItems {
                        range,
                        bullet: BulletStyle::Hyphen,
                        checkbox: None,
                    },
                );
                at += line.len();
            }
        }
    }
}
