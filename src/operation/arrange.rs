//! Elements written at a blank line, removed, moved and copied, and a
//! paragraph made a headline.
//!
//! Every change is checked by a trial parse: what was written or moved must
//! read back as the same elements, in the container it was meant for, and
//! no other element may change its text or kind (two paragraphs joined, two
//! lists made one, a paragraph taken in by a footnote definition or named by
//! a keyword line before it).

use std::collections::HashMap;

use super::element::{content_end, element_run, holds_literal, reads_as, render};
use super::locate::resolve_outline;
use super::structure::render_heading_input;
use super::{ElementInput, HeadingInput, empty_edit_set};
use crate::ast::{AstNode, Element, ElementView, HasElements, Headline, Paragraph};
use crate::edit::{Bias, Edit, EditSet};
use crate::{Document, NodeRef, OperationError, OrgSyntaxKind, SyntaxNode, TextRange, TextSize};

/// Where a run of elements is written by [`Operation::MoveElement`] and
/// [`Operation::CloneElement`].
///
/// [`Operation::MoveElement`]: super::Operation::MoveElement
/// [`Operation::CloneElement`]: super::Operation::CloneElement
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ElementDest {
    /// Before an element, ahead of its affiliated keywords, in its
    /// container.
    Before(NodeRef),
    /// After an element, in its container: before the blank lines the
    /// element owns, which then follow the run.
    After(NodeRef),
    /// As the last element of a container: an outline's own section (after
    /// its planning line and property drawer, before its first child), a
    /// drawer, or a center, quote, special or dynamic block.
    LastIn(NodeRef),
    /// As the last element of the zeroth section, before the first outline.
    LastInZerothSection,
}

/// What writing an element at a blank line does to what holds that line,
/// answered by [`Document::insertion`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Insertion {
    /// The element sits inside the container that holds the line (a
    /// section, an item, a drawer, a greater block, a footnote definition,
    /// an inline task, or the document before its first outline as
    /// `DOCUMENT`).
    Inside(OrgSyntaxKind),
    /// The element ends the containers listed, innermost first, and sits in
    /// the one around them: a table at the start of a line inside a list
    /// item ends the item and its list.
    Ends(Vec<OrgSyntaxKind>),
}

impl Document {
    /// What writing `element` on the blank line starting at `at` would do,
    /// by the same trial [`Operation::InsertElement`] runs.
    ///
    /// # Errors
    ///
    /// As [`Operation::InsertElement`].
    ///
    /// [`Operation::InsertElement`]: super::Operation::InsertElement
    pub fn insertion(
        &self,
        at: TextSize,
        element: &ElementInput,
    ) -> Result<Insertion, OperationError> {
        insert_trial(self, at, element).map(|(_, insertion)| insertion)
    }
}

// ---------------------------------------------------------------------------
// Insert
// ---------------------------------------------------------------------------

pub(super) fn compile_insert_element(
    doc: &Document,
    at: TextSize,
    element: &ElementInput,
) -> Result<EditSet, OperationError> {
    insert_trial(doc, at, element).map(|(set, _)| set)
}

/// The blank line starting at `at`, its line break included.
fn blank_line(doc: &Document, at: TextSize) -> Result<TextRange, OperationError> {
    let src = doc.source();
    let start = usize::from(at);
    if start > src.len() || (start > 0 && src.as_bytes()[start - 1] != b'\n') {
        return Err(OperationError::InvalidOffset);
    }
    let end = src[start..].find('\n').map_or(src.len(), |i| start + i + 1);
    if !src[start..end].trim().is_empty() {
        return Err(OperationError::InvalidOffset);
    }
    Ok(TextRange::new(at, TextSize::from(end as u32)))
}

/// The innermost container holding the line at `at`, outermost last; the
/// document's root ends the list.
fn containers_at(doc: &Document, line: TextRange) -> Vec<SyntaxNode> {
    let probe = TextRange::empty(line.start());
    let mut node = doc.root().clone();
    let mut chain = vec![node.clone()];
    'down: loop {
        for child in node.children() {
            let r = child.text_range();
            let inside = r.start() <= probe.start() && probe.start() < r.end()
                || (r.end() == probe.start() && r.end() == TextSize::of(doc.source()));
            if inside {
                node = child;
                if crate::ast::Container::can_cast(node.kind())
                    || node.kind() == OrgSyntaxKind::PLAIN_LIST
                {
                    chain.push(node.clone());
                }
                continue 'down;
            }
        }
        break;
    }
    chain.reverse();
    chain
}

/// Whether anything on the way down to `at` reads its body as text or as
/// something other than elements: an opaque block, a LaTeX environment, a
/// property drawer, a headline's planning line.
fn literal_at(doc: &Document, at: TextSize) -> Option<(OrgSyntaxKind, OrgSyntaxKind)> {
    let mut node = doc.root().clone();
    let mut parent = node.kind();
    'down: loop {
        for child in node.children() {
            let r = child.text_range();
            if r.start() < at && at < r.end() {
                let kind = child.kind();
                if holds_literal(kind)
                    || matches!(
                        kind,
                        OrgSyntaxKind::PROPERTY_DRAWER
                            | OrgSyntaxKind::PLANNING
                            | OrgSyntaxKind::TABLE
                            | OrgSyntaxKind::FIXED_WIDTH
                    )
                {
                    return Some((kind, parent));
                }
                parent = kind;
                node = child;
                continue 'down;
            }
        }
        return None;
    }
}

fn insert_trial(
    doc: &Document,
    at: TextSize,
    element: &ElementInput,
) -> Result<(EditSet, Insertion), OperationError> {
    let line = blank_line(doc, at)?;
    let indent = {
        let text = doc.slice(line);
        &text[..text.len() - text.trim_start_matches([' ', '\t']).len()]
    };
    let text = render(element, indent)?;
    let kind = element_kind(&text, doc);
    if let Some((_, scope)) = literal_at(doc, at) {
        return Err(OperationError::NotAllowedHere { kind, scope });
    }
    let held = containers_at(doc, line);
    let refused = OperationError::NotAllowedHere {
        kind,
        scope: held
            .first()
            .map_or(OrgSyntaxKind::DOCUMENT, SyntaxNode::kind),
    };
    let ends_eof =
        usize::from(line.end()) == doc.source().len() && !doc.slice(line).ends_with('\n');
    let before = leaves(doc);
    let added = leaves(&crate::parse_with(&text, doc.config()));
    for (lead, trail) in [("", ""), ("\n", ""), ("", "\n"), ("\n", "\n")] {
        // A last line with no line break keeps none after the element.
        let text = if ends_eof {
            text.trim_end_matches('\n')
        } else {
            text.as_str()
        };
        let replacement = format!("{lead}{text}{trail}");
        let Ok(set) = EditSet::single(doc.source(), line, replacement) else {
            continue;
        };
        let next = doc.apply(&set);
        let start = line.start() + TextSize::of(lead);
        let Some(new) = next
            .root()
            .descendants()
            .filter_map(Element::cast)
            .find(|e| e.full_range().start() == start && e.syntax().kind() == kind)
        else {
            continue;
        };
        if !reads_as(&next, new.syntax(), element) {
            continue;
        }
        let mut want = before.clone();
        for (k, n) in &added {
            *want.entry(k.clone()).or_default() += n;
        }
        if leaves(&next) != want {
            continue;
        }
        let Some((container, ended)) = placed(&next, &set, &held, &new) else {
            continue;
        };
        let insertion = if ended.is_empty() {
            if greater_counts(&next) != add_counts(greater_counts(doc), text, doc) {
                continue;
            }
            Insertion::Inside(container)
        } else {
            Insertion::Ends(ended)
        };
        return Ok((set, insertion));
    }
    Err(refused)
}

/// The container the new element sits in, and the containers that held its
/// line and no longer hold it, innermost first; `None` when it sits in none
/// of those that held the line.
fn placed(
    next: &Document,
    set: &EditSet,
    held: &[SyntaxNode],
    new: &Element,
) -> Option<(OrgSyntaxKind, Vec<OrgSyntaxKind>)> {
    let holder =
        new.syntax().ancestors().skip(1).find(|n| {
            crate::ast::Container::can_cast(n.kind()) || n.kind() == OrgSyntaxKind::DOCUMENT
        });
    let parent = holder
        .as_ref()
        .map_or(OrgSyntaxKind::DOCUMENT, SyntaxNode::kind);
    let parent_start = holder.map(|n| n.text_range().start());
    let mapped = |n: &SyntaxNode| set.map_offset(n.text_range().start(), Bias::Left);
    // A line a container owns at its end may hold an element one level in,
    // as an indented line after an item's text is the item's.
    if let Some(innermost) = held.first() {
        let start = mapped(innermost);
        let around = next
            .root()
            .descendants()
            .find(|n| n.kind() == innermost.kind() && n.text_range().start() == start);
        if parent != innermost.kind()
            && around.is_some_and(|h| new.syntax().ancestors().any(|a| a == h))
        {
            return Some((parent, Vec::new()));
        }
    }
    let mut ended = Vec::new();
    for c in held {
        if c.kind() == parent && Some(mapped(c)) == parent_start {
            return Some((parent, ended));
        }
        ended.push(c.kind());
    }
    None
}

/// The kind of the one element `text` holds, read on its own.
fn element_kind(text: &str, doc: &Document) -> OrgSyntaxKind {
    let parsed = crate::parse_with(text, doc.config());
    parsed
        .root()
        .descendants()
        .find_map(Element::cast)
        .map_or(OrgSyntaxKind::PARAGRAPH, |e| e.syntax().kind())
}

fn add_counts(
    mut counts: HashMap<OrgSyntaxKind, usize>,
    text: &str,
    doc: &Document,
) -> HashMap<OrgSyntaxKind, usize> {
    for (k, n) in greater_counts(&crate::parse_with(text, doc.config())) {
        *counts.entry(k).or_default() += n;
    }
    counts
}

/// Every element that holds no other element, by its kind and its text
/// without the blank lines it owns: what a change must leave as it was.
fn leaves(doc: &Document) -> HashMap<(OrgSyntaxKind, String), usize> {
    let mut out = HashMap::new();
    for e in doc.root().descendants().filter_map(Element::cast) {
        if e.is_greater() {
            continue;
        }
        let range = TextRange::new(e.syntax().text_range().start(), content_end(doc, &e));
        let text = doc.slice(range).trim_end().to_owned();
        *out.entry((e.syntax().kind(), text)).or_default() += 1;
    }
    out
}

/// How many elements of each kind hold other elements, outlines included.
fn greater_counts(doc: &Document) -> HashMap<OrgSyntaxKind, usize> {
    let mut out = HashMap::new();
    for n in doc.root().descendants() {
        let counted = n.kind() == OrgSyntaxKind::OUTLINE
            || Element::cast(n.clone()).is_some_and(|e| e.is_greater())
            || n.kind() == OrgSyntaxKind::AFFILIATED_KEYWORDS;
        if counted {
            *out.entry(n.kind()).or_default() += 1;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Delete
// ---------------------------------------------------------------------------

pub(super) fn compile_delete_element(
    doc: &Document,
    range: TextRange,
) -> Result<EditSet, OperationError> {
    let (first, last) = element_run(doc, range)?;
    let start = first.full_range().start();
    let full_end = last.full_range().end();
    let kept_blanks = content_end(doc, &last);
    let before = leaves(doc);
    let gone = run_leaves(doc, &first, &last);
    // The run and the blank lines it owns go; when that would join what is
    // left around it, its blank lines stay.
    for end in [full_end, kept_blanks] {
        let set = EditSet::single(doc.source(), TextRange::new(start, end), "")?;
        let next = doc.apply(&set);
        let mut want = before.clone();
        subtract(&mut want, &gone);
        if leaves(&next) == want
            && greater_counts(&next) == sub_counts(greater_counts(doc), doc, &first, &last)
        {
            return Ok(set);
        }
    }
    Err(OperationError::NotAllowedHere {
        kind: first.syntax().kind(),
        scope: parent_kind(first.syntax()),
    })
}

fn run_leaves(
    doc: &Document,
    first: &Element,
    last: &Element,
) -> HashMap<(OrgSyntaxKind, String), usize> {
    let range = TextRange::new(first.full_range().start(), last.full_range().end());
    let mut out = HashMap::new();
    for e in doc.root().descendants().filter_map(Element::cast) {
        if e.is_greater() || !range.contains_range(e.syntax().text_range()) {
            continue;
        }
        let r = TextRange::new(e.syntax().text_range().start(), content_end(doc, &e));
        *out.entry((e.syntax().kind(), doc.slice(r).trim_end().to_owned()))
            .or_default() += 1;
    }
    out
}

fn subtract(
    from: &mut HashMap<(OrgSyntaxKind, String), usize>,
    what: &HashMap<(OrgSyntaxKind, String), usize>,
) {
    for (k, n) in what {
        if let Some(v) = from.get_mut(k) {
            *v = v.saturating_sub(*n);
            if *v == 0 {
                from.remove(k);
            }
        }
    }
}

fn sub_counts(
    mut counts: HashMap<OrgSyntaxKind, usize>,
    doc: &Document,
    first: &Element,
    last: &Element,
) -> HashMap<OrgSyntaxKind, usize> {
    let range = TextRange::new(first.full_range().start(), last.full_range().end());
    for n in doc.root().descendants() {
        if !range.contains_range(n.text_range()) {
            continue;
        }
        let counted = n.kind() == OrgSyntaxKind::OUTLINE
            || Element::cast(n.clone()).is_some_and(|e| e.is_greater())
            || n.kind() == OrgSyntaxKind::AFFILIATED_KEYWORDS;
        if counted && let Some(v) = counts.get_mut(&n.kind()) {
            *v -= 1;
            if *v == 0 {
                counts.remove(&n.kind());
            }
        }
    }
    counts
}

fn parent_kind(node: &SyntaxNode) -> OrgSyntaxKind {
    node.parent().map_or(OrgSyntaxKind::DOCUMENT, |p| p.kind())
}

// ---------------------------------------------------------------------------
// Move and clone
// ---------------------------------------------------------------------------

/// Where a destination writes: the offset, whether the run goes before the
/// element there (`true`) or after one, and the container it joins.
struct Spot {
    at: TextSize,
    before: bool,
    container: SyntaxNode,
}

fn resolve_dest(doc: &Document, to: ElementDest) -> Result<Spot, OperationError> {
    let element = |r: NodeRef| -> Result<Element, OperationError> {
        let node = r.resolve(doc).ok_or(OperationError::StaleTarget)?;
        let node = if node.kind() == OrgSyntaxKind::AFFILIATED_KEYWORDS {
            node.next_sibling().ok_or(OperationError::StaleTarget)?
        } else {
            node
        };
        let kind = node.kind();
        Element::cast(node).ok_or(OperationError::WrongKind {
            expected: &[],
            actual: kind,
        })
    };
    let holder = |e: &Element| e.syntax().parent().unwrap_or_else(|| doc.root().clone());
    match to {
        ElementDest::Before(r) => {
            let e = element(r)?;
            Ok(Spot {
                at: e.full_range().start(),
                before: true,
                container: holder(&e),
            })
        }
        ElementDest::After(r) => {
            let e = element(r)?;
            Ok(Spot {
                at: content_end(doc, &e),
                before: false,
                container: holder(&e),
            })
        }
        ElementDest::LastIn(r) => {
            let node = r.resolve(doc).ok_or(OperationError::StaleTarget)?;
            if matches!(node.kind(), OrgSyntaxKind::OUTLINE | OrgSyntaxKind::HEADING) {
                let outline = resolve_outline(doc, r)?;
                return match outline.section().and_then(|s| s.last_element()) {
                    Some(last) => Ok(Spot {
                        at: content_end(doc, &last),
                        before: false,
                        container: holder(&last),
                    }),
                    None => Ok(Spot {
                        at: outline.first_child_insert_point().offset(),
                        before: true,
                        container: outline.syntax().clone(),
                    }),
                };
            }
            let container =
                crate::ast::Container::cast(node.clone()).ok_or(OperationError::WrongKind {
                    expected: &[],
                    actual: node.kind(),
                })?;
            match container.last_element() {
                Some(last) => Ok(Spot {
                    at: content_end(doc, &last),
                    before: false,
                    container: node,
                }),
                None => Ok(Spot {
                    at: container.first_element_insert_point().offset(),
                    before: true,
                    container: node,
                }),
            }
        }
        ElementDest::LastInZerothSection => {
            let zeroth = doc
                .root()
                .children()
                .find(|n| n.kind() == OrgSyntaxKind::SECTION);
            let last = zeroth
                .as_ref()
                .and_then(|s| crate::ast::Section::cast(s.clone()))
                .and_then(|s| s.last_element());
            match last {
                Some(last) => Ok(Spot {
                    at: content_end(doc, &last),
                    before: false,
                    container: holder(&last),
                }),
                None => Ok(Spot {
                    at: doc
                        .root()
                        .children()
                        .find(|n| n.kind() == OrgSyntaxKind::OUTLINE)
                        .map_or_else(|| TextSize::of(doc.source()), |n| n.text_range().start()),
                    before: true,
                    container: doc.root().clone(),
                }),
            }
        }
    }
}

pub(super) fn compile_move_element(
    doc: &Document,
    range: TextRange,
    to: ElementDest,
) -> Result<EditSet, OperationError> {
    splice(doc, range, to, true)
}

pub(super) fn compile_clone_element(
    doc: &Document,
    range: TextRange,
    to: ElementDest,
) -> Result<EditSet, OperationError> {
    splice(doc, range, to, false)
}

fn splice(
    doc: &Document,
    range: TextRange,
    to: ElementDest,
    moving: bool,
) -> Result<EditSet, OperationError> {
    let (first, last) = element_run(doc, range)?;
    let spot = resolve_dest(doc, to)?;
    let start = first.full_range().start();
    let end = content_end(doc, &last);
    let full_end = last.full_range().end();
    let run = TextRange::new(start, full_end);
    let inside_run = (start < spot.at && spot.at < end)
        || spot
            .container
            .ancestors()
            .any(|a| run.contains_range(a.text_range()));
    if moving && inside_run {
        return Err(OperationError::WouldContainSelf);
    }
    if moving && (spot.at == start || spot.at == end) {
        return Ok(empty_edit_set(doc.source()));
    }
    let payload = doc.slice(TextRange::new(start, end)).to_owned();
    let prev = first.prev_element();
    let (want_leaves, want_counts) = if moving {
        (leaves(doc), greater_counts(doc))
    } else {
        let mut l = leaves(doc);
        for (k, n) in run_leaves(doc, &first, &last) {
            *l.entry(k).or_default() += n;
        }
        (l, add_counts(greater_counts(doc), &payload, doc))
    };
    let needs_break =
        spot.at > TextSize::from(0) && doc.source().as_bytes()[usize::from(spot.at) - 1] != b'\n';
    let line_break = if needs_break { "\n" } else { "" };
    for removal in removals(doc, &spot, prev.as_ref(), run, end, moving) {
        for gap in gaps(doc, &spot, prev.as_ref(), run, end) {
            let written = if spot.before {
                format!("{line_break}{payload}{gap}")
            } else {
                format!("{line_break}{gap}{payload}")
            };
            let mut edits = vec![Edit {
                range: TextRange::empty(spot.at),
                replacement: written,
            }];
            if let Some(removal) = removal {
                edits.push(Edit {
                    range: removal,
                    replacement: String::new(),
                });
            }
            edits.sort_by_key(|e| (e.range.start(), !e.range.is_empty()));
            let Ok(set) = EditSet::new(doc.source(), edits) else {
                continue;
            };
            let next = doc.apply(&set);
            if leaves(&next) != want_leaves || greater_counts(&next) != want_counts {
                continue;
            }
            // The run is in the container it was sent to.
            let lead = TextSize::of(line_break)
                + if spot.before {
                    TextSize::from(0)
                } else {
                    TextSize::of(gap.as_str())
                };
            if landed(&next, &set, &spot, lead, first.syntax().kind()) {
                return Ok(set);
            }
        }
    }
    Err(OperationError::NotAllowedHere {
        kind: first.syntax().kind(),
        scope: spot.container.kind(),
    })
}

/// The blank lines tried between the run and what it is written beside:
/// those it had on that side (before it when it goes before an element and
/// has one before it, else its own), then the fewest that keep it apart.
fn gaps(
    doc: &Document,
    spot: &Spot,
    prev: Option<&Element>,
    run: TextRange,
    end: TextSize,
) -> Vec<String> {
    let own_blanks = doc.slice(TextRange::new(end, run.end()));
    let own = match prev {
        Some(p) if spot.before => doc.slice(TextRange::new(content_end(doc, p), run.start())),
        _ => own_blanks,
    };
    let mut out = vec![own.to_owned()];
    for extra in ["", "\n", "\n\n"] {
        if !out.iter().any(|x| x == extra) {
            out.push(extra.to_owned());
        }
    }
    out
}

/// What goes at the source, tried in order: moving up past what is before
/// it, the run with the blank lines before it (they stay between it and
/// what it passes, as Org drags an element); else the run with the blank
/// lines it owns; else the run alone, its blank lines kept apart.
fn removals(
    doc: &Document,
    spot: &Spot,
    prev: Option<&Element>,
    run: TextRange,
    end: TextSize,
    moving: bool,
) -> Vec<Option<TextRange>> {
    if !moving {
        return vec![None];
    }
    let mut out = Vec::new();
    if let Some(p) = prev.filter(|_| spot.before && spot.at < run.start()) {
        out.push(Some(TextRange::new(content_end(doc, p), end)));
    }
    out.push(Some(run));
    out.push(Some(TextRange::new(run.start(), end)));
    out
}

/// Whether an element of `kind` starts where the run was written, in the
/// container the destination named.
fn landed(
    next: &Document,
    set: &EditSet,
    spot: &Spot,
    lead: TextSize,
    kind: OrgSyntaxKind,
) -> bool {
    let expected = set.map_offset(spot.at, Bias::Left) + lead;
    let container = set.map_offset(spot.container.text_range().start(), Bias::Left);
    let scope = spot.container.kind();
    let found = next
        .root()
        .descendants()
        .filter_map(Element::cast)
        .find(|e| e.full_range().start() == expected && e.syntax().kind() == kind);
    found.is_some_and(|e| {
        let parent = e.syntax().parent().unwrap_or_else(|| next.root().clone());
        let at_container = |n: &SyntaxNode| n.text_range().start() == container;
        (parent.kind() == scope && at_container(&parent))
            || (scope == OrgSyntaxKind::OUTLINE
                && parent.kind() == OrgSyntaxKind::SECTION
                && parent.parent().is_some_and(|o| at_container(&o)))
            || (scope == OrgSyntaxKind::DOCUMENT
                && parent.kind() == OrgSyntaxKind::SECTION
                && parent
                    .parent()
                    .is_some_and(|d| d.kind() == OrgSyntaxKind::DOCUMENT))
    })
}

// ---------------------------------------------------------------------------
// A paragraph made a headline
// ---------------------------------------------------------------------------

pub(super) fn compile_convert_to_heading(
    doc: &Document,
    target: NodeRef,
    level: usize,
) -> Result<EditSet, OperationError> {
    let node = target.resolve(doc).ok_or(OperationError::StaleTarget)?;
    let paragraph = Paragraph::cast(node.clone()).ok_or(OperationError::WrongKind {
        expected: &[OrgSyntaxKind::PARAGRAPH],
        actual: node.kind(),
    })?;
    let scope = parent_kind(paragraph.syntax());
    if scope != OrgSyntaxKind::SECTION {
        return Err(OperationError::NotAllowedHere {
            kind: OrgSyntaxKind::HEADING,
            scope,
        });
    }
    if Element::Paragraph(paragraph.clone()).affiliated().is_some() {
        return Err(OperationError::NotAllowedHere {
            kind: OrgSyntaxKind::HEADING,
            scope: OrgSyntaxKind::AFFILIATED_KEYWORDS,
        });
    }
    let start = paragraph.syntax().text_range().start();
    let text = doc.slice(paragraph.syntax().text_range());
    let first_end = text.find('\n').map_or(text.len(), |i| i + 1);
    let title = text[..first_end].trim().to_owned();
    let line = render_heading_input(
        doc,
        &HeadingInput {
            level,
            title: title.clone(),
            todo: None,
            priority: None,
            commented: false,
            tags: Vec::new(),
        },
    )?;
    let line_written = line.clone();
    let set = EditSet::single(
        doc.source(),
        TextRange::at(start, TextSize::from(first_end as u32)),
        line,
    )?;
    let next = doc.apply(&set);
    let ok = next
        .headings()
        .find(|h| h.syntax().text_range().start() == start)
        .is_some_and(|h| h.level() == level && next.slice(h.star_line_range()) == line_written);
    if !ok {
        return Err(OperationError::NotAllowedHere {
            kind: OrgSyntaxKind::HEADING,
            scope,
        });
    }
    Ok(set)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operation::Operation;
    use crate::parse;

    fn at(src: &str, needle: &str) -> TextSize {
        TextSize::try_from(src.find(needle).expect("needle in source")).expect("small")
    }

    /// The run of whole elements from `from` to the end of `to`'s element.
    fn run(doc: &Document, from: &str, to: &str) -> TextRange {
        let src = doc.source();
        let start = at(src, from);
        let last = doc
            .root()
            .descendants()
            .filter_map(Element::cast)
            .filter(|e| e.syntax().text_range().contains(at(src, to)))
            .last()
            .expect("an element");
        let first = doc
            .root()
            .descendants()
            .filter_map(Element::cast)
            .find(|e| e.full_range().start() == start)
            .expect("an element at from");
        let _ = first;
        TextRange::new(start, last.full_range().end())
    }

    fn el(doc: &Document, needle: &str) -> NodeRef {
        let off = at(doc.source(), needle);
        let e = doc
            .root()
            .descendants()
            .filter_map(Element::cast)
            .filter(|e| e.syntax().text_range().contains(off))
            .last()
            .expect("an element");
        NodeRef::of(&e)
    }

    fn apply(doc: &Document, op: &Operation) -> Result<String, OperationError> {
        crate::compile(doc, op).map(|set| doc.apply(&set).source().to_owned())
    }

    #[test]
    fn a_paragraph_moves_past_its_neighbour_and_the_blank_lines_stay() {
        let doc = parse("Alpha\n\nBeta\n\n\nGamma\n");
        let up = Operation::MoveElement {
            range: run(&doc, "Beta", "Beta"),
            to: ElementDest::Before(el(&doc, "Alpha")),
        };
        assert_eq!(
            apply(&doc, &up).as_deref(),
            Ok("Beta\n\nAlpha\n\n\nGamma\n")
        );
        let down = Operation::MoveElement {
            range: run(&doc, "Beta", "Beta"),
            to: ElementDest::After(el(&doc, "Gamma")),
        };
        assert_eq!(
            apply(&doc, &down).as_deref(),
            Ok("Alpha\n\nGamma\n\n\nBeta\n")
        );
    }

    #[test]
    fn a_block_moves_with_its_affiliated_keywords_and_a_run_with_its_result() {
        let src = "Intro.\n\n#+NAME: q\n#+begin_src sh\necho 1\n#+end_src\n\n#+RESULTS: q\n: 1\n\nAfter.\n";
        let doc = parse(src);
        let op = Operation::MoveElement {
            range: run(&doc, "#+NAME", ": 1"),
            to: ElementDest::Before(el(&doc, "Intro")),
        };
        assert_eq!(
            apply(&doc, &op).as_deref(),
            Ok(
                "#+NAME: q\n#+begin_src sh\necho 1\n#+end_src\n\n#+RESULTS: q\n: 1\n\nIntro.\n\nAfter.\n"
            )
        );
    }

    #[test]
    fn a_move_that_would_join_two_lists_keeps_them_apart() {
        let doc = parse("- a\n\nP\n\n- b\n\nQ\n");
        let op = Operation::MoveElement {
            range: run(&doc, "P", "P"),
            to: ElementDest::After(el(&doc, "Q")),
        };
        let out = apply(&doc, &op).expect("moves");
        let next = parse(&out);
        assert_eq!(
            next.root()
                .descendants()
                .filter(|n| n.kind() == OrgSyntaxKind::PLAIN_LIST)
                .count(),
            2,
            "{out:?}"
        );
        assert!(out.ends_with("Q\n\nP\n"), "{out:?}");
    }

    #[test]
    fn a_paragraph_after_a_footnote_definition_is_refused_or_kept_apart() {
        let doc = parse("P\n\n[fn:1] Note.\n");
        let op = Operation::MoveElement {
            range: run(&doc, "P", "P"),
            to: ElementDest::LastInZerothSection,
        };
        let out = apply(&doc, &op).expect("kept apart by blank lines");
        let next = parse(&out);
        let def = next
            .root()
            .descendants()
            .find(|n| n.kind() == OrgSyntaxKind::FOOTNOTE_DEFINITION)
            .expect("a definition");
        assert!(!next.slice(def.text_range()).contains('P'), "{out:?}");
    }

    #[test]
    fn last_in_a_heading_lands_before_its_first_child() {
        let doc = parse("Top.\n\n* H\nSCHEDULED: <2026-12-07 Mon>\nOwn.\n** C\nChild.\n");
        let op = Operation::MoveElement {
            range: run(&doc, "Top", "Top"),
            to: ElementDest::LastIn(NodeRef::at(at(doc.source(), "* H"), OrgSyntaxKind::HEADING)),
        };
        assert_eq!(
            apply(&doc, &op).as_deref(),
            Ok("* H\nSCHEDULED: <2026-12-07 Mon>\nOwn.\n\nTop.\n** C\nChild.\n")
        );
        // A heading with no text of its own: after its planning line.
        let doc = parse("Top.\n\n* H\nSCHEDULED: <2026-12-07 Mon>\n** C\n");
        let op = Operation::MoveElement {
            range: run(&doc, "Top", "Top"),
            to: ElementDest::LastIn(NodeRef::at(at(doc.source(), "* H"), OrgSyntaxKind::HEADING)),
        };
        assert_eq!(
            apply(&doc, &op).as_deref(),
            Ok("* H\nSCHEDULED: <2026-12-07 Mon>\nTop.\n\n** C\n")
        );
    }

    #[test]
    fn a_copy_keeps_the_original() {
        let doc = parse("A\n\nB\n");
        let op = Operation::CloneElement {
            range: run(&doc, "A", "A"),
            to: ElementDest::After(el(&doc, "B")),
        };
        assert_eq!(apply(&doc, &op).as_deref(), Ok("A\n\nB\n\nA\n"));
    }

    #[test]
    fn a_move_into_itself_is_refused() {
        let doc = parse("#+begin_quote\nIn.\n#+end_quote\n");
        let op = Operation::MoveElement {
            range: run(&doc, "#+begin_quote", "#+end_quote"),
            to: ElementDest::LastIn(el(&doc, "#+begin_quote")),
        };
        assert_eq!(apply(&doc, &op), Err(OperationError::WouldContainSelf));
    }

    #[test]
    fn deleting_keeps_what_is_left_apart() {
        let doc = parse("A\n\nB\n\nC\n");
        let op = Operation::DeleteElement {
            range: run(&doc, "B", "B"),
        };
        assert_eq!(apply(&doc, &op).as_deref(), Ok("A\n\nC\n"));
        let doc = parse("- a\n\nP\n\n- b\n");
        let op = Operation::DeleteElement {
            range: run(&doc, "P", "P"),
        };
        let out = apply(&doc, &op).expect("deletes");
        assert_eq!(
            parse(&out)
                .root()
                .descendants()
                .filter(|n| n.kind() == OrgSyntaxKind::PLAIN_LIST)
                .count(),
            2,
            "{out:?}"
        );
    }

    #[test]
    fn an_element_is_written_on_a_blank_line() {
        let src = "A\n\n\nB\n";
        let doc = parse(src);
        let line = TextSize::from(3);
        let table = ElementInput::Table {
            rows: vec![super::super::TableRowInput::Cells(vec![String::new()])],
        };
        assert_eq!(
            doc.insertion(line, &table),
            Ok(Insertion::Inside(OrgSyntaxKind::SECTION))
        );
        let out = apply(
            &doc,
            &Operation::InsertElement {
                at: line,
                element: table,
            },
        )
        .expect("written");
        assert_eq!(out, "A\n\n|   |\nB\n");
        // Inside code it is text.
        let doc = parse("#+begin_src sh\n\n#+end_src\n");
        let op = Operation::InsertElement {
            at: TextSize::from(15),
            element: ElementInput::HorizontalRule,
        };
        assert!(matches!(
            apply(&doc, &op),
            Err(OperationError::NotAllowedHere { .. })
        ));
        // Not a blank line.
        let doc = parse("A\n");
        let op = Operation::InsertElement {
            at: TextSize::from(0),
            element: ElementInput::HorizontalRule,
        };
        assert_eq!(apply(&doc, &op), Err(OperationError::InvalidOffset));
    }

    #[test]
    fn a_rule_at_the_start_of_a_line_in_a_list_item_ends_it() {
        let doc = parse("- a\n\n- b\n");
        assert_eq!(
            doc.insertion(TextSize::from(4), &ElementInput::HorizontalRule),
            Ok(Insertion::Ends(vec![
                OrgSyntaxKind::ITEM,
                OrgSyntaxKind::PLAIN_LIST
            ]))
        );
        assert_eq!(
            parse("- a\n  \n").insertion(TextSize::from(4), &ElementInput::HorizontalRule),
            Ok(Insertion::Inside(OrgSyntaxKind::ITEM))
        );
    }

    #[test]
    fn a_paragraph_becomes_a_headline_and_takes_what_follows() {
        let doc = parse("* Kitchen\nWorktop, from the yard\nin Leeds\n\nOak.\n");
        let op = Operation::ConvertToHeading {
            target: el(&doc, "Worktop"),
            level: 2,
        };
        assert_eq!(
            apply(&doc, &op).as_deref(),
            Ok("* Kitchen\n** Worktop, from the yard\nin Leeds\n\nOak.\n")
        );
        // Not in a section.
        let doc = parse("#+begin_quote\nIn.\n#+end_quote\n");
        let op = Operation::ConvertToHeading {
            target: el(&doc, "In."),
            level: 1,
        };
        assert!(matches!(
            apply(&doc, &op),
            Err(OperationError::NotAllowedHere { .. })
        ));
    }
}
