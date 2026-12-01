//! Object inserts by Org's names: insert at an offset, wrap a range, and
//! unwrap an object back to its words.
//!
//! Every insert is checked by a trial parse: the new text must hold the
//! object exactly where it was written, and every other node must read back
//! as it did. A site whose scope does not admit the object, or a range that
//! cuts through another object, is refused before the trial.

use super::empty_edit_set;
use super::map_synthesis;
use crate::ast::{
    AstNode, Block, HasParts, LatexEnvironment, LatexEnvironmentPart, LatexFragment,
    LatexFragmentPart, LatexFragmentShape, Link, LinkShape, Markup, MarkupKind, MarkupPart,
    PartSpan, RadioTarget, Target,
};
use crate::edit::{Edit, EditSet};
use crate::parser::grammar::forms::markup::{is_markup_pre, post_ok};
use crate::syntax::{ObjectSet, restrictions};
use crate::writer::{
    invalid_link_description, markup_contents_problem, render_link, render_markup,
};
use crate::{
    Document, MarkupProblem, NodeRef, OperationError, OrgSyntaxKind, SyntaxNode, TextRange,
    TextSize, escape_link_path, unescape_link_path,
};

/// An object to write, by Org's names. Text arguments are content; core
/// writes the delimiters and escapes what needs escaping.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ObjectInput {
    /// A link. `path` is the whole link path, type included (`id:...`,
    /// `https://...`, `*Title`, `file:x.org::*Title`), unescaped.
    /// [`LinkShape::Radio`] is [`OperationError::InvalidLink`]: a radio link
    /// is text that matches a radio target, never written as a link.
    Link {
        /// How the link is written.
        shape: LinkShape,
        /// The path, unescaped.
        path: String,
        /// The description of a bracket link. When wrapping, the wrapped
        /// text is the description and this must be `None`.
        description: Option<String>,
    },
    /// A radio target, `<<<text>>>`. When wrapping, the wrapped text is the
    /// target's text and `text` must be empty.
    RadioTarget {
        /// The target's text.
        text: String,
    },
    /// A dedicated target, `<<name>>`. When wrapping, the wrapped text is
    /// the name and `name` must be empty.
    Target {
        /// The target's name.
        name: String,
    },
    /// Bold, italic, underline, strike-through, code or verbatim. When
    /// wrapping, the wrapped text is the contents and `contents` must be
    /// empty.
    Markup {
        /// Which of the six forms.
        kind: MarkupKind,
        /// Org text for the four emphasis forms; the literal value for code
        /// and verbatim, which Org never escapes ([`crate::markup`]).
        contents: String,
    },
    /// A timestamp, written as [`crate::timestamp`] writes it: a date, a
    /// range, a time span, a repeater. It holds no text, so it never wraps.
    Timestamp(crate::TimestampInput),
    /// A footnote reference, `[fn:LABEL]`, its definition elsewhere. The
    /// label is one or more word characters, `-` or `_`, as Org's labels
    /// are. It holds no text, so it never wraps.
    FootnoteReference {
        /// The label, without `fn:`.
        label: String,
    },
    /// A LaTeX fragment: `\(body\)`, `\[body\]`, `$body$`, `$$body$$`, or
    /// a command written as `body` alone. The body is LaTeX, written as it
    /// is: Org never escapes it. When wrapping, the wrapped text is the body
    /// and `body` must be empty; what it held stops being objects, as code's
    /// value does. A command never wraps.
    LatexFragment {
        /// How the fragment is written.
        shape: LatexFragmentShape,
        /// What LaTeX reads.
        body: String,
    },
    /// A statistics cookie, `[done/total]` or `[n%]`, or a form with a
    /// number left out (`[/]`, `[%]`). What it counts is the caller's. It
    /// holds no text, so it never wraps.
    StatisticsCookie {
        /// What the cookie reads.
        value: crate::CookieValue,
    },
}

impl ObjectInput {
    /// The kind of node this input writes.
    #[must_use]
    pub fn kind(&self) -> OrgSyntaxKind {
        match self {
            Self::Link { .. } => OrgSyntaxKind::LINK,
            Self::RadioTarget { .. } => OrgSyntaxKind::RADIO_TARGET,
            Self::Target { .. } => OrgSyntaxKind::TARGET,
            Self::Markup { kind, .. } => kind.syntax_kind(),
            Self::Timestamp(_) => OrgSyntaxKind::TIMESTAMP,
            Self::FootnoteReference { .. } => OrgSyntaxKind::FOOTNOTE_REFERENCE,
            Self::LatexFragment { .. } => OrgSyntaxKind::LATEX_FRAGMENT,
            Self::StatisticsCookie { .. } => OrgSyntaxKind::STATISTICS_COOKIE,
        }
    }

    /// The node kind whose restrictions the wrapped text must meet, and the
    /// wrapper node the parser puts around it (if any).
    fn content_scope(&self) -> (OrgSyntaxKind, Option<OrgSyntaxKind>) {
        match self {
            Self::Link { .. } => (
                OrgSyntaxKind::LINK_DESCRIPTION,
                Some(OrgSyntaxKind::LINK_DESCRIPTION),
            ),
            Self::RadioTarget { .. } => (OrgSyntaxKind::RADIO_TARGET, None),
            Self::Target { .. } => (OrgSyntaxKind::TARGET, None),
            Self::Markup { kind, .. } => (kind.syntax_kind(), None),
            Self::Timestamp(_) => (OrgSyntaxKind::TIMESTAMP, None),
            Self::FootnoteReference { .. } => (OrgSyntaxKind::FOOTNOTE_REFERENCE, None),
            Self::LatexFragment { .. } => (OrgSyntaxKind::LATEX_FRAGMENT, None),
            Self::StatisticsCookie { .. } => (OrgSyntaxKind::STATISTICS_COOKIE, None),
        }
    }
}

const UNWRAP_KINDS: &[OrgSyntaxKind] = &[
    OrgSyntaxKind::LINK,
    OrgSyntaxKind::RADIO_TARGET,
    OrgSyntaxKind::TARGET,
    OrgSyntaxKind::BOLD,
    OrgSyntaxKind::ITALIC,
    OrgSyntaxKind::UNDERLINE,
    OrgSyntaxKind::STRIKE_THROUGH,
    OrgSyntaxKind::CODE,
    OrgSyntaxKind::VERBATIM,
    OrgSyntaxKind::LATEX_FRAGMENT,
];

/// Whether `object` writes code, verbatim or a LaTeX fragment, whose
/// contents are a literal value: what they wrap stops being objects.
fn is_opaque(object: &ObjectInput) -> bool {
    matches!(object, ObjectInput::Markup { kind, .. } if !kind.is_recursive())
        || matches!(object, ObjectInput::LatexFragment { .. })
}

impl Document {
    /// The objects Org allows directly at `range`: at an empty range, those
    /// an [`Operation::InsertObject`](crate::Operation::InsertObject) there
    /// may write; at a non-empty one, those a
    /// [`Operation::WrapInObject`](crate::Operation::WrapInObject) of it may.
    ///
    /// The place's scope is the innermost node holding `range` whose contents
    /// are objects (a paragraph, a title, a cell, a link's description,
    /// emphasis), and the set is its row of `org-element-object-restrictions`.
    /// Among elements (a blank line outside a block's body, the end of a
    /// section) text starts a paragraph, so the set is a paragraph's. Where
    /// text is neither, as in a src block's body, a keyword's line or code,
    /// the set is empty. An object in the set may
    /// still not read back where it is written; the operations check that.
    #[must_use]
    pub fn objects_allowed_at(&self, range: TextRange) -> ObjectSet {
        Place::at(self, range).allowed
    }
}

/// The scope at a place and what it allows.
struct Place {
    scope: SyntaxNode,
    allowed: ObjectSet,
    /// Text written here starts a paragraph of its own.
    among_elements: bool,
}

impl Place {
    fn at(doc: &Document, range: TextRange) -> Self {
        let scope = scope_at(doc, range);
        let own = restrictions(scope.kind());
        let at = range.start();
        let among_elements = own.is_empty()
            && !is_object(scope.kind())
            && (holds_elements(scope.kind())
                || (range.is_empty()
                    && blank_line(doc.source(), usize::from(at))
                    && !in_literal_body(&scope, at)));
        let allowed = if among_elements {
            restrictions(OrgSyntaxKind::PARAGRAPH)
        } else {
            own
        };
        Self {
            scope,
            allowed,
            among_elements,
        }
    }

    fn refuse(&self, kind: OrgSyntaxKind) -> OperationError {
        OperationError::NotAllowedHere {
            kind,
            scope: self.scope.kind(),
        }
    }
}

/// Whether `at` is in the body of a block that holds text rather than
/// elements (src, example, export, comment), or of a LaTeX environment,
/// blank lines included: text written there is the element's own.
fn in_literal_body(scope: &SyntaxNode, at: TextSize) -> bool {
    std::iter::once(scope.clone())
        .chain(scope.ancestors())
        .any(|n| {
            if crate::ast::Container::can_cast(n.kind()) {
                return false;
            }
            if let Some(block) = Block::cast(n.clone()) {
                return block.interior_range().contains(at);
            }
            LatexEnvironment::cast(n).is_some_and(|env| {
                matches!(
                    env.part_span(LatexEnvironmentPart::Body),
                    PartSpan::Present(p) if p.range().contains(at)
                )
            })
        })
}

/// Whether a node of `kind` holds elements, so text written in it among
/// them is a paragraph.
fn holds_elements(kind: OrgSyntaxKind) -> bool {
    matches!(kind, OrgSyntaxKind::DOCUMENT | OrgSyntaxKind::OUTLINE)
        || crate::ast::Container::can_cast(kind)
}

pub(super) fn compile_insert_object(
    doc: &Document,
    at: TextSize,
    object: &ObjectInput,
) -> Result<EditSet, OperationError> {
    if at > TextSize::of(doc.source()) {
        return Err(OperationError::InvalidOffset);
    }
    let text = render_whole(object)?;
    let kind = object.kind();
    let place = Place::at(doc, TextRange::empty(at));
    if !place.allowed.contains(kind) {
        return Err(place.refuse(kind));
    }
    let blank = blank_line(doc.source(), usize::from(at));
    let attempt = |pre: &str, post: &str| {
        let whole = format!("{pre}{text}{post}");
        let set = EditSet::single(doc.source(), TextRange::empty(at), whole)?;
        let written = TextRange::at(at + TextSize::of(pre), TextSize::of(text.as_str()));
        trial(
            doc,
            &set,
            kind,
            written,
            Trial::Whole,
            place.scope.kind(),
            place.among_elements || blank,
        )?;
        Ok(set)
    };
    attempt("", "").map_err(|err| markup_place(doc, object, at, at, err, &attempt))
}

pub(super) fn compile_wrap_in_object(
    doc: &Document,
    range: TextRange,
    object: &ObjectInput,
) -> Result<EditSet, OperationError> {
    if range.is_empty() || range.end() > TextSize::of(doc.source()) {
        return Err(OperationError::InvalidOffset);
    }
    let kind = object.kind();
    let place = Place::at(doc, range);
    if !place.allowed.contains(kind) {
        return Err(place.refuse(kind));
    }
    let scope = &place.scope;
    let (content_scope, wrapper) = object.content_scope();
    let allowed = restrictions(content_scope);
    let opaque = is_opaque(object);
    for node in scope.descendants().skip(1) {
        let r = node.text_range();
        let inside = range.contains_range(r);
        let apart = r.end() <= range.start() || r.start() >= range.end();
        if !inside && !apart {
            return Err(OperationError::CrossesObject);
        }
        // Direct objects of the wrapped run must be allowed in the new
        // object's contents; deeper nodes were checked by their own parent.
        // Code and verbatim hold no objects: what they wrap is their value.
        if !opaque
            && inside
            && node.parent().is_some_and(|p| p == *scope)
            && !allowed.contains(node.kind())
        {
            return Err(OperationError::NotAllowedHere {
                kind: node.kind(),
                scope: content_scope,
            });
        }
    }
    let (open, close) = render_around(object, doc.slice(range))?;
    let attempt = |pre: &str, post: &str| {
        let open = format!("{pre}{open}");
        let close = format!("{close}{post}");
        let open_len = TextSize::of(open.as_str());
        let mark_len = open_len - TextSize::of(pre);
        let close_len = TextSize::of(close.as_str()) - TextSize::of(post);
        let set = EditSet::new(
            doc.source(),
            vec![
                Edit {
                    range: TextRange::empty(range.start()),
                    replacement: open,
                },
                Edit {
                    range: TextRange::empty(range.end()),
                    replacement: close,
                },
            ],
        )?;
        let start = range.start() + TextSize::of(pre);
        let written = TextRange::new(start, start + mark_len + range.len() + close_len);
        let content = TextRange::at(start + mark_len, range.len());
        let expect = if opaque {
            Trial::Value(range)
        } else {
            Trial::Contents(content, wrapper)
        };
        trial(doc, &set, kind, written, expect, scope.kind(), false)?;
        Ok(set)
    };
    attempt("", "")
        .map_err(|err| markup_place(doc, object, range.start(), range.end(), err, &attempt))
}

/// Why markup that a trial refused does not read back at its place: the
/// character before `before` cannot precede an opener, or the one after
/// `after` cannot follow a closer. Each is decided by the parser itself: the
/// same markup, written with whitespace before it (or after it), reads back.
/// The whitespace is U+200B, whitespace in Org that shows nothing. `err` is
/// kept for any other refusal.
fn markup_place(
    doc: &Document,
    object: &ObjectInput,
    before: TextSize,
    after: TextSize,
    err: OperationError,
    attempt: &dyn Fn(&str, &str) -> Result<EditSet, OperationError>,
) -> OperationError {
    const SEPARATOR: &str = "\u{200b}";
    if !matches!(object, ObjectInput::Markup { .. })
        || !matches!(err, OperationError::NotAllowedHere { .. })
    {
        return err;
    }
    let src = doc.source();
    let pre_doubt = src[..usize::from(before)]
        .chars()
        .next_back()
        .is_some_and(|c| !is_markup_pre(c));
    let post_doubt = !post_ok(src[usize::from(after)..].chars().next());
    if pre_doubt && attempt(SEPARATOR, "").is_ok() {
        return OperationError::InvalidMarkup(MarkupProblem::NoPreBefore);
    }
    if post_doubt && attempt("", SEPARATOR).is_ok() {
        return OperationError::InvalidMarkup(MarkupProblem::NoPostAfter);
    }
    if pre_doubt && post_doubt && attempt(SEPARATOR, SEPARATOR).is_ok() {
        return OperationError::InvalidMarkup(MarkupProblem::NoPreBefore);
    }
    err
}

pub(super) fn compile_unwrap_object(
    doc: &Document,
    target: NodeRef,
) -> Result<EditSet, OperationError> {
    let node = target.resolve(doc).ok_or(OperationError::StaleTarget)?;
    let range = node.text_range();
    match node.kind() {
        OrgSyntaxKind::LINK => {
            let link = Link::cast(node).expect("grammar: LINK kind always casts");
            if let Some(desc) = link.description() {
                let inner = desc.syntax().text_range();
                return keep_inner(doc, range, inner);
            }
            let words = match link.shape() {
                LinkShape::Bracket => {
                    unescape_link_path(doc.slice(link.path_node().text_range())).into_owned()
                }
                LinkShape::Angle => doc.slice(link.path_node().text_range()).to_string(),
                LinkShape::Plain | LinkShape::Radio => return Err(OperationError::InvalidLink),
            };
            let set = EditSet::single(doc.source(), range, words.clone())?;
            // An address that is a link wherever it is written cannot be
            // unwrapped.
            let next = doc.apply(&set);
            let written = TextRange::at(range.start(), TextSize::of(words.as_str()));
            if next.root().descendants().any(|n| {
                n.kind() == OrgSyntaxKind::LINK
                    && n.text_range()
                        .intersect(written)
                        .is_some_and(|r| !r.is_empty())
            }) {
                return Err(OperationError::InvalidLink);
            }
            Ok(set)
        }
        OrgSyntaxKind::RADIO_TARGET | OrgSyntaxKind::TARGET => {
            let inner = match RadioTarget::cast(node.clone()) {
                Some(radio) => radio.key_range(),
                None => Target::cast(node)
                    .expect("grammar: TARGET kind always casts")
                    .name_range(),
            };
            keep_inner(doc, range, inner)
        }
        OrgSyntaxKind::LATEX_FRAGMENT => {
            let fragment =
                LatexFragment::cast(node).expect("grammar: LATEX_FRAGMENT kind always casts");
            let body = fragment
                .part_range(LatexFragmentPart::Body)
                .expect("grammar: a LaTeX fragment always has a body");
            keep_inner(doc, range, body)
        }
        _ if Markup::can_cast(node.kind()) => {
            let markup = Markup::cast(node).expect("grammar: markup kinds always cast");
            let body = match markup.part_span(MarkupPart::Body) {
                PartSpan::Present(p) => p.range(),
                PartSpan::Absent(_) | PartSpan::NotApplicable => {
                    unreachable!("grammar: markup always has a body between its markers")
                }
            };
            keep_inner(doc, range, body)
        }
        actual => Err(OperationError::WrongKind {
            expected: UNWRAP_KINDS,
            actual,
        }),
    }
}

/// The edit that removes what `range` holds around `inner`, keeping it;
/// none when `inner` is all of it.
fn keep_inner(
    doc: &Document,
    range: TextRange,
    inner: TextRange,
) -> Result<EditSet, OperationError> {
    if inner == range {
        return Ok(empty_edit_set(doc.source()));
    }
    Ok(EditSet::new(
        doc.source(),
        vec![
            Edit {
                range: TextRange::new(range.start(), inner.start()),
                replacement: String::new(),
            },
            Edit {
                range: TextRange::new(inner.end(), range.end()),
                replacement: String::new(),
            },
        ],
    )?)
}

/// The whole object as text, for an insert.
fn render_whole(object: &ObjectInput) -> Result<String, OperationError> {
    match object {
        ObjectInput::Link {
            shape,
            path,
            description,
        } => render_link(*shape, path, description.as_deref()).map_err(map_synthesis),
        ObjectInput::RadioTarget { text } => {
            check_target_text(text)?;
            Ok(format!("<<<{text}>>>"))
        }
        ObjectInput::Target { name } => {
            check_target_text(name)?;
            Ok(format!("<<{name}>>"))
        }
        ObjectInput::Markup { kind, contents } => {
            if let Some(problem) = markup_contents_problem(*kind, contents) {
                return Err(OperationError::InvalidMarkup(problem));
            }
            Ok(render_markup(*kind, contents))
        }
        ObjectInput::Timestamp(input) => crate::timestamp(input),
        ObjectInput::FootnoteReference { label } => {
            if !is_footnote_label(label) {
                return Err(OperationError::InvalidText);
            }
            Ok(format!("[fn:{label}]"))
        }
        ObjectInput::LatexFragment { shape, body } => {
            let (open, close) = latex_delimiters(*shape);
            Ok(format!("{open}{body}{close}"))
        }
        ObjectInput::StatisticsCookie { value } => Ok(crate::writer::render_cookie(*value)),
    }
}

/// The delimiters Org writes around a LaTeX fragment's body in `shape`.
fn latex_delimiters(shape: LatexFragmentShape) -> (&'static str, &'static str) {
    match shape {
        LatexFragmentShape::InlineParen => ("\\(", "\\)"),
        LatexFragmentShape::DisplayBracket => ("\\[", "\\]"),
        LatexFragmentShape::DisplayDollar => ("$$", "$$"),
        LatexFragmentShape::InlineDollar => ("$", "$"),
        LatexFragmentShape::Command => ("", ""),
    }
}

/// Whether `label` is a footnote label as Org reads one: word characters,
/// `-` and `_`, at least one.
pub(crate) fn is_footnote_label(label: &str) -> bool {
    !label.is_empty()
        && label
            .chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
}

/// The opener and closer written around `content`, for a wrap.
fn render_around(object: &ObjectInput, content: &str) -> Result<(String, String), OperationError> {
    match object {
        ObjectInput::Link {
            shape,
            path,
            description,
        } => {
            if *shape != LinkShape::Bracket || description.is_some() {
                return Err(OperationError::InvalidLink);
            }
            if path.is_empty() || path.contains(['\n', '\r']) || invalid_link_description(content) {
                return Err(OperationError::InvalidLink);
            }
            Ok((format!("[[{}][", escape_link_path(path)), "]]".to_string()))
        }
        ObjectInput::RadioTarget { text } => {
            if !text.is_empty() {
                return Err(OperationError::InvalidText);
            }
            check_target_text(content)?;
            Ok(("<<<".to_string(), ">>>".to_string()))
        }
        ObjectInput::Target { name } => {
            if !name.is_empty() {
                return Err(OperationError::InvalidText);
            }
            check_target_text(content)?;
            Ok(("<<".to_string(), ">>".to_string()))
        }
        ObjectInput::Markup { kind, contents } => {
            if !contents.is_empty() {
                return Err(OperationError::InvalidText);
            }
            if let Some(problem) = markup_contents_problem(*kind, content) {
                return Err(OperationError::InvalidMarkup(problem));
            }
            let m = kind.marker().to_string();
            Ok((m.clone(), m))
        }
        ObjectInput::LatexFragment { shape, body } => {
            if !body.is_empty() || *shape == LatexFragmentShape::Command {
                return Err(OperationError::InvalidText);
            }
            let (open, close) = latex_delimiters(*shape);
            Ok((open.to_string(), close.to_string()))
        }
        ObjectInput::Timestamp(_)
        | ObjectInput::FootnoteReference { .. }
        | ObjectInput::StatisticsCookie { .. } => Err(OperationError::InvalidText),
    }
}

/// A target's text: not empty, on one line, no angle brackets, and not
/// starting or ending with whitespace, as Org's target syntax requires.
fn check_target_text(text: &str) -> Result<(), OperationError> {
    let edge = |c: Option<char>| c.is_none_or(char::is_whitespace);
    if text.contains(['\n', '\r', '<', '>'])
        || edge(text.chars().next())
        || edge(text.chars().next_back())
    {
        return Err(OperationError::InvalidText);
    }
    Ok(())
}

/// The innermost node holding `range` whose contents are objects, or the
/// innermost node holding it when none is. A range that is exactly an
/// object is held by the object's parent. A node holds an empty range at
/// its end only if it is the last node to end there, so an insert at a
/// paragraph's end lands in the paragraph, while one at the end of a link
/// lands beside it.
fn scope_at(doc: &Document, range: TextRange) -> SyntaxNode {
    let root = doc.root();
    let mut node = root.clone();
    'descend: loop {
        for child in node.children() {
            let r = child.text_range();
            let holds = if range.is_empty() {
                let at = range.start();
                r.start() <= at && at < r.end()
                    || (at == r.end() && at > r.start() && ends_line(doc, &child))
            } else {
                // A range that is exactly an object wraps that object, so
                // the scope is the object's parent.
                r.contains_range(range) && !(r == range && is_object(child.kind()))
            };
            if holds {
                node = child;
                continue 'descend;
            }
        }
        break;
    }
    node
}

/// Whether `node` ends where its line ends, or at the end of the source, so
/// an empty range at its end still counts as inside it (the end of a title
/// or a paragraph's last line before its newline).
fn ends_line(doc: &Document, node: &SyntaxNode) -> bool {
    if is_object(node.kind()) {
        return false;
    }
    let end = usize::from(node.text_range().end());
    let src = doc.source();
    end == src.len() || src[end..].starts_with(['\n', '\r'])
}

/// Whether the line holding byte `at` is empty or only blanks.
fn blank_line(src: &str, at: usize) -> bool {
    let start = src[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = src[at..].find('\n').map_or(src.len(), |i| at + i);
    src[start..end].trim().is_empty()
}

fn is_object(kind: OrgSyntaxKind) -> bool {
    crate::ast::Object::can_cast(kind)
}

/// What a trial expects inside the new object.
#[derive(Debug, Clone, Copy)]
enum Trial {
    /// An insert: the object was written whole, its insides are new.
    Whole,
    /// A wrap: the wrapped text is the contents at this range of the new
    /// text, inside the named wrapper node, and its nodes read back.
    Contents(TextRange, Option<OrgSyntaxKind>),
    /// A wrap in code or verbatim: the text at this range of the old text is
    /// the new object's value, so its nodes are gone.
    Value(TextRange),
}

/// Apply `set` and check the new text: a node of `kind` exactly at
/// `written`; for a wrap, its contents as [`Trial`] says; and every other
/// node reading back as before. With `new_paragraph`, the object may also
/// sit in a paragraph of its own that the insert made.
fn trial(
    doc: &Document,
    set: &EditSet,
    kind: OrgSyntaxKind,
    written: TextRange,
    content: Trial,
    scope: OrgSyntaxKind,
    new_paragraph: bool,
) -> Result<(), OperationError> {
    let refused = OperationError::NotAllowedHere { kind, scope };
    let next = doc.apply(set);
    let Some(new) = next
        .root()
        .descendants()
        .find(|n| n.kind() == kind && n.text_range() == written)
    else {
        return Err(refused);
    };
    let skip = |n: &SyntaxNode| {
        let r = n.text_range();
        if *n != new && !n.ancestors().any(|a| a == new) {
            return false;
        }
        match content {
            Trial::Whole | Trial::Value(_) => true,
            Trial::Contents(inner, wrapper) => {
                *n == new || !inner.contains_range(r) || (r == inner && Some(n.kind()) == wrapper)
            }
        }
    };
    let before: Vec<OrgSyntaxKind> = doc
        .root()
        .descendants()
        .filter(|n| match content {
            Trial::Value(old) => !old.contains_range(n.text_range()) || n.text_range().is_empty(),
            Trial::Whole | Trial::Contents(..) => true,
        })
        .map(|n| n.kind())
        .collect();
    let kinds = |also: &[SyntaxNode]| -> Vec<OrgSyntaxKind> {
        next.root()
            .descendants()
            .filter(|n| !skip(n) && !also.contains(n))
            .map(|n| n.kind())
            .collect()
    };
    // The paragraph (and section) the insert made, each holding only the
    // new object.
    let mut made = Vec::new();
    if new_paragraph {
        let mut up = new.parent();
        while let Some(p) = up {
            if !matches!(p.kind(), OrgSyntaxKind::PARAGRAPH | OrgSyntaxKind::SECTION)
                || p.children().count() != 1
            {
                break;
            }
            up = p.parent();
            made.push(p);
        }
    }
    if !(0..=made.len()).any(|k| before == kinds(&made[..k])) {
        return Err(refused);
    }
    if let Trial::Contents(inner, Some(wrapper)) = content
        && !new
            .children()
            .any(|c| c.kind() == wrapper && c.text_range() == inner)
    {
        return Err(refused);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operation::{Operation, compile_write};
    use crate::{parse, parse_with};

    fn insert(src: &str, at: u32, object: ObjectInput) -> Result<String, OperationError> {
        let doc = parse(src);
        let op = Operation::InsertObject {
            at: TextSize::from(at),
            object,
        };
        crate::compile(&doc, &op)?;
        Ok(compile_write(&doc, &op).1)
    }

    fn wrap(src: &str, from: &str, object: ObjectInput) -> Result<String, OperationError> {
        let doc = parse(src);
        let start = u32::try_from(src.find(from).expect("in source")).expect("small");
        let len = u32::try_from(from.len()).expect("small");
        let op = Operation::WrapInObject {
            range: TextRange::at(TextSize::from(start), TextSize::from(len)),
            object,
        };
        crate::compile(&doc, &op)?;
        Ok(compile_write(&doc, &op).1)
    }

    fn link(path: &str, description: Option<&str>) -> ObjectInput {
        ObjectInput::Link {
            shape: LinkShape::Bracket,
            path: path.to_string(),
            description: description.map(str::to_string),
        }
    }

    fn bare_link(path: &str) -> ObjectInput {
        link(path, None)
    }

    #[test]
    fn insert_link_in_paragraph_title_and_cell() {
        assert_eq!(
            insert("See  now.\n", 4, link("id:abc", Some("this"))).unwrap(),
            "See [[id:abc][this]] now.\n"
        );
        assert_eq!(
            insert("* Title\n", 7, link("https://example.com", None)).unwrap(),
            "* Title[[https://example.com]]\n"
        );
        assert_eq!(
            insert("| a |\n", 3, link("*H", Some("h"))).unwrap(),
            "| a[[*H][h]] |\n"
        );
    }

    #[test]
    fn insert_link_at_paragraph_end_and_source_end() {
        assert_eq!(
            insert("Words\n", 5, bare_link("x")).unwrap(),
            "Words[[x]]\n"
        );
        assert_eq!(insert("Words", 5, bare_link("x")).unwrap(), "Words[[x]]");
    }

    #[test]
    fn insert_link_escapes_its_path() {
        assert_eq!(
            insert("a \n", 2, bare_link("file:a[b].org")).unwrap(),
            "a [[file:a\\[b\\].org]]\n"
        );
    }

    #[test]
    fn insert_refused_where_links_are_not_allowed() {
        let src = "#+begin_src sh\necho \n#+end_src\n";
        let at = u32::try_from(src.find("echo ").unwrap() + 5).unwrap();
        assert!(matches!(
            insert(src, at, bare_link("x")),
            Err(OperationError::NotAllowedHere {
                kind: OrgSyntaxKind::LINK,
                ..
            })
        ));
        // Inside a link's description.
        let src = "[[a][word]]\n";
        assert!(matches!(
            insert(src, 6, bare_link("x")),
            Err(OperationError::NotAllowedHere {
                kind: OrgSyntaxKind::LINK,
                scope: OrgSyntaxKind::LINK_DESCRIPTION
            })
        ));
        // Inside verbatim.
        assert!(matches!(
            insert("a =b c= d\n", 4, bare_link("x")),
            Err(OperationError::NotAllowedHere { .. })
        ));
    }

    #[test]
    fn insert_on_a_blank_line_starts_a_paragraph() {
        assert_eq!(insert("", 0, bare_link("x")).unwrap(), "[[x]]");
        assert_eq!(
            insert("a\n\n\n\nb\n", 3, bare_link("x")).unwrap(),
            "a\n\n[[x]]\n\nb\n"
        );
        // Between two paragraphs with one blank line, the text would join
        // them into one: refused.
        assert!(matches!(
            insert("a\n\nb\n", 2, bare_link("x")),
            Err(OperationError::NotAllowedHere { .. })
        ));
    }

    #[test]
    fn insert_beside_a_link_at_its_end() {
        assert_eq!(
            insert("[[a]] b\n", 5, bare_link("x")).unwrap(),
            "[[a]][[x]] b\n"
        );
    }

    #[test]
    fn insert_radio_target_and_target() {
        assert_eq!(
            insert(
                "The  here.\n",
                4,
                ObjectInput::RadioTarget {
                    text: "island".into()
                }
            )
            .unwrap(),
            "The <<<island>>> here.\n"
        );
        assert_eq!(
            insert("The  here.\n", 4, ObjectInput::Target { name: "t".into() }).unwrap(),
            "The <<t>> here.\n"
        );
        assert!(matches!(
            insert("a\n", 0, ObjectInput::RadioTarget { text: " x".into() }),
            Err(OperationError::InvalidText)
        ));
    }

    #[test]
    fn wrap_words_in_a_link() {
        assert_eq!(
            wrap("See the tiles now.\n", "the tiles", bare_link("id:t")).unwrap(),
            "See [[id:t][the tiles]] now.\n"
        );
        assert_eq!(
            wrap("* A *bold* word\n", "*bold* word", bare_link("x")).unwrap(),
            "* A [[x][*bold* word]]\n"
        );
    }

    #[test]
    fn wrap_inside_bold_is_allowed() {
        assert_eq!(
            wrap("*one two*\n", "two", bare_link("x")).unwrap(),
            "*one [[x][two]]*\n"
        );
    }

    #[test]
    fn wrap_refuses_crossing_an_object() {
        assert_eq!(
            wrap("a *b c* d\n", "c* d", bare_link("x")),
            Err(OperationError::CrossesObject)
        );
        assert_eq!(
            wrap("see [[a][b]] c\n", "b]] c", bare_link("x")),
            Err(OperationError::CrossesObject)
        );
    }

    #[test]
    fn wrap_refuses_a_link_inside() {
        assert_eq!(
            wrap("see [[a]] c\n", "see [[a]]", bare_link("x")),
            Err(OperationError::NotAllowedHere {
                kind: OrgSyntaxKind::LINK,
                scope: OrgSyntaxKind::LINK_DESCRIPTION
            })
        );
    }

    #[test]
    fn wrap_refuses_lines_and_brackets() {
        assert_eq!(
            wrap("one\ntwo\n", "one\ntwo", bare_link("x")),
            Err(OperationError::InvalidLink)
        );
        assert_eq!(
            wrap("a] b\n", "a]", bare_link("x")),
            Err(OperationError::InvalidLink)
        );
    }

    #[test]
    fn wrap_radio_target() {
        assert_eq!(
            wrap(
                "The island.\n",
                "island",
                ObjectInput::RadioTarget {
                    text: String::new()
                }
            )
            .unwrap(),
            "The <<<island>>>.\n"
        );
        assert_eq!(
            wrap(
                "The is land.\n",
                "is land.",
                ObjectInput::RadioTarget {
                    text: String::new()
                }
            )
            .unwrap(),
            "The <<<is land.>>>\n"
        );
    }

    #[test]
    fn unwrap_link_keeps_its_words() {
        let doc = parse("See [[id:x][the *tiles*]] now.\n");
        let link = doc.links().next().unwrap();
        let op = Operation::UnwrapObject {
            target: NodeRef::of(&link),
        };
        assert_eq!(compile_write(&doc, &op).1, "See the *tiles* now.\n");

        let doc = parse("See [[Some title]] now.\n");
        let link = doc.links().next().unwrap();
        let op = Operation::UnwrapObject {
            target: NodeRef::of(&link),
        };
        assert_eq!(compile_write(&doc, &op).1, "See Some title now.\n");
    }

    #[test]
    fn unwrap_refuses_an_address_that_links_anyway() {
        let doc = parse("See [[https://example.com]] now.\n");
        let link = doc.links().next().unwrap();
        let op = Operation::UnwrapObject {
            target: NodeRef::of(&link),
        };
        assert_eq!(
            crate::compile(&doc, &op).err(),
            Some(OperationError::InvalidLink)
        );
    }

    #[test]
    fn unwrap_radio_target() {
        let doc = parse("The <<<island>>> here.\n");
        let target = doc.radio_targets().next().unwrap();
        let op = Operation::UnwrapObject {
            target: NodeRef::of(&target),
        };
        assert_eq!(compile_write(&doc, &op).1, "The island here.\n");
    }

    #[test]
    fn insert_respects_config() {
        // A plain link only reads back when its type is registered.
        let cfg = crate::ParseConfig::default();
        let doc = parse_with("a \n", &cfg);
        let op = Operation::InsertObject {
            at: TextSize::from(2),
            object: ObjectInput::Link {
                shape: LinkShape::Plain,
                path: "zzz:abc".into(),
                description: None,
            },
        };
        assert!(crate::compile(&doc, &op).is_err());
    }

    fn markup(kind: MarkupKind, contents: &str) -> ObjectInput {
        ObjectInput::Markup {
            kind,
            contents: contents.to_string(),
        }
    }

    fn unwrap_first(src: &str, kind: OrgSyntaxKind) -> Result<String, OperationError> {
        let doc = parse(src);
        let node = doc
            .root()
            .descendants()
            .find_map(|n| (n.kind() == kind).then(|| Markup::cast(n)).flatten())
            .expect("markup of kind");
        let op = Operation::UnwrapObject {
            target: NodeRef::of(&node),
        };
        crate::compile(&doc, &op)?;
        Ok(compile_write(&doc, &op).1)
    }

    #[test]
    fn insert_markup_of_every_kind() {
        for (kind, text) in [
            (MarkupKind::Bold, "a *b c* d\n"),
            (MarkupKind::Italic, "a /b c/ d\n"),
            (MarkupKind::Underline, "a _b c_ d\n"),
            (MarkupKind::StrikeThrough, "a +b c+ d\n"),
            (MarkupKind::Code, "a ~b c~ d\n"),
            (MarkupKind::Verbatim, "a =b c= d\n"),
        ] {
            assert_eq!(
                insert("a  d\n", 2, markup(kind, "b c")).as_deref(),
                Ok(text)
            );
        }
        // Emphasis contents are Org text; code's are its value.
        assert_eq!(
            insert("a  d\n", 2, markup(MarkupKind::Bold, "b [[x]]")).as_deref(),
            Ok("a *b [[x]]* d\n")
        );
        assert_eq!(
            insert("a  d\n", 2, markup(MarkupKind::Code, "[[x]]")).as_deref(),
            Ok("a ~[[x]]~ d\n")
        );
        // Among elements, it starts a paragraph.
        assert_eq!(
            insert("a\n\n\n\nb\n", 3, markup(MarkupKind::Verbatim, "v")).as_deref(),
            Ok("a\n\n=v=\n\nb\n")
        );
        assert_eq!(
            insert("", 0, markup(MarkupKind::Bold, "x")).as_deref(),
            Ok("*x*")
        );
        // In a title, at its end.
        assert_eq!(
            insert("* Title \n", 8, markup(MarkupKind::Italic, "x")).as_deref(),
            Ok("* Title /x/\n")
        );
    }

    #[test]
    fn insert_markup_refuses_contents_with_a_typed_reason() {
        let problem = |c: &str| match insert("a  d\n", 2, markup(MarkupKind::Code, c)) {
            Err(OperationError::InvalidMarkup(p)) => Some(p),
            _ => None,
        };
        assert_eq!(problem(""), Some(MarkupProblem::Empty));
        assert_eq!(problem(" x"), Some(MarkupProblem::LeadingWhitespace));
        assert_eq!(problem("x "), Some(MarkupProblem::TrailingWhitespace));
        assert_eq!(problem("a~ b"), Some(MarkupProblem::ClosesEarly { at: 1 }));
        assert_eq!(problem("a~b"), None);
    }

    #[test]
    fn insert_markup_refused_where_it_would_not_read_back() {
        // After a letter, before a letter, or with a blank line inside a
        // paragraph.
        for (src, at) in [("ab\n", 1), ("a b\n", 2)] {
            assert!(
                matches!(
                    insert(src, at, markup(MarkupKind::Bold, "x")),
                    Err(OperationError::NotAllowedHere { .. } | OperationError::InvalidMarkup(_))
                ),
                "{src:?} at {at}"
            );
        }
        assert!(matches!(
            insert("a  d\n", 2, markup(MarkupKind::Bold, "b\n\nc")),
            Err(OperationError::NotAllowedHere { .. })
        ));
        // Inside code there are no objects.
        assert!(matches!(
            insert("a ~b c~ d\n", 4, markup(MarkupKind::Bold, "x")),
            Err(OperationError::NotAllowedHere { .. })
        ));
    }

    #[test]
    fn wrap_in_markup() {
        assert_eq!(
            wrap("a word b\n", "word", markup(MarkupKind::Bold, "")).as_deref(),
            Ok("a *word* b\n")
        );
        // Over lines of one paragraph, as Org reads it.
        assert_eq!(
            wrap("a one\ntwo b\n", "one\ntwo", markup(MarkupKind::Italic, "")).as_deref(),
            Ok("a /one\ntwo/ b\n")
        );
        // Emphasis keeps the objects it wraps.
        assert_eq!(
            wrap("a [[x][y]] z\n", "[[x][y]] z", markup(MarkupKind::Bold, "")).as_deref(),
            Ok("a *[[x][y]] z*\n")
        );
        // Code makes what it wraps its value.
        assert_eq!(
            wrap("a [[x][y]] z\n", "[[x][y]]", markup(MarkupKind::Code, "")).as_deref(),
            Ok("a ~[[x][y]]~ z\n")
        );
        // Nested in emphasis, at its region's start.
        assert_eq!(
            wrap("*ab* c\n", "ab", markup(MarkupKind::Italic, "")).as_deref(),
            Ok("*/ab/* c\n")
        );
    }

    #[test]
    fn wrap_in_markup_refusals() {
        assert!(matches!(
            wrap("a word b\n", "word", markup(MarkupKind::Bold, "x")),
            Err(OperationError::InvalidText)
        ));
        assert!(matches!(
            wrap("a word b\n", "word ", markup(MarkupKind::Bold, "")),
            Err(OperationError::InvalidMarkup(
                MarkupProblem::TrailingWhitespace
            ))
        ));
        assert!(matches!(
            wrap("a x~ y b\n", "x~ y", markup(MarkupKind::Code, "")),
            Err(OperationError::InvalidMarkup(MarkupProblem::ClosesEarly {
                at: 1
            }))
        ));
        // Inside a word.
        assert!(wrap("a wordy b\n", "word", markup(MarkupKind::Bold, "")).is_err());
        // Cutting through a link.
        assert!(matches!(
            wrap("a [[x][y]] z\n", "a [[x", markup(MarkupKind::Code, "")),
            Err(OperationError::CrossesObject)
        ));
    }

    #[test]
    fn unwrap_markup_keeps_its_body() {
        assert_eq!(
            unwrap_first("a *b /c/* d\n", OrgSyntaxKind::BOLD).as_deref(),
            Ok("a b /c/ d\n")
        );
        assert_eq!(
            unwrap_first("a ~x = 1~ d\n", OrgSyntaxKind::CODE).as_deref(),
            Ok("a x = 1 d\n")
        );
        assert_eq!(
            unwrap_first("a *one\ntwo* d\n", OrgSyntaxKind::BOLD).as_deref(),
            Ok("a one\ntwo d\n")
        );
    }

    #[test]
    fn markup_place_reasons_come_from_the_parser() {
        let problem = |r: Result<String, OperationError>| match r {
            Err(OperationError::InvalidMarkup(p)) => Some(p),
            _ => None,
        };
        // After a letter, before a letter.
        assert_eq!(
            problem(insert("ab\n", 1, markup(MarkupKind::Bold, "x"))),
            Some(MarkupProblem::NoPreBefore)
        );
        assert_eq!(
            problem(insert("a b\n", 2, markup(MarkupKind::Bold, "x"))),
            Some(MarkupProblem::NoPostAfter)
        );
        assert_eq!(
            problem(wrap("a wordy b\n", "word", markup(MarkupKind::Italic, ""))),
            Some(MarkupProblem::NoPostAfter)
        );
        assert_eq!(
            problem(wrap("a xword b\n", "word", markup(MarkupKind::Code, ""))),
            Some(MarkupProblem::NoPreBefore)
        );
        // A region start counts as a line start, whatever precedes it.
        assert_eq!(
            wrap("[[x][ab]] c\n", "ab", markup(MarkupKind::Bold, "")).as_deref(),
            Ok("[[x][*ab*]] c\n")
        );
        // A refusal for another reason stays NotAllowedHere.
        assert!(matches!(
            insert("a  d\n", 2, markup(MarkupKind::Bold, "b\n\nc")),
            Err(OperationError::NotAllowedHere { .. })
        ));
    }

    #[test]
    fn objects_allowed_at_answers_as_the_operations_do() {
        let doc = parse("Para [[x][desc]] ~code~\n\n#+begin_src sh\necho\n#+end_src\n| a |\n");
        let at = |s: &str, k: usize| {
            let i = doc.source().find(s).expect("in source") + k;
            TextRange::empty(TextSize::from(u32::try_from(i).expect("small")))
        };
        let para = doc.objects_allowed_at(at("Para", 1));
        assert!(para.contains(OrgSyntaxKind::LINK));
        assert!(para.contains(OrgSyntaxKind::BOLD));
        let desc = doc.objects_allowed_at(at("desc", 1));
        assert!(desc.contains(OrgSyntaxKind::BOLD));
        assert!(!desc.contains(OrgSyntaxKind::LINK));
        assert!(doc.objects_allowed_at(at("code", 1)).is_empty());
        assert!(doc.objects_allowed_at(at("echo", 1)).is_empty());
        // A blank line is among elements: a paragraph's set; in a block's
        // body it is the block's text.
        assert_eq!(doc.objects_allowed_at(at("\n\n#", 1)), para);
        let block = parse(
            "#+begin_src sh\na\n\nb\n#+end_src\n\n* H\n:PROPERTIES:\n:ID: x\n:END:\n\nText\n",
        );
        // The offset of the blank line after `s`.
        let blank = |s: &str| {
            let i = block.source().find(s).expect("in source") + s.len();
            TextRange::empty(TextSize::from(u32::try_from(i).expect("small")))
        };
        assert!(block.objects_allowed_at(blank("a\n")).is_empty());
        assert_eq!(block.objects_allowed_at(blank(":END:\n")), para);
        let cell = doc.objects_allowed_at(at("| a", 2));
        assert!(cell.contains(OrgSyntaxKind::LINK));
        assert!(!cell.contains(OrgSyntaxKind::LINE_BREAK));
        assert!(!cell.contains(OrgSyntaxKind::PARAGRAPH), "not an object");
        assert!(cell.iter().all(crate::ast::Object::can_cast));
    }

    fn stamp(shape: crate::TimestampShape, day: u8, end: Option<u8>) -> ObjectInput {
        let point = |d: u8| crate::TimestampPoint {
            year: 2026,
            month: 12,
            day: d,
            hour: None,
            minute: None,
        };
        ObjectInput::Timestamp(crate::TimestampInput {
            shape,
            start: Some(point(day)),
            end: end.map(point),
            repeater: None,
            delay: None,
            diary_sexp: None,
            day_name: None,
            end_day_name: None,
        })
    }

    #[test]
    fn a_footnote_reference_is_written_in_a_sentence() {
        let reference = |label: &str| ObjectInput::FootnoteReference {
            label: label.to_string(),
        };
        assert_eq!(
            insert("Booked for Friday. Then\n", 17, reference("1")).as_deref(),
            Ok("Booked for Friday[fn:1]. Then\n")
        );
        assert_eq!(
            insert("A word\n", 6, reference("a-note_2")).as_deref(),
            Ok("A word[fn:a-note_2]\n")
        );
        // A label Org would not read.
        for bad in ["", "two words", "a]b", "x:y"] {
            assert_eq!(
                insert("A word\n", 6, reference(bad)),
                Err(OperationError::InvalidText),
                "{bad}"
            );
        }
        // Not in a block of code.
        assert!(matches!(
            insert("#+begin_src sh\nx\n#+end_src\n", 16, reference("1")),
            Err(OperationError::NotAllowedHere { .. })
        ));
        // It holds no text, so it never wraps.
        assert_eq!(
            wrap("a b c\n", "b", reference("1")),
            Err(OperationError::InvalidText)
        );
    }

    #[test]
    fn a_statistics_cookie_is_written_in_a_title_and_an_item() {
        use crate::CookieValue;
        let fraction = ObjectInput::StatisticsCookie {
            value: CookieValue::Fraction {
                done: Some(1),
                total: Some(3),
            },
        };
        let percent = ObjectInput::StatisticsCookie {
            value: CookieValue::Percent { value: Some(33) },
        };
        let empty = ObjectInput::StatisticsCookie {
            value: CookieValue::Empty,
        };
        assert_eq!(
            insert("* Party \n", 8, fraction.clone()).as_deref(),
            Ok("* Party [1/3]\n")
        );
        assert_eq!(
            insert("* TODO Party  :home:\n", 13, percent.clone()).as_deref(),
            Ok("* TODO Party [33%] :home:\n")
        );
        assert_eq!(
            insert("- [-] call people \n  - [ ] Peter\n", 18, empty).as_deref(),
            Ok("- [-] call people [/]\n  - [ ] Peter\n")
        );
        // Not in a block of code, and it holds no text, so it never wraps.
        assert!(matches!(
            insert("#+begin_src sh\nx\n#+end_src\n", 16, fraction.clone()),
            Err(OperationError::NotAllowedHere { .. })
        ));
        assert_eq!(
            wrap("a b c\n", "b", percent),
            Err(OperationError::InvalidText)
        );
    }

    #[test]
    fn a_timestamp_is_written_in_a_sentence() {
        use crate::TimestampShape;
        assert_eq!(
            insert(
                "Meet on  then.\n",
                8,
                stamp(TimestampShape::Active, 4, None)
            )
            .as_deref(),
            Ok("Meet on <2026-12-04> then.\n")
        );
        assert_eq!(
            insert("Away \n", 5, stamp(TimestampShape::ActiveRange, 1, Some(3))).as_deref(),
            Ok("Away <2026-12-01>--<2026-12-03>\n")
        );
        assert_eq!(
            insert("Seen \n", 5, stamp(TimestampShape::Inactive, 4, None)).as_deref(),
            Ok("Seen [2026-12-04]\n")
        );
        // In a block of code it is the code's text, not an object.
        assert!(matches!(
            insert(
                "#+begin_src sh\nx\n#+end_src\n",
                16,
                stamp(TimestampShape::Active, 4, None)
            ),
            Err(OperationError::NotAllowedHere { .. })
        ));
        // It holds no text, so it never wraps.
        assert_eq!(
            wrap("a b c\n", "b", stamp(TimestampShape::Active, 4, None)),
            Err(OperationError::InvalidText)
        );
    }

    fn fragment(shape: LatexFragmentShape, body: &str) -> ObjectInput {
        ObjectInput::LatexFragment {
            shape,
            body: body.to_string(),
        }
    }

    #[test]
    fn a_latex_fragment_is_written_in_its_shape() {
        use LatexFragmentShape as S;
        assert_eq!(
            insert("So  holds.\n", 3, fragment(S::InlineParen, "x^2")).as_deref(),
            Ok("So \\(x^2\\) holds.\n")
        );
        // Empty, for the caret to go inside.
        assert_eq!(
            insert("So  holds.\n", 3, fragment(S::InlineParen, "")).as_deref(),
            Ok("So \\(\\) holds.\n")
        );
        assert_eq!(
            insert("So  holds.\n", 3, fragment(S::InlineDollar, "x")).as_deref(),
            Ok("So $x$ holds.\n")
        );
        assert_eq!(
            insert("* Why \n", 6, fragment(S::InlineParen, "\\sqrt{2}")).as_deref(),
            Ok("* Why \\(\\sqrt{2}\\)\n")
        );
        assert_eq!(
            insert("| a |\n", 3, fragment(S::InlineParen, "n")).as_deref(),
            Ok("| a\\(n\\) |\n")
        );
        // On a blank line it is a paragraph of its own.
        assert_eq!(
            insert(
                "Before\n\n\n\nAfter\n",
                8,
                fragment(S::DisplayBracket, "  ")
            )
            .as_deref(),
            Ok("Before\n\n\\[  \\]\n\nAfter\n")
        );
        assert_eq!(
            insert("A \n", 2, fragment(S::DisplayDollar, "a+b")).as_deref(),
            Ok("A $$a+b$$\n")
        );
        assert_eq!(
            insert("A \n", 2, fragment(S::Command, "\\frac{a}{b}")).as_deref(),
            Ok("A \\frac{a}{b}\n")
        );
        // What would not read back as a fragment there: `$` before a space,
        // a body holding the closer, a blank line inside.
        for (shape, body) in [
            (S::InlineDollar, "x "),
            (S::InlineParen, "a\\)b"),
            (S::DisplayBracket, "a\n\nb"),
            (S::Command, "plain"),
        ] {
            assert!(
                matches!(
                    insert("A  b\n", 2, fragment(shape, body)),
                    Err(OperationError::NotAllowedHere { .. })
                ),
                "{shape:?} {body:?}"
            );
        }
        // In a block of code it is the code's text, not an object.
        assert!(matches!(
            insert(
                "#+begin_src sh\nx\n#+end_src\n",
                16,
                fragment(S::InlineParen, "x")
            ),
            Err(OperationError::NotAllowedHere { .. })
        ));
    }

    #[test]
    fn wrapping_in_a_latex_fragment_makes_the_text_its_body() {
        use LatexFragmentShape as S;
        assert_eq!(
            wrap("Then n+1 more\n", "n+1", fragment(S::InlineParen, "")).as_deref(),
            Ok("Then \\(n+1\\) more\n")
        );
        // What the text held stops being objects: it is LaTeX now.
        assert_eq!(
            wrap(
                "Let a_1 and *b* be\n",
                "a_1 and *b*",
                fragment(S::InlineParen, "")
            )
            .as_deref(),
            Ok("Let \\(a_1 and *b*\\) be\n")
        );
        // The body comes from the text; a command has no delimiters to wrap.
        assert_eq!(
            wrap("a b c\n", "b", fragment(S::InlineParen, "x")),
            Err(OperationError::InvalidText)
        );
        assert_eq!(
            wrap("a b c\n", "b", fragment(S::Command, "")),
            Err(OperationError::InvalidText)
        );
        // A range across a link's edge.
        assert_eq!(
            wrap("a [[x][y z]] c\n", "z]] c", fragment(S::InlineParen, "")),
            Err(OperationError::CrossesObject)
        );
    }

    fn unwrap_fragment(src: &str) -> Result<String, OperationError> {
        let doc = parse(src);
        let node = doc
            .root()
            .descendants()
            .find_map(LatexFragment::cast)
            .expect("a fragment");
        let op = Operation::UnwrapObject {
            target: NodeRef::of(&node),
        };
        crate::compile(&doc, &op)?;
        Ok(compile_write(&doc, &op).1)
    }

    #[test]
    fn unwrap_a_latex_fragment_keeps_its_body() {
        assert_eq!(
            unwrap_fragment("So \\(n+1\\) holds.\n").as_deref(),
            Ok("So n+1 holds.\n")
        );
        assert_eq!(
            unwrap_fragment("So $x$ holds.\n").as_deref(),
            Ok("So x holds.\n")
        );
        assert_eq!(
            unwrap_fragment("A\n\\[\nx\n\\]\nB\n").as_deref(),
            Ok("A\n\nx\n\nB\n")
        );
        // A command is its body: nothing changes.
        assert_eq!(
            unwrap_fragment("A \\frac{a}{b} B\n").as_deref(),
            Ok("A \\frac{a}{b} B\n")
        );
    }
}
