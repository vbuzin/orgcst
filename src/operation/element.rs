//! Elements by Org's names: the lines a new element is written as, wrapping
//! a run of elements in a block, a drawer or a LaTeX environment, taking it
//! out again, renaming one, and turning a block or a LaTeX environment into
//! another.
//!
//! Every write is checked by a trial parse: the new text must read back as
//! the element it was written as, holding what it was given, and every
//! other node must read back as it did.

use std::borrow::Cow;

use crate::ast::holds_code;
use crate::ast::{
    AstNode, Block, BlockPart, Drawer, Element, ElementView, FootnoteDefinition, FootnotePart,
    HasParts, Keyword, LatexEnvironment, LatexEnvironmentPart, escape_code,
};
use crate::edit::{Edit, EditSet};
use crate::parser::grammar::forms::block::block_kind;
use crate::{Document, NodeRef, OperationError, OrgSyntaxKind, SyntaxNode, TextRange, TextSize};

/// An element to write, by Org's names. Text arguments are content: core
/// writes the markers and escapes what Org escapes.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ElementInput {
    /// A block, `#+begin_NAME PARAMETERS` ... `#+end_NAME`. Org's seven
    /// names (`src`, `example`, `export`, `comment`, `verse`, `quote`,
    /// `center`, in any case) are their own kinds; any other name is a
    /// special block. `parameters` is the rest of the begin line as written
    /// (a src block's language, switches and header arguments, an export
    /// block's backend), empty for none. `contents` is the body: in a src,
    /// example or export block it is code, and a line that would read as a
    /// heading or a keyword is escaped with a comma ([`escape_code`]); in the
    /// others it is Org text, written as it is.
    Block {
        /// The block's name, as written after `#+begin_`.
        name: String,
        /// The rest of the begin line.
        parameters: String,
        /// The body.
        contents: String,
    },
    /// A drawer, `:NAME:` ... `:END:`, holding Org text.
    Drawer {
        /// The name between the colons.
        name: String,
        /// The body.
        contents: String,
    },
    /// A plain list with one item per entry of `items`, each on one line:
    /// `- text`, or `1. text` numbered from one, with an empty check box
    /// (`- [ ] text`) when `checkbox` is set. An empty item is written as
    /// its bullet and a space.
    PlainList {
        /// Numbered (`1.`) rather than unordered (`-`).
        numbered: bool,
        /// Each item starts with an empty check box.
        checkbox: bool,
        /// Each item's text.
        items: Vec<String>,
    },
    /// A table, one line per row. Each column is padded with spaces to its
    /// widest cell, counted in characters, and a rule row spans the same
    /// widths (`|---+---|`).
    Table {
        /// The rows, in order.
        rows: Vec<TableRowInput>,
    },
    /// A horizontal rule, five dashes.
    HorizontalRule,
    /// A footnote definition, `[fn:LABEL] CONTENTS`, at the start of its
    /// line. The label is as [`ObjectInput::FootnoteReference`]'s;
    /// `contents` is Org text, empty for none, and must read back as the
    /// definition's own (no heading, no other definition, no two blank
    /// lines in a row, which would end it).
    ///
    /// [`ObjectInput::FootnoteReference`]: crate::ObjectInput::FootnoteReference
    FootnoteDefinition {
        /// The label, without `fn:`.
        label: String,
        /// The definition's text.
        contents: String,
    },
    /// A LaTeX environment, `\begin{NAME}` ... `\end{NAME}`, its body LaTeX
    /// written as it is: blank lines and all, as Org reads the body whole.
    /// `name` is LaTeX's (`equation*`, `align*`): letters, digits and `*`.
    /// A body holding its own end line does not read back and is refused.
    LatexEnvironment {
        /// The environment's name.
        name: String,
        /// The body.
        contents: String,
    },
}

/// A row of an [`ElementInput::Table`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum TableRowInput {
    /// A row of cells, each its text. A cell may not hold `|` or a line
    /// break.
    Cells(Vec<String>),
    /// A rule row.
    Rule,
    /// A row as a line of text gives it, its spaces at the ends left out
    /// and its leading `|` written when it has none, as
    /// `org-capture-place-table-line` writes a template: `a | b |` is
    /// written `| a | b |`. The line may not hold a line break.
    Line(String),
}

impl Document {
    /// The lines `element` is written as, ending with one `\n`, for a caller
    /// that places them itself.
    ///
    /// # Errors
    ///
    /// [`OperationError::InvalidText`] when the text would not read back as
    /// that element holding what it was given: a name that is empty or holds
    /// whitespace, Org text in a block or a drawer that would end it early or
    /// hold a heading, an item or a cell with a line break, a cell with `|`,
    /// a table with no rows or a list with no items.
    pub fn element_lines(&self, element: &ElementInput) -> Result<String, OperationError> {
        let text = render(element, "")?;
        let doc = crate::parse_with(&text, self.config());
        let section = doc
            .root()
            .children()
            .find(|n| n.kind() == OrgSyntaxKind::SECTION);
        let mut elements = section
            .iter()
            .flat_map(SyntaxNode::children)
            .filter(|n| n.kind() != OrgSyntaxKind::AFFILIATED_KEYWORDS);
        let (Some(only), None) = (elements.next(), elements.next()) else {
            return Err(OperationError::InvalidText);
        };
        if only.text_range() != TextRange::up_to(TextSize::of(text.as_str()))
            || !reads_as(&doc, &only, element)
        {
            return Err(OperationError::InvalidText);
        }
        Ok(text)
    }
}

/// Whether `node` is the element `input` describes, holding what it was
/// given.
pub(super) fn reads_as(doc: &Document, node: &SyntaxNode, input: &ElementInput) -> bool {
    match input {
        ElementInput::Block { name, contents, .. } => {
            let kind = block_kind(name, false);
            node.kind() == kind
                && named(node, name)
                && (holds_code(kind) || !holds_heading(doc, contents))
                && Block::cast(node.clone()).is_some_and(|b| body_text(doc, &b) == ended(contents))
        }
        ElementInput::Drawer { name, contents } => {
            named(node, name)
                && !holds_heading(doc, contents)
                && Drawer::cast(node.clone())
                    .is_some_and(|d| doc.slice(d.body_range()) == ended(contents))
        }
        ElementInput::PlainList { items, .. } => {
            node.kind() == OrgSyntaxKind::PLAIN_LIST
                && node
                    .children()
                    .filter(|n| n.kind() == OrgSyntaxKind::ITEM)
                    .count()
                    == items.len()
        }
        ElementInput::Table { rows } => {
            node.kind() == OrgSyntaxKind::TABLE
                && node
                    .children()
                    .filter(|n| {
                        matches!(
                            n.kind(),
                            OrgSyntaxKind::TABLE_ROW | OrgSyntaxKind::TABLE_RULE_ROW
                        )
                    })
                    .count()
                    == rows.len()
        }
        ElementInput::HorizontalRule => node.kind() == OrgSyntaxKind::HORIZONTAL_RULE,
        ElementInput::LatexEnvironment { name, contents } => LatexEnvironment::cast(node.clone())
            .is_some_and(|env| {
                env.part_range(LatexEnvironmentPart::Name)
                    .is_some_and(|r| doc.slice(r) == name)
                    && env
                        .part_range(LatexEnvironmentPart::Body)
                        .is_some_and(|r| doc.slice(r) == ended(contents))
            }),
        ElementInput::FootnoteDefinition { label, contents } => {
            FootnoteDefinition::cast(node.clone()).is_some_and(|d| {
                d.part_content_range(FootnotePart::Label)
                    .is_some_and(|r| doc.slice(r) == label)
                    && doc.slice(d.content_range()).trim_end() == contents.trim_end()
            })
        }
    }
}

/// A block's body as given to [`ElementInput::Block`]: code unescaped, Org
/// text as written.
fn body_text(doc: &Document, block: &Block) -> String {
    block
        .value()
        .unwrap_or_else(|| doc.slice(block.interior_range()).to_owned())
}

/// Whether Org text, read on its own, holds a heading, which no block or
/// drawer may hold.
fn holds_heading(doc: &Document, text: &str) -> bool {
    crate::parse_with(text, doc.config())
        .root()
        .children()
        .any(|n| n.kind() == OrgSyntaxKind::OUTLINE)
}

/// `s` ending with a line break, unless it is empty.
fn ended(s: &str) -> Cow<'_, str> {
    if s.is_empty() || s.ends_with('\n') {
        Cow::Borrowed(s)
    } else {
        Cow::Owned(format!("{s}\n"))
    }
}

/// The text of `element`, each marker line indented by `indent`.
pub(super) fn render(element: &ElementInput, indent: &str) -> Result<String, OperationError> {
    match element {
        ElementInput::Block {
            name,
            parameters,
            contents,
        } => {
            let (open, close) = block_markers(name, parameters, indent);
            Ok(format!(
                "{open}{}{close}\n",
                block_body(block_kind(name, false), contents)
            ))
        }
        ElementInput::Drawer { name, contents } => {
            let (open, close) = drawer_markers(name, indent);
            Ok(format!("{open}{}{close}\n", ended(contents)))
        }
        ElementInput::PlainList {
            numbered,
            checkbox,
            items,
        } => {
            if items.is_empty() {
                return Err(OperationError::InvalidText);
            }
            let mut out = String::new();
            for (n, item) in items.iter().enumerate() {
                if item.contains(['\n', '\r']) {
                    return Err(OperationError::InvalidText);
                }
                out.push_str(indent);
                if *numbered {
                    out.push_str(&(n + 1).to_string());
                    out.push_str(". ");
                } else {
                    out.push_str("- ");
                }
                if *checkbox {
                    out.push_str("[ ] ");
                }
                out.push_str(item);
                out.push('\n');
            }
            Ok(out)
        }
        ElementInput::Table { rows } => render_table(rows, indent),
        ElementInput::HorizontalRule => Ok(format!("{indent}-----\n")),
        ElementInput::LatexEnvironment { name, contents } => {
            let (open, close) = latex_markers(name, indent)?;
            Ok(format!("{open}{}{close}\n", ended(contents)))
        }
        ElementInput::FootnoteDefinition { label, contents } => {
            if !super::insert::is_footnote_label(label) || !indent.is_empty() {
                return Err(OperationError::InvalidText);
            }
            Ok(if contents.is_empty() {
                format!("[fn:{label}] \n")
            } else {
                format!("[fn:{label}] {}", ended(contents))
            })
        }
    }
}

/// A block's body as written: code escaped, Org text as it is, ending with
/// a line break unless empty.
fn block_body(kind: OrgSyntaxKind, contents: &str) -> String {
    let contents = ended(contents);
    if holds_code(kind) {
        escape_code(&contents).into_owned()
    } else {
        contents.into_owned()
    }
}

/// A block's begin line, with its line break, and its end line, without.
/// Whether they read back as that block is the caller's trial.
fn block_markers(name: &str, parameters: &str, indent: &str) -> (String, String) {
    let parameters = parameters.trim();
    let open = if parameters.is_empty() {
        format!("{indent}#+begin_{name}\n")
    } else {
        format!("{indent}#+begin_{name} {parameters}\n")
    };
    (open, format!("{indent}#+end_{name}"))
}

/// A drawer's opener line, with its line break, and its `:END:` line,
/// without. Whether they read back as that drawer is the caller's trial.
fn drawer_markers(name: &str, indent: &str) -> (String, String) {
    (format!("{indent}:{name}:\n"), format!("{indent}:END:"))
}

/// A LaTeX environment's begin line, with its line break, and its end line,
/// without. `name` is LaTeX's: letters, digits and `*`.
fn latex_markers(name: &str, indent: &str) -> Result<(String, String), OperationError> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '*') {
        return Err(OperationError::InvalidText);
    }
    Ok((
        format!("{indent}\\begin{{{name}}}\n"),
        format!("{indent}\\end{{{name}}}"),
    ))
}

/// Whether `node` is a block or drawer named `name` as written: Org's own
/// block names compare without case, as the parser reads them.
fn named(node: &SyntaxNode, name: &str) -> bool {
    if let Some(d) = Drawer::cast(node.clone()) {
        return d.name() == name;
    }
    Block::cast(node.clone()).is_some_and(|b| {
        let read = b.block_name();
        if b.kind() == crate::BlockKind::Special {
            read == name
        } else {
            read.eq_ignore_ascii_case(name)
        }
    })
}

/// Refuse a name that would not be written back as a block or drawer of
/// that name, by the same trial as [`Document::element_lines`].
fn check_written(doc: &Document, element: &ElementInput) -> Result<(), OperationError> {
    let empty = match element {
        ElementInput::Block {
            name, parameters, ..
        } => ElementInput::Block {
            name: name.clone(),
            parameters: parameters.clone(),
            contents: String::new(),
        },
        ElementInput::Drawer { name, .. } => ElementInput::Drawer {
            name: name.clone(),
            contents: String::new(),
        },
        ElementInput::LatexEnvironment { name, .. } => ElementInput::LatexEnvironment {
            name: name.clone(),
            contents: String::new(),
        },
        _ => return Err(OperationError::InvalidText),
    };
    doc.element_lines(&empty).map(|_| ())
}

fn render_table(rows: &[TableRowInput], indent: &str) -> Result<String, OperationError> {
    if rows.is_empty() {
        return Err(OperationError::InvalidText);
    }
    let mut widths: Vec<usize> = Vec::new();
    for row in rows {
        if let TableRowInput::Cells(cells) = row {
            for (i, cell) in cells.iter().enumerate() {
                if cell.contains(['|', '\n', '\r']) {
                    return Err(OperationError::InvalidText);
                }
                let width = cell.trim().chars().count().max(1);
                match widths.get_mut(i) {
                    Some(w) => *w = (*w).max(width),
                    None => widths.push(width),
                }
            }
        }
    }
    if widths.is_empty() {
        widths.push(1);
    }
    let mut out = String::new();
    for row in rows {
        out.push_str(indent);
        match row {
            TableRowInput::Cells(cells) => {
                out.push('|');
                for (i, width) in widths.iter().enumerate() {
                    let cell = cells.get(i).map_or("", |c| c.trim());
                    let pad = width - cell.chars().count();
                    out.push(' ');
                    out.push_str(cell);
                    out.push_str(&" ".repeat(pad));
                    out.push_str(" |");
                }
            }
            TableRowInput::Rule => {
                out.push('|');
                let dashes: Vec<String> = widths.iter().map(|w| "-".repeat(w + 2)).collect();
                out.push_str(&dashes.join("+"));
                out.push('|');
            }
            TableRowInput::Line(line) => out.push_str(&super::tables::table_line(line)?),
        }
        out.push('\n');
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Wrap, unwrap, rename
// ---------------------------------------------------------------------------

/// The kinds [`crate::Operation::UnwrapElement`] and
/// [`crate::Operation::SetElementName`] accept.
const NAMED_KINDS: &[OrgSyntaxKind] = &[
    OrgSyntaxKind::SRC_BLOCK,
    OrgSyntaxKind::EXAMPLE_BLOCK,
    OrgSyntaxKind::EXPORT_BLOCK,
    OrgSyntaxKind::COMMENT_BLOCK,
    OrgSyntaxKind::VERSE_BLOCK,
    OrgSyntaxKind::QUOTE_BLOCK,
    OrgSyntaxKind::CENTER_BLOCK,
    OrgSyntaxKind::SPECIAL_BLOCK,
    OrgSyntaxKind::DRAWER,
];

pub(super) fn compile_wrap_in_element(
    doc: &Document,
    range: TextRange,
    element: &ElementInput,
) -> Result<EditSet, OperationError> {
    let (first, last) = element_run(doc, range)?;
    check_written(doc, element)?;
    let start = range.start();
    // Blank lines after the run stay after the new element.
    let end = content_end(doc, &last);
    let indent = line_indent(doc, first.full_range().start());
    let text = doc.slice(TextRange::new(start, end));
    let at_eof = !text.ends_with('\n');
    let (open, close, body, kind) = match element {
        ElementInput::Block {
            name,
            parameters,
            contents,
        } if contents.is_empty() => {
            let (open, close) = block_markers(name, parameters, indent);
            let kind = block_kind(name, false);
            let body = if holds_code(kind) {
                escape_code(text)
            } else {
                Cow::Borrowed(text)
            };
            (open, close, body, kind)
        }
        ElementInput::Drawer { name, contents } if contents.is_empty() => {
            let (open, close) = drawer_markers(name, indent);
            (open, close, Cow::Borrowed(text), OrgSyntaxKind::DRAWER)
        }
        // LaTeX holds the run as written.
        ElementInput::LatexEnvironment { name, contents } if contents.is_empty() => {
            let (open, close) = latex_markers(name, indent)?;
            (
                open,
                close,
                Cow::Borrowed(text),
                OrgSyntaxKind::LATEX_ENVIRONMENT,
            )
        }
        _ => return Err(OperationError::InvalidText),
    };
    let close = if at_eof {
        format!("\n{close}")
    } else {
        format!("{close}\n")
    };
    let edits = match body {
        Cow::Borrowed(_) => vec![
            Edit {
                range: TextRange::empty(start),
                replacement: open.clone(),
            },
            Edit {
                range: TextRange::empty(end),
                replacement: close.clone(),
            },
        ],
        Cow::Owned(ref escaped) => vec![Edit {
            range: TextRange::new(start, end),
            replacement: format!("{open}{escaped}{close}"),
        }],
    };
    let set = EditSet::new(doc.source(), edits)?;
    let written =
        TextSize::of(open.as_str()) + TextSize::of(body.as_ref()) + TextSize::of(close.as_str());
    let refused = OperationError::NotAllowedHere {
        kind,
        scope: first
            .syntax()
            .parent()
            .map_or(OrgSyntaxKind::DOCUMENT, |p| p.kind()),
    };
    let next = doc.apply(&set);
    let Some(new) = next
        .root()
        .descendants()
        .find(|n| n.kind() == kind && n.text_range().start() == start)
    else {
        return Err(refused);
    };
    let holds = held(&next, &new) == ended(text);
    let wrapped = TextRange::at(start, written);
    if !holds
        || !new.text_range().contains_range(wrapped)
        || !keeps_inside(
            doc,
            TextRange::new(start, last.full_range().end()),
            false,
            &new,
        )
        || !same_outside(
            doc,
            &first,
            TextRange::new(start, last.full_range().end()),
            &next,
            &new,
        )
    {
        return Err(refused);
    }
    Ok(set)
}

pub(super) fn compile_extend_element(
    doc: &Document,
    target: NodeRef,
) -> Result<EditSet, OperationError> {
    let node = resolve_named(doc, target)?;
    let next = Element::cast(node.clone())
        .and_then(|e| e.next_element())
        .ok_or(OperationError::InvalidOffset)?;
    let (_, body, close) = element_lines(doc, &node);
    // The end line moves past the next element; blank lines after that
    // element stay after the block.
    let start = next.full_range().start();
    let end = content_end(doc, &next);
    let taken = doc.slice(TextRange::new(start, end));
    let gap = doc.slice(TextRange::new(close.end(), start));
    // Only what changes is edited, so every offset in the text taken in
    // maps to where it now is: the end line goes, code is escaped where
    // its lines need it, and the end line comes back after the element,
    // on a line of its own.
    let mut edits = vec![Edit {
        range: close,
        replacement: String::new(),
    }];
    if holds_code(node.kind()) {
        edits.extend(inserted(taken, &escape_code(taken)).map(|(at, text)| Edit {
            range: TextRange::empty(start + TextSize::from(at as u32)),
            replacement: text.to_owned(),
        }));
    }
    let line_break = if taken.ends_with('\n') { "" } else { "\n" };
    edits.push(Edit {
        range: TextRange::empty(end),
        replacement: format!(
            "{line_break}{}\n",
            doc.slice(close).trim_end_matches(['\n', '\r'])
        ),
    });
    let set = EditSet::new(doc.source(), edits)?;
    let code = holds_code(node.kind());
    let next_doc = doc.apply(&set);
    let refused = OperationError::NotAllowedHere {
        kind: node.kind(),
        scope: node.parent().map_or(OrgSyntaxKind::DOCUMENT, |p| p.kind()),
    };
    let grown = next_doc
        .root()
        .descendants()
        .find(|n| n.kind() == node.kind() && n.text_range().start() == node.text_range().start())
        .ok_or_else(|| refused.clone())?;
    let old_body = match Block::cast(node.clone()) {
        Some(b) => body_text(doc, &b),
        None => doc.slice(body).to_owned(),
    };
    let new_body = match Block::cast(grown.clone()) {
        Some(b) => body_text(&next_doc, &b),
        None => Drawer::cast(grown.clone())
            .map_or_else(String::new, |d| next_doc.slice(d.body_range()).to_owned()),
    };
    let want = format!("{old_body}{gap}{}", ended(taken));
    if new_body != want || (!code && holds_heading(doc, taken)) {
        return Err(refused);
    }
    Ok(set)
}

pub(super) fn compile_unwrap_element(
    doc: &Document,
    target: NodeRef,
) -> Result<EditSet, OperationError> {
    let node = target.resolve(doc).ok_or(OperationError::StaleTarget)?;
    let node = if node.kind() == OrgSyntaxKind::LATEX_ENVIRONMENT {
        node
    } else {
        resolve_named(doc, target)?
    };
    let (open, _, close) = element_lines(doc, &node);
    let edits = match Block::cast(node.clone()) {
        Some(block) if holds_code(block.syntax().kind()) => vec![Edit {
            range: TextRange::new(open.start(), close.end()),
            replacement: body_text(doc, &block),
        }],
        _ => vec![
            Edit {
                range: open,
                replacement: String::new(),
            },
            Edit {
                range: close,
                replacement: String::new(),
            },
        ],
    };
    Ok(EditSet::new(doc.source(), edits)?)
}

pub(super) fn compile_set_element_name(
    doc: &Document,
    target: NodeRef,
    name: &str,
) -> Result<EditSet, OperationError> {
    let node = resolve_named(doc, target)?;
    let from = node.kind();
    let (to, edits) = if from == OrgSyntaxKind::DRAWER {
        check_written(
            doc,
            &ElementInput::Drawer {
                name: name.to_owned(),
                contents: String::new(),
            },
        )?;
        let drawer = Drawer::cast(node.clone()).expect("grammar: DRAWER kind always casts");
        let range = drawer.name_node().text_range();
        if doc.slice(range) == name {
            return Ok(super::empty_edit_set(doc.source()));
        }
        (
            OrgSyntaxKind::DRAWER,
            vec![Edit {
                range,
                replacement: name.to_owned(),
            }],
        )
    } else {
        check_written(
            doc,
            &ElementInput::Block {
                name: name.to_owned(),
                parameters: String::new(),
                contents: String::new(),
            },
        )?;
        let to = block_kind(name, false);
        let (begin, end) = block_name_ranges(doc, &node);
        let mut edits = vec![Edit {
            range: begin,
            replacement: name.to_owned(),
        }];
        if holds_code(from) != holds_code(to) {
            let block = Block::cast(node.clone()).expect("grammar: block kind always casts");
            let (_, body, _) = element_lines(doc, &node);
            let text = body_text(doc, &block);
            let rewritten = if holds_code(to) {
                escape_code(&text).into_owned()
            } else if holds_heading(doc, &text) {
                return Err(OperationError::NotAllowedHere {
                    kind: to,
                    scope: node.parent().map_or(OrgSyntaxKind::DOCUMENT, |p| p.kind()),
                });
            } else {
                text
            };
            if rewritten != doc.slice(body) {
                edits.push(Edit {
                    range: body,
                    replacement: rewritten,
                });
            }
        }
        edits.push(Edit {
            range: end,
            replacement: name.to_owned(),
        });
        if doc.slice(begin) == name && doc.slice(end) == name && edits.len() == 2 {
            return Ok(super::empty_edit_set(doc.source()));
        }
        (to, edits)
    };
    let set = EditSet::new(doc.source(), edits)?;
    let next = doc.apply(&set);
    let start = node.text_range().start();
    let renamed = next
        .root()
        .descendants()
        .find(|n| n.kind() == to && n.text_range().start() == start);
    let refused = OperationError::NotAllowedHere {
        kind: to,
        scope: node.parent().map_or(OrgSyntaxKind::DOCUMENT, |p| p.kind()),
    };
    let Some(renamed) = renamed else {
        return Err(refused);
    };
    let (_, body, _) = element_lines(doc, &node);
    if !keeps_inside(doc, body, is_opaque(from), &renamed) {
        return Err(refused);
    }
    Ok(set)
}

/// The kinds [`crate::Operation::ConvertElement`] turns into one another.
const CONVERTIBLE_KINDS: &[OrgSyntaxKind] = &[
    OrgSyntaxKind::SRC_BLOCK,
    OrgSyntaxKind::EXAMPLE_BLOCK,
    OrgSyntaxKind::EXPORT_BLOCK,
    OrgSyntaxKind::COMMENT_BLOCK,
    OrgSyntaxKind::VERSE_BLOCK,
    OrgSyntaxKind::QUOTE_BLOCK,
    OrgSyntaxKind::CENTER_BLOCK,
    OrgSyntaxKind::SPECIAL_BLOCK,
    OrgSyntaxKind::LATEX_ENVIRONMENT,
];

pub(super) fn compile_convert_element(
    doc: &Document,
    target: NodeRef,
    element: &ElementInput,
) -> Result<EditSet, OperationError> {
    let node = target.resolve(doc).ok_or(OperationError::StaleTarget)?;
    let from = node.kind();
    if !CONVERTIBLE_KINDS.contains(&from) {
        return Err(OperationError::WrongKind {
            expected: CONVERTIBLE_KINDS,
            actual: from,
        });
    }
    let text = held(doc, &node);
    let (open, body, close) = element_lines(doc, &node);
    let indent = line_indent(doc, node.text_range().start());
    let (begin, end, to, input) = match element {
        ElementInput::Block {
            name,
            parameters,
            contents,
        } if contents.is_empty() => {
            check_written(doc, element)?;
            let (begin, end) = block_markers(name, parameters, indent);
            let input = ElementInput::Block {
                name: name.clone(),
                parameters: parameters.clone(),
                contents: text.clone(),
            };
            (begin, end, block_kind(name, false), input)
        }
        ElementInput::LatexEnvironment { name, contents } if contents.is_empty() => {
            let (begin, end) = latex_markers(name, indent)?;
            let input = ElementInput::LatexEnvironment {
                name: name.clone(),
                contents: text.clone(),
            };
            (begin, end, OrgSyntaxKind::LATEX_ENVIRONMENT, input)
        }
        _ => return Err(OperationError::InvalidText),
    };
    // Only what changes is edited, so an offset in a body kept as it was
    // maps to where it now is.
    let line_break = if doc.slice(close).ends_with('\n') {
        "\n"
    } else {
        ""
    };
    let mut edits = vec![Edit {
        range: open,
        replacement: begin,
    }];
    let rewritten = if holds_code(to) {
        escape_code(&text).into_owned()
    } else {
        text
    };
    if rewritten != doc.slice(body) {
        edits.push(Edit {
            range: body,
            replacement: rewritten,
        });
    }
    edits.push(Edit {
        range: close,
        replacement: format!("{end}{line_break}"),
    });
    let set = EditSet::new(doc.source(), edits)?;
    let next = doc.apply(&set);
    let start = node.text_range().start();
    let refused = OperationError::NotAllowedHere {
        kind: to,
        scope: node.parent().map_or(OrgSyntaxKind::DOCUMENT, |p| p.kind()),
    };
    let Some(new) = next
        .root()
        .descendants()
        .find(|n| n.kind() == to && n.text_range().start() == start)
    else {
        return Err(refused);
    };
    if !reads_as(&next, &new, &input)
        || !keeps_inside(doc, body, holds_literal(from), &new)
        || !same_outside(
            doc,
            &Element::cast(node.clone()).ok_or_else(|| refused.clone())?,
            node.text_range(),
            &next,
            &new,
        )
    {
        return Err(refused);
    }
    Ok(set)
}

/// The kinds of block whose body is code.
const CODE_KINDS: &[OrgSyntaxKind] = &[
    OrgSyntaxKind::SRC_BLOCK,
    OrgSyntaxKind::EXAMPLE_BLOCK,
    OrgSyntaxKind::EXPORT_BLOCK,
];

pub(super) fn compile_replace_code(
    doc: &Document,
    target: NodeRef,
    range: TextRange,
    replacement: &str,
) -> Result<EditSet, OperationError> {
    let node = target.resolve(doc).ok_or(OperationError::StaleTarget)?;
    if !CODE_KINDS.contains(&node.kind()) {
        return Err(OperationError::WrongKind {
            expected: CODE_KINDS,
            actual: node.kind(),
        });
    }
    let block = Block::cast(node.clone()).expect("grammar: code kinds are blocks");
    let interior = block.interior_range();
    if !interior.contains_range(range) {
        return Err(OperationError::InvalidOffset);
    }
    let src = doc.source();
    // The lines the edit touches: from the start of the first to the end of
    // the line `range` ends on, its line break included.
    let first = usize::from(interior.start()).max(
        src[..usize::from(range.start())]
            .rfind('\n')
            .map_or(0, |i| i + 1),
    );
    let last =
        usize::from(line_end(src, usize::from(range.end()))).min(usize::from(interior.end()));
    let old = &src[first..last];
    let joined = format!(
        "{}{}{}",
        &src[first..usize::from(range.start())],
        replacement,
        &src[usize::from(range.end())..last]
    );
    let new = crate::ast::escape_bare_code(&joined);
    if last == usize::from(interior.end()) && !new.is_empty() && !new.ends_with(['\n', '\r']) {
        return Err(OperationError::NotAllowedHere {
            kind: node.kind(),
            scope: node.parent().map_or(OrgSyntaxKind::DOCUMENT, |p| p.kind()),
        });
    }
    if new == old {
        return Ok(super::empty_edit_set(src));
    }
    // One edit over what differs, so offsets outside it map through.
    let head = common_prefix(old, &new);
    let tail = common_suffix(&old[head..], &new[head..]);
    let edit = Edit {
        range: TextRange::new(
            TextSize::from((first + head) as u32),
            TextSize::from((last - tail) as u32),
        ),
        replacement: new[head..new.len() - tail].to_owned(),
    };
    let set = EditSet::new(src, vec![edit])?;
    let delta =
        i64::try_from(new.len()).unwrap_or(i64::MAX) - i64::try_from(old.len()).unwrap_or(i64::MAX);
    reads_back_as_block(doc, &node, &set, delta)?;
    Ok(set)
}

pub(super) fn compile_set_block_data(
    doc: &Document,
    target: NodeRef,
    data: &str,
) -> Result<EditSet, OperationError> {
    let node = resolve_named(doc, target)?;
    if node.kind() == OrgSyntaxKind::DRAWER || node.kind() == OrgSyntaxKind::DYNAMIC_BLOCK {
        return Err(OperationError::WrongKind {
            expected: NAMED_KINDS,
            actual: node.kind(),
        });
    }
    if data.contains(['\n', '\r']) {
        return Err(OperationError::InvalidText);
    }
    let (name, _) = block_name_ranges(doc, &node);
    let src = doc.source();
    let line = &src[usize::from(name.end())..];
    let end = name.end() + TextSize::from(line.find(['\n', '\r']).unwrap_or(line.len()) as u32);
    let data = data.trim();
    let written = if data.is_empty() {
        String::new()
    } else {
        format!(" {data}")
    };
    let range = TextRange::new(name.end(), end);
    if doc.slice(range) == written {
        return Ok(super::empty_edit_set(src));
    }
    let set = EditSet::new(
        src,
        vec![Edit {
            range,
            replacement: written.clone(),
        }],
    )?;
    let delta =
        i64::try_from(written.len()).unwrap_or(i64::MAX) - i64::from(u32::from(range.len()));
    let next = reads_back_as_block(doc, &node, &set, delta)?;
    let start = node.text_range().start();
    let reread = next
        .root()
        .descendants()
        .filter_map(Block::cast)
        .find(|b| b.syntax().text_range().start() == start);
    let begin_rest = |d: &Document, b: &Block| {
        let (n, _) = block_name_ranges(d, b.syntax());
        let l = &d.source()[usize::from(n.end())..];
        l[..l.find(['\n', '\r']).unwrap_or(l.len())]
            .trim()
            .to_owned()
    };
    match reread {
        Some(b) if begin_rest(&next, &b) == data => Ok(set),
        _ => Err(OperationError::NotAllowedHere {
            kind: node.kind(),
            scope: node.parent().map_or(OrgSyntaxKind::DOCUMENT, |p| p.kind()),
        }),
    }
}

pub(super) fn compile_set_attribute(
    doc: &Document,
    target: NodeRef,
    backend: &str,
    key: &str,
    value: Option<&str>,
) -> Result<EditSet, OperationError> {
    let element = affiliating(doc, target)?;
    if backend.is_empty()
        || !backend
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(OperationError::InvalidKeyword);
    }
    let lines: Vec<Keyword> = element
        .affiliated()
        .map_or_default(|run| run.attrs_of(backend).collect());
    let line = lines.last().cloned();
    let old = line
        .as_ref()
        .map_or("", |kw| doc.slice(kw.value().content_range()));
    let new =
        crate::writer::set_argument(old, key, value).map_err(|_| OperationError::InvalidText)?;
    // The key leaves every earlier line, so it has one value: the last
    // line's, where it is written.
    let mut earlier = Vec::new();
    for kw in lines.iter().take(lines.len().saturating_sub(1)) {
        let was = doc.slice(kw.value().content_range());
        let now =
            crate::writer::set_argument(was, key, None).map_err(|_| OperationError::InvalidText)?;
        if now == was {
            continue;
        }
        earlier.push(if now.trim().is_empty() {
            line_removal(doc.source(), kw)
        } else {
            Edit {
                range: kw.value().content_range(),
                replacement: now,
            }
        });
    }
    if new == old && earlier.is_empty() {
        return Ok(super::empty_edit_set(doc.source()));
    }
    let written = (!new.trim().is_empty()).then_some(new.as_str());
    let last = if new == old {
        super::empty_edit_set(doc.source())
    } else {
        write_affiliated(doc, &element, &format!("ATTR_{backend}"), line, written)?
    };
    let mut edits = earlier;
    edits.extend(last.edits().iter().cloned());
    let set = EditSet::new(doc.source(), edits)?;
    let holds = |e: &Element, next: &Document| {
        let args = e
            .affiliated()
            .and_then(|run| run.attr(backend))
            .map_or_else(String::new, |kw| {
                next.slice(kw.value().content_range()).to_owned()
            });
        let found = crate::settings::babel_arguments(&args)
            .into_iter()
            .rev()
            .find(|a| &args[a.key.clone()] == key)
            .map(|a| a.value);
        found.as_deref() == value
    };
    reads_back_affiliated(doc, &element, set, holds)
}

pub(super) fn compile_set_affiliated(
    doc: &Document,
    target: NodeRef,
    key: &str,
    value: Option<&str>,
) -> Result<EditSet, OperationError> {
    let element = affiliating(doc, target)?;
    if key.is_empty()
        || key.contains(|c: char| c.is_whitespace() || c == ':')
        || value.is_some_and(|v| v.contains(['\n', '\r']))
    {
        return Err(OperationError::InvalidKeyword);
    }
    let lines: Vec<Keyword> = element
        .affiliated()
        .map_or_default(|run| run.by_key(key).collect());
    let set = if let Some(v) = value {
        let last = lines.last().cloned();
        if last
            .as_ref()
            .is_some_and(|kw| doc.slice(kw.value().content_range()) == v)
        {
            return Ok(super::empty_edit_set(doc.source()));
        }
        write_affiliated(doc, &element, key, last, Some(v))?
    } else {
        if lines.is_empty() {
            return Ok(super::empty_edit_set(doc.source()));
        }
        let src = doc.source();
        let edits = lines.iter().map(|kw| line_removal(src, kw)).collect();
        EditSet::new(src, edits)?
    };
    let holds = |e: &Element, next: &Document| {
        let last = e.affiliated().and_then(|run| {
            run.by_key(key)
                .last()
                .map(|kw| next.slice(kw.value().content_range()).to_owned())
        });
        last.as_deref() == value
    };
    reads_back_affiliated(doc, &element, set, holds)
}

/// The element `target` names, refused when it is no element (only an
/// element takes affiliated keywords).
fn affiliating(doc: &Document, target: NodeRef) -> Result<Element, OperationError> {
    let node = target.resolve(doc).ok_or(OperationError::StaleTarget)?;
    Element::cast(node.clone()).ok_or(OperationError::WrongKind {
        expected: &[],
        actual: node.kind(),
    })
}

/// `line`, or a new one written as `element`'s last affiliated keyword,
/// given `value`; `line` removed with its line break when `value` is
/// `None`.
fn write_affiliated(
    doc: &Document,
    element: &Element,
    key: &str,
    line: Option<Keyword>,
    value: Option<&str>,
) -> Result<EditSet, OperationError> {
    let src = doc.source();
    let edit = match (line, value) {
        (Some(kw), Some(v)) => {
            return super::compile(
                doc,
                &crate::Operation::SetKeyword {
                    target: NodeRef::of(&kw),
                    value: v.to_owned(),
                },
            );
        }
        (Some(kw), None) => line_removal(src, &kw),
        (None, Some(v)) => {
            let at = element.syntax().text_range().start();
            Edit {
                range: TextRange::empty(at),
                replacement: format!("{}#+{key}: {v}\n", line_indent(doc, at)),
            }
        }
        (None, None) => return Ok(super::empty_edit_set(src)),
    };
    Ok(EditSet::new(src, vec![edit])?)
}

/// The edit that removes the keyword line `kw`, its line break with it.
fn line_removal(src: &str, kw: &Keyword) -> Edit {
    let start = kw.syntax().text_range().start();
    let content = kw.value().content_range();
    Edit {
        range: TextRange::new(start, line_end(src, usize::from(content.end()))),
        replacement: String::new(),
    }
}

/// `set` when the element it was compiled for still reads back after it,
/// from where it moved, and `holds` of it; else refused.
fn reads_back_affiliated(
    doc: &Document,
    element: &Element,
    set: EditSet,
    holds: impl Fn(&Element, &Document) -> bool,
) -> Result<EditSet, OperationError> {
    let node = element.syntax();
    let next = doc.apply(&set);
    let kind = node.kind();
    let moved = set.map_offset(node.text_range().start(), crate::Bias::Right);
    let written = next
        .root()
        .descendants()
        .filter_map(Element::cast)
        .find(|e| e.syntax().kind() == kind && e.syntax().text_range().start() == moved);
    match written {
        Some(e) if holds(&e, &next) => Ok(set),
        _ => Err(OperationError::NotAllowedHere {
            kind,
            scope: node.parent().map_or(OrgSyntaxKind::DOCUMENT, |p| p.kind()),
        }),
    }
}

/// The document after `set`, when the block `node` still reads back there
/// as a block of its kind, from the same start, `delta` bytes longer.
fn reads_back_as_block(
    doc: &Document,
    node: &SyntaxNode,
    set: &EditSet,
    delta: i64,
) -> Result<Document, OperationError> {
    let next = doc.apply(set);
    let range = node.text_range();
    let end = i64::from(u32::from(range.end())) + delta;
    let same = next.root().descendants().any(|n| {
        n.kind() == node.kind()
            && n.text_range().start() == range.start()
            && i64::from(u32::from(n.text_range().end())) == end
    });
    if same {
        Ok(next)
    } else {
        Err(OperationError::NotAllowedHere {
            kind: node.kind(),
            scope: node.parent().map_or(OrgSyntaxKind::DOCUMENT, |p| p.kind()),
        })
    }
}

/// The length of the longest common prefix of `a` and `b`, at a character
/// boundary of both.
fn common_prefix(a: &str, b: &str) -> usize {
    let mut n = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    while !a.is_char_boundary(n) || !b.is_char_boundary(n) {
        n -= 1;
    }
    n
}

/// The length of the longest common suffix of `a` and `b`, at a character
/// boundary of both.
fn common_suffix(a: &str, b: &str) -> usize {
    let mut n = a
        .bytes()
        .rev()
        .zip(b.bytes().rev())
        .take_while(|(x, y)| x == y)
        .count();
    while !a.is_char_boundary(a.len() - n) || !b.is_char_boundary(b.len() - n) {
        n -= 1;
    }
    n
}

/// Whether the text a block now holds keeps the structure it had in
/// `range` of `doc`: the same elements and objects, but for the paragraphs
/// a verse block's lines do not make. A block that holds code keeps
/// whatever it was given as its text, and text that was code (`from_code`)
/// is read as Org once it is out, so neither is compared.
fn keeps_inside(doc: &Document, range: TextRange, from_code: bool, block: &SyntaxNode) -> bool {
    if from_code || holds_literal(block.kind()) {
        return true;
    }
    // The nodes in `within` under `root`, the paragraphs left out, from the
    // elements down: never `root` itself, nor a node holding the range.
    let inner = |root: &SyntaxNode, within: TextRange| {
        root.descendants()
            .filter(|n| n != root && within.contains_range(n.text_range()))
            .filter(|n| !n.text_range().is_empty() && n.kind() != OrgSyntaxKind::PARAGRAPH)
            .map(|n| n.kind())
            .collect::<Vec<_>>()
    };
    let body = match Block::cast(block.clone()) {
        Some(b) => b.interior_range(),
        None => Drawer::cast(block.clone()).map_or(block.text_range(), |d| d.body_range()),
    };
    inner(&container_of(doc, range), range) == inner(block, body)
}

/// The innermost node whose elements tile `range`: the one holding it that
/// is not an element inside it.
fn container_of(doc: &Document, range: TextRange) -> SyntaxNode {
    let mut node = doc.root().clone();
    'down: loop {
        for child in node.children() {
            let r = child.text_range();
            if r.contains_range(range)
                && !(range.contains_range(r) && Element::can_cast(child.kind()))
            {
                node = child;
                continue 'down;
            }
        }
        return node;
    }
}

/// Whether a block of `kind` holds its body as opaque text (src, example,
/// export, comment), as the parser reads it.
fn is_opaque(kind: OrgSyntaxKind) -> bool {
    Block::can_cast(kind)
        && crate::parser::grammar::forms::block::block_body_mode(kind)
            == crate::parser::grammar::drive::frame::BodyMode::Opaque
}

/// Whether an element of `kind` holds its body as text, never as Org's
/// elements: an opaque block or a LaTeX environment.
pub(super) fn holds_literal(kind: OrgSyntaxKind) -> bool {
    is_opaque(kind) || kind == OrgSyntaxKind::LATEX_ENVIRONMENT
}

/// What a block, a drawer or a LaTeX environment holds, as an
/// [`ElementInput`] is given it: code unescaped, Org text and LaTeX as
/// written.
fn held(doc: &Document, node: &SyntaxNode) -> String {
    if let Some(block) = Block::cast(node.clone()) {
        return body_text(doc, &block);
    }
    let (_, body, _) = element_lines(doc, node);
    doc.slice(body).to_owned()
}

/// The block or drawer `target` names.
fn resolve_named(doc: &Document, target: NodeRef) -> Result<SyntaxNode, OperationError> {
    let node = target.resolve(doc).ok_or(OperationError::StaleTarget)?;
    if !NAMED_KINDS.contains(&node.kind()) {
        return Err(OperationError::WrongKind {
            expected: NAMED_KINDS,
            actual: node.kind(),
        });
    }
    Ok(node)
}

/// A block's, a drawer's or a LaTeX environment's begin line, body and end
/// line, each line with its line break; blank lines after the end line are
/// not part of it.
fn element_lines(doc: &Document, node: &SyntaxNode) -> (TextRange, TextRange, TextRange) {
    let whole = node.text_range();
    let (body, end_marker) = if let Some(drawer) = Drawer::cast(node.clone()) {
        let body = drawer.body_range();
        (body, body.end())
    } else if let Some(env) = LatexEnvironment::cast(node.clone()) {
        let body = env
            .part_range(LatexEnvironmentPart::Body)
            .expect("grammar: a LaTeX environment always has a body");
        (body, body.end())
    } else {
        let block = Block::cast(node.clone()).expect("grammar: named kinds are blocks");
        let body = block.interior_range();
        (body, body.end())
    };
    let close_end = line_end(doc.source(), usize::from(end_marker)).min(whole.end());
    (
        TextRange::new(whole.start(), body.start()),
        body,
        TextRange::new(body.end(), close_end),
    )
}

/// The name on a block's begin line and on its end line.
fn block_name_ranges(doc: &Document, node: &SyntaxNode) -> (TextRange, TextRange) {
    let block = Block::cast(node.clone()).expect("grammar: named kinds are blocks");
    let marker = block
        .part_range(BlockPart::BeginMarker)
        .unwrap_or_else(|| TextRange::empty(node.text_range().start()));
    let closer = block
        .part_range(BlockPart::EndMarker)
        .unwrap_or_else(|| TextRange::empty(node.text_range().end()));
    let name_after = |from: TextSize, prefix: usize| {
        let start = usize::from(from) + prefix;
        let src = doc.source();
        let len = src[start..]
            .find(|c: char| c.is_whitespace())
            .unwrap_or(src.len() - start);
        TextRange::at(TextSize::from(start as u32), TextSize::from(len as u32))
    };
    (
        name_after(marker.start(), "#+begin_".len()),
        name_after(closer.start(), "#+end_".len()),
    )
}

/// The first and last element of the sibling run `range` holds exactly, from
/// the first one's affiliated keywords, or its own start after them, to the
/// last one's end.
pub(super) fn element_run(
    doc: &Document,
    range: TextRange,
) -> Result<(Element, Element), OperationError> {
    if range.is_empty() || range.end() > TextSize::of(doc.source()) {
        return Err(OperationError::InvalidOffset);
    }
    let first = doc
        .root()
        .descendants()
        .filter_map(Element::cast)
        .find(|e| {
            e.full_range().start() == range.start()
                || e.syntax().text_range().start() == range.start()
        })
        .ok_or(OperationError::InvalidOffset)?;
    let mut last = first.clone();
    loop {
        let r = last.full_range();
        if r.end() == range.end() || content_end(doc, &last) == range.end() {
            return Ok((first, last));
        }
        if r.end() > range.end() {
            return Err(OperationError::InvalidOffset);
        }
        last = last.next_element().ok_or(OperationError::InvalidOffset)?;
    }
}

/// Close the block or drawer that is never closed and begins at `at`.
pub(super) fn compile_close_element(
    doc: &Document,
    at: TextSize,
) -> Result<EditSet, OperationError> {
    use crate::DiagnosticKind;
    let open = doc.diagnostics().iter().find(|d| {
        d.range().start() == at
            && matches!(
                d.kind(),
                DiagnosticKind::UnterminatedBlock { dynamic: false, .. }
                    | DiagnosticKind::UnterminatedDrawer { .. }
            )
    });
    let Some(open) = open else {
        return Err(OperationError::InvalidOffset);
    };
    let src = doc.source();
    let end_line = match open.kind() {
        DiagnosticKind::UnterminatedBlock { name, .. } => {
            // The end line in the begin line's case: `#+begin_` or `#+BEGIN_`.
            let begin = src[usize::from(at)..].trim_start();
            let upper = begin.get(..8).is_some_and(|p| p == p.to_uppercase());
            format!("{}{name}", if upper { "#+END_" } else { "#+end_" })
        }
        _ => ":END:".to_owned(),
    };
    // Its text is what Org reads after the begin line as one paragraph
    // with it, up to a blank line, a heading or another element.
    let paragraph = doc
        .root()
        .descendants()
        .filter_map(Element::cast)
        .find(|e| e.syntax().text_range().start() == at)
        .ok_or(OperationError::InvalidOffset)?;
    let end = usize::from(content_end(doc, &paragraph));
    let break_before = if src[..end].ends_with('\n') { "" } else { "\n" };
    let set = EditSet::new(
        src,
        vec![Edit {
            range: TextRange::empty(TextSize::from(end as u32)),
            replacement: format!("{break_before}{end_line}\n"),
        }],
    )?;
    // It reads back as the element, closed.
    let next_doc = doc.apply(&set);
    let still_open = next_doc.diagnostics().iter().any(|d| {
        d.range().start() == at
            && matches!(
                d.kind(),
                DiagnosticKind::UnterminatedBlock { .. }
                    | DiagnosticKind::UnterminatedDrawer { .. }
            )
    });
    let closed = next_doc.root().descendants().any(|n| {
        n.text_range().start() == at && (Block::can_cast(n.kind()) || Drawer::can_cast(n.kind()))
    });
    if still_open || !closed {
        return Err(OperationError::NotAllowedHere {
            kind: OrgSyntaxKind::PARAGRAPH,
            scope: OrgSyntaxKind::SECTION,
        });
    }
    Ok(set)
}

/// Where an element's text ends, before the blank lines it owns.
pub(super) fn content_end(doc: &Document, element: &Element) -> TextSize {
    let r = element.full_range();
    let text = doc.slice(r);
    let trimmed = text.trim_end_matches(['\n', '\r', ' ', '\t']);
    let keep = text[trimmed.len()..]
        .find('\n')
        .map_or(text.len(), |i| trimmed.len() + i + 1);
    r.start() + TextSize::from(keep as u32)
}

/// The spaces and tabs that start the line `at` is on.
fn line_indent(doc: &Document, at: TextSize) -> &str {
    let src = doc.source();
    let at = usize::from(at);
    let start = src[..at].rfind('\n').map_or(0, |i| i + 1);
    let rest = &src[start..];
    &rest[..rest.len() - rest.trim_start_matches([' ', '\t']).len()]
}

/// What `new` inserts into `old`, line by line, where each line of `new`
/// is its line of `old` with text inserted at one place (code escaped): the
/// offset in `old` and the text.
fn inserted<'a>(old: &'a str, new: &'a str) -> impl Iterator<Item = (usize, &'a str)> {
    let mut at = 0;
    old.split_inclusive('\n')
        .zip(new.split_inclusive('\n'))
        .filter_map(move |(o, n)| {
            let line = at;
            at += o.len();
            let same = o.bytes().zip(n.bytes()).take_while(|(a, b)| a == b).count();
            (n.len() > o.len()).then(|| (line + same, &n[same..same + n.len() - o.len()]))
        })
}

/// The end of the line holding byte `at`, its line break included.
fn line_end(src: &str, at: usize) -> TextSize {
    let end = src[at..].find('\n').map_or(src.len(), |i| at + i + 1);
    TextSize::from(end as u32)
}

/// Whether every node of `next` outside `new` reads back as the nodes of
/// `doc` outside `range`, the nodes holding `first` included.
fn same_outside(
    doc: &Document,
    first: &Element,
    range: TextRange,
    next: &Document,
    new: &SyntaxNode,
) -> bool {
    let holding: Vec<SyntaxNode> = first
        .syntax()
        .parent()
        .map_or_else(Vec::new, |p| p.ancestors().collect());
    let before: Vec<OrgSyntaxKind> = doc
        .root()
        .descendants()
        .filter(|n| !range.contains_range(n.text_range()) || holding.contains(n))
        .map(|n| n.kind())
        .collect();
    let after: Vec<OrgSyntaxKind> = next
        .root()
        .descendants()
        .filter(|n| n != new && !n.ancestors().any(|a| a == *new))
        .map(|n| n.kind())
        .collect();
    before == after
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operation::{Operation, compile_write};
    use crate::parse;

    fn lines(element: &ElementInput) -> Result<String, OperationError> {
        parse("").element_lines(element)
    }

    #[test]
    fn unwrapping_a_latex_environment_keeps_its_body() {
        let unwrap = |src: &str| {
            let doc = parse(src);
            let at =
                TextSize::try_from(src.find("\\begin").expect("an environment")).expect("small");
            let op = Operation::UnwrapElement {
                target: NodeRef::at(at, OrgSyntaxKind::LATEX_ENVIRONMENT),
            };
            crate::compile(&doc, &op).map(|set| doc.apply(&set).source().to_owned())
        };
        assert_eq!(
            unwrap("A\n\n\\begin{equation*}\nx = 1\n\\end{equation*}\n\nB\n").as_deref(),
            Ok("A\n\nx = 1\n\nB\n")
        );
        // An empty one leaves nothing.
        assert_eq!(
            unwrap("A\n\n\\begin{equation*}\n\n\\end{equation*}\n").as_deref(),
            Ok("A\n\n\n")
        );
    }

    #[test]
    fn a_latex_environment_is_written_with_its_body_as_it_is() {
        let env = |name: &str, contents: &str| ElementInput::LatexEnvironment {
            name: name.to_string(),
            contents: contents.to_string(),
        };
        assert_eq!(
            lines(&env("equation*", "\n")).as_deref(),
            Ok("\\begin{equation*}\n\n\\end{equation*}\n")
        );
        assert_eq!(
            lines(&env("equation*", "")).as_deref(),
            Ok("\\begin{equation*}\n\\end{equation*}\n")
        );
        // Blank lines and anything else are its body.
        assert_eq!(
            lines(&env("align*", "a &= b \\\\\n\n c &= d")).as_deref(),
            Ok("\\begin{align*}\na &= b \\\\\n\n c &= d\n\\end{align*}\n")
        );
        // A name LaTeX would not read, a body that ends it early, a heading.
        for (name, contents) in [
            ("", "x"),
            ("my env", "x"),
            ("eq", "a\n\\end{eq}\nb"),
            ("eq", "a\n* b"),
        ] {
            assert_eq!(
                lines(&env(name, contents)),
                Err(OperationError::InvalidText),
                "{name} {contents:?}"
            );
        }
    }

    #[test]
    fn a_footnote_definition_is_written_at_a_line_start() {
        let definition = |label: &str, contents: &str| ElementInput::FootnoteDefinition {
            label: label.to_string(),
            contents: contents.to_string(),
        };
        assert_eq!(
            lines(&definition("1", "Confirmed by phone.")).as_deref(),
            Ok("[fn:1] Confirmed by phone.\n")
        );
        assert_eq!(lines(&definition("2", "")).as_deref(), Ok("[fn:2] \n"));
        assert_eq!(
            lines(&definition("n", "One *line*.\nAnd another.")).as_deref(),
            Ok("[fn:n] One *line*.\nAnd another.\n")
        );
        // A label Org would not read, and text that would end it early.
        for (label, contents) in [
            ("", "x"),
            ("a b", "x"),
            ("1", "x\n* A heading"),
            ("1", "x\n[fn:2] another"),
            ("1", "x\n\n\ny"),
        ] {
            assert_eq!(
                lines(&definition(label, contents)),
                Err(OperationError::InvalidText),
                "{label}: {contents:?}"
            );
        }
    }

    fn block(name: &str, parameters: &str, contents: &str) -> ElementInput {
        ElementInput::Block {
            name: name.to_owned(),
            parameters: parameters.to_owned(),
            contents: contents.to_owned(),
        }
    }

    fn drawer(name: &str, contents: &str) -> ElementInput {
        ElementInput::Drawer {
            name: name.to_owned(),
            contents: contents.to_owned(),
        }
    }

    fn cells(cells: &[&str]) -> TableRowInput {
        TableRowInput::Cells(cells.iter().map(|c| (*c).to_owned()).collect())
    }

    fn run(src: &str, op: &Operation) -> Result<String, OperationError> {
        let doc = parse(src);
        compile(&doc, op)?;
        Ok(compile_write(&doc, op).1)
    }

    fn compile(doc: &Document, op: &Operation) -> Result<EditSet, OperationError> {
        crate::compile(doc, op)
    }

    #[test]
    fn a_block_never_closed_is_closed_after_its_text() {
        let src = "Text.\n\n#+begin_src sh\ndf -h\nls\n\nAfter.\n";
        let at = TextSize::from(7);
        assert_eq!(
            run(src, &Operation::CloseElement { at }).as_deref(),
            Ok("Text.\n\n#+begin_src sh\ndf -h\nls\n#+end_src\n\nAfter.\n")
        );
    }

    #[test]
    fn a_closed_block_keeps_its_case_and_a_drawer_its_end() {
        let at = TextSize::from(0);
        assert_eq!(
            run("#+BEGIN_QUOTE\nSaid.", &Operation::CloseElement { at }).as_deref(),
            Ok("#+BEGIN_QUOTE\nSaid.\n#+END_QUOTE\n")
        );
        assert_eq!(
            run(":NOTES:\nOne.\n\nTwo.\n", &Operation::CloseElement { at }).as_deref(),
            Ok(":NOTES:\nOne.\n:END:\n\nTwo.\n")
        );
    }

    #[test]
    fn a_heading_after_a_block_never_closed_stays_outside() {
        let at = TextSize::from(0);
        assert_eq!(
            run(
                "#+begin_src sh\nls\n* Next\n",
                &Operation::CloseElement { at }
            )
            .as_deref(),
            Ok("#+begin_src sh\nls\n#+end_src\n* Next\n")
        );
    }

    #[test]
    fn nothing_never_closed_there_is_refused() {
        let at = TextSize::from(0);
        assert_eq!(
            run("Plain text.\n", &Operation::CloseElement { at }),
            Err(OperationError::InvalidOffset)
        );
        assert_eq!(
            run(
                "#+begin_src sh\nx\n#+end_src\n",
                &Operation::CloseElement { at }
            ),
            Err(OperationError::InvalidOffset)
        );
    }

    #[test]
    fn writes_blocks_by_name() {
        assert_eq!(
            lines(&block("quote", "", "\n")).unwrap(),
            "#+begin_quote\n\n#+end_quote\n"
        );
        assert_eq!(
            lines(&block("note", "", "")).unwrap(),
            "#+begin_note\n#+end_note\n"
        );
        assert_eq!(
            lines(&block("src", "python :results output", "print(1)")).unwrap(),
            "#+begin_src python :results output\nprint(1)\n#+end_src\n"
        );
    }

    #[test]
    fn escapes_code_and_not_org_text() {
        assert_eq!(
            lines(&block("src", "org", "* Heading\n#+TITLE: x\n")).unwrap(),
            "#+begin_src org\n,* Heading\n,#+TITLE: x\n#+end_src\n"
        );
        // Org text that would hold a heading or end the block is refused.
        assert_eq!(
            lines(&block("quote", "", "* Heading\n")),
            Err(OperationError::InvalidText)
        );
        assert_eq!(
            lines(&block("quote", "", "#+end_quote\n")),
            Err(OperationError::InvalidText)
        );
    }

    #[test]
    fn refuses_names_that_cannot_be_written() {
        assert_eq!(lines(&block("", "", "")), Err(OperationError::InvalidText));
        assert_eq!(
            lines(&block("a b", "", "")),
            Err(OperationError::InvalidText)
        );
        assert_eq!(lines(&drawer("a:b", "")), Err(OperationError::InvalidText));
    }

    #[test]
    fn writes_drawers() {
        assert_eq!(
            lines(&drawer("NOTES", "Hi")).unwrap(),
            ":NOTES:\nHi\n:END:\n"
        );
        assert_eq!(lines(&drawer("x", "")).unwrap(), ":x:\n:END:\n");
    }

    #[test]
    fn writes_lists() {
        let list = |numbered, checkbox, items: &[&str]| ElementInput::PlainList {
            numbered,
            checkbox,
            items: items.iter().map(|i| (*i).to_owned()).collect(),
        };
        assert_eq!(lines(&list(false, false, &[""])).unwrap(), "- \n");
        assert_eq!(
            lines(&list(true, false, &["a", "b"])).unwrap(),
            "1. a\n2. b\n"
        );
        assert_eq!(lines(&list(false, true, &[""])).unwrap(), "- [ ] \n");
        assert_eq!(
            lines(&list(false, false, &[])),
            Err(OperationError::InvalidText)
        );
        assert_eq!(
            lines(&list(false, false, &["a\nb"])),
            Err(OperationError::InvalidText)
        );
    }

    #[test]
    fn writes_tables_padded_to_columns() {
        let table = ElementInput::Table {
            rows: vec![cells(&["", ""]), TableRowInput::Rule, cells(&["", ""])],
        };
        assert_eq!(lines(&table).unwrap(), "|   |   |\n|---+---|\n|   |   |\n");
        let table = ElementInput::Table {
            rows: vec![
                cells(&["Name", "Qty"]),
                TableRowInput::Rule,
                cells(&["Tea", "2"]),
            ],
        };
        assert_eq!(
            lines(&table).unwrap(),
            "| Name | Qty |\n|------+-----|\n| Tea  | 2   |\n"
        );
        let bad = ElementInput::Table {
            rows: vec![cells(&["a|b"])],
        };
        assert_eq!(lines(&bad), Err(OperationError::InvalidText));
    }

    #[test]
    fn writes_a_rule() {
        assert_eq!(lines(&ElementInput::HorizontalRule).unwrap(), "-----\n");
    }

    fn wrap(range: (u32, u32), element: ElementInput) -> Operation {
        Operation::WrapInElement {
            range: TextRange::new(range.0.into(), range.1.into()),
            element,
        }
    }

    #[test]
    fn wraps_paragraphs_in_a_quote() {
        let src = "Before.\n\nOne.\n\nTwo.\n\nAfter.\n";
        // "One.\n\nTwo.\n" runs from 9 to 20, its blank line to 21.
        assert_eq!(
            run(src, &wrap((9, 20), block("quote", "", ""))).unwrap(),
            "Before.\n\n#+begin_quote\nOne.\n\nTwo.\n#+end_quote\n\nAfter.\n"
        );
        // With the trailing blank line, the same.
        assert_eq!(
            run(src, &wrap((9, 21), block("quote", "", ""))).unwrap(),
            "Before.\n\n#+begin_quote\nOne.\n\nTwo.\n#+end_quote\n\nAfter.\n"
        );
    }

    #[test]
    fn wraps_in_code_with_escaping() {
        let src = "#+TITLE: x\n";
        assert_eq!(
            run(src, &wrap((0, 11), block("example", "", ""))).unwrap(),
            "#+begin_example\n,#+TITLE: x\n#+end_example\n"
        );
    }

    #[test]
    fn wraps_in_a_drawer_and_at_the_end_of_the_file() {
        assert_eq!(
            run("One.", &wrap((0, 4), drawer("NOTES", ""))).unwrap(),
            ":NOTES:\nOne.\n:END:"
        );
    }

    #[test]
    fn wrap_refuses_part_of_an_element_and_contents() {
        let src = "One two.\n";
        assert_eq!(
            run(src, &wrap((0, 3), block("quote", "", ""))),
            Err(OperationError::InvalidOffset)
        );
        assert_eq!(
            run(src, &wrap((0, 9), block("quote", "", "x"))),
            Err(OperationError::InvalidText)
        );
        assert_eq!(
            run(src, &wrap((0, 9), ElementInput::HorizontalRule)),
            Err(OperationError::InvalidText)
        );
    }

    #[test]
    fn wrap_keeps_indentation_in_an_item() {
        let src = "- Item\n\n  Para.\n";
        // "  Para.\n" is the item's second element, from 8 to 16.
        assert_eq!(
            run(src, &wrap((8, 16), block("quote", "", ""))).unwrap(),
            "- Item\n\n  #+begin_quote\n  Para.\n  #+end_quote\n"
        );
    }

    fn unwrap(doc_src: &str) -> Result<String, OperationError> {
        let doc = parse(doc_src);
        let node = doc
            .root()
            .descendants()
            .find(|n| NAMED_KINDS.contains(&n.kind()) || n.kind() == OrgSyntaxKind::DYNAMIC_BLOCK)
            .expect("a block or drawer");
        run(
            doc_src,
            &Operation::UnwrapElement {
                target: NodeRef::at(node.text_range().start(), node.kind()),
            },
        )
    }

    #[test]
    fn unwraps_blocks_and_drawers() {
        assert_eq!(
            unwrap("#+begin_quote\nOne.\n#+end_quote\n\nAfter.\n").unwrap(),
            "One.\n\nAfter.\n"
        );
        assert_eq!(
            unwrap("#+begin_src org\n,* Heading\n#+end_src\n").unwrap(),
            "* Heading\n"
        );
        assert_eq!(unwrap(":NOTES:\nHi\n:END:\n").unwrap(), "Hi\n");
        assert_eq!(unwrap("#+begin_note\n#+end_note\n").unwrap(), "");
        assert!(matches!(
            unwrap("#+BEGIN: clocktable\n#+END:\n"),
            Err(OperationError::WrongKind { .. })
        ));
    }

    fn rename(src: &str, name: &str) -> Result<String, OperationError> {
        let doc = parse(src);
        let node = doc
            .root()
            .descendants()
            .find(|n| NAMED_KINDS.contains(&n.kind()))
            .expect("a block or drawer");
        run(
            src,
            &Operation::SetElementName {
                target: NodeRef::at(node.text_range().start(), node.kind()),
                name: name.to_owned(),
            },
        )
    }

    #[test]
    fn renames_blocks_and_drawers() {
        assert_eq!(
            rename("#+begin_note\nOne.\n#+end_note\n", "tip").unwrap(),
            "#+begin_tip\nOne.\n#+end_tip\n"
        );
        assert_eq!(
            rename("#+BEGIN_QUOTE\nOne.\n#+END_QUOTE\n", "warning").unwrap(),
            "#+BEGIN_warning\nOne.\n#+END_warning\n"
        );
        assert_eq!(
            rename(":NOTES:\nHi\n:END:\n", "LOG").unwrap(),
            ":LOG:\nHi\n:END:\n"
        );
    }

    #[test]
    fn renaming_between_code_and_text_escapes_the_body() {
        assert_eq!(
            rename("#+begin_quote\n#+TITLE: x\n#+end_quote\n", "example").unwrap(),
            "#+begin_example\n,#+TITLE: x\n#+end_example\n"
        );
        assert_eq!(
            rename("#+begin_example\n,#+TITLE: x\n#+end_example\n", "note").unwrap(),
            "#+begin_note\n#+TITLE: x\n#+end_note\n"
        );
    }

    #[test]
    fn rename_refuses_bad_names() {
        assert_eq!(
            rename("#+begin_note\n#+end_note\n", "a b"),
            Err(OperationError::InvalidText)
        );
        assert_eq!(
            rename(":NOTES:\n:END:\n", "a:b"),
            Err(OperationError::InvalidText)
        );
    }

    #[test]
    fn wrap_refuses_a_drawer_in_a_drawer() {
        let src = ":A:\nx\n:END:\n";
        assert!(matches!(
            run(src, &wrap((0, 12), drawer("B", ""))),
            Err(OperationError::NotAllowedHere { .. })
        ));
    }

    #[test]
    fn rename_refuses_code_that_would_become_a_heading() {
        assert!(matches!(
            rename("#+begin_example\n,* x\n#+end_example\n", "quote"),
            Err(OperationError::NotAllowedHere { .. })
        ));
    }

    fn extend(src: &str) -> Result<String, OperationError> {
        let doc = parse(src);
        let node = doc
            .root()
            .descendants()
            .find(|n| NAMED_KINDS.contains(&n.kind()) || n.kind() == OrgSyntaxKind::DYNAMIC_BLOCK)
            .expect("a block or drawer");
        run(
            src,
            &Operation::ExtendElement {
                target: NodeRef::at(node.text_range().start(), node.kind()),
            },
        )
    }

    #[test]
    fn extends_a_block_over_the_next_element() {
        assert_eq!(
            extend("#+begin_quote\nOne\n#+end_quote\nAfter.\n\nMore.\n").unwrap(),
            "#+begin_quote\nOne\nAfter.\n#+end_quote\n\nMore.\n"
        );
        // Blank lines between stay inside, between the two.
        assert_eq!(
            extend("#+begin_quote\nOne\n#+end_quote\n\nAfter.\n").unwrap(),
            "#+begin_quote\nOne\n\nAfter.\n#+end_quote\n"
        );
        assert_eq!(
            extend(":NOTES:\nOne\n:END:\nAfter.\n").unwrap(),
            ":NOTES:\nOne\nAfter.\n:END:\n"
        );
        // Code is escaped as it comes in.
        assert_eq!(
            extend("#+begin_example\nx\n#+end_example\n#+TITLE: t\n").unwrap(),
            "#+begin_example\nx\n,#+TITLE: t\n#+end_example\n"
        );
        // Only what changes is edited: an offset in the element taken in
        // maps to the same text, past the comma escaping it.
        let src = "#+begin_example\nx\n#+end_example\n#+TITLE: t\n";
        let doc = parse(src);
        let set = doc
            .compile(&Operation::ExtendElement {
                target: NodeRef::at(TextSize::from(0), OrgSyntaxKind::EXAMPLE_BLOCK),
            })
            .unwrap();
        let title = TextSize::from(src.find("TITLE").unwrap() as u32);
        let out = doc.apply(&set);
        let mapped = usize::from(set.map_offset(title, crate::Bias::Right));
        assert_eq!(&out.source()[mapped..mapped + 5], "TITLE");
    }

    #[test]
    fn extend_refuses_with_nothing_after_or_a_drawer_into_a_drawer() {
        assert_eq!(
            extend("#+begin_quote\nOne\n#+end_quote\n"),
            Err(OperationError::InvalidOffset)
        );
        assert!(matches!(
            extend(":A:\nx\n:END:\n:B:\ny\n:END:\n"),
            Err(OperationError::NotAllowedHere { .. })
        ));
    }

    #[test]
    fn a_wrap_or_a_rename_keeps_what_the_block_holds() {
        // Paragraphs become a verse's lines.
        assert_eq!(
            run("One *two*.\n", &wrap((0, 11), block("verse", "", ""))).unwrap(),
            "#+begin_verse\nOne *two*.\n#+end_verse\n"
        );
        // A list or a block cannot become a verse's text.
        assert!(matches!(
            run("- a\n- b\n", &wrap((0, 8), block("verse", "", ""))),
            Err(OperationError::NotAllowedHere { .. })
        ));
        let src = "#+begin_center\nMiddle.\n#+end_center\n";
        assert!(matches!(
            run(src, &wrap((0, 36), block("verse", "", ""))),
            Err(OperationError::NotAllowedHere { .. })
        ));
        assert!(matches!(
            rename("#+begin_quote\n- a\n#+end_quote\n", "verse"),
            Err(OperationError::NotAllowedHere { .. })
        ));
        assert_eq!(
            rename("#+begin_verse\nRoses *red*\n#+end_verse\n", "quote").unwrap(),
            "#+begin_quote\nRoses *red*\n#+end_quote\n"
        );
        // Code takes anything as its text.
        assert_eq!(
            run("- a\n", &wrap((0, 4), block("example", "", ""))).unwrap(),
            "#+begin_example\n- a\n#+end_example\n"
        );
    }

    fn first_block(doc: &Document) -> NodeRef {
        let node = doc
            .root()
            .descendants()
            .find(|n| Block::can_cast(n.kind()))
            .expect("a block");
        NodeRef::at(node.text_range().start(), node.kind())
    }

    fn code(src: &str, at: (u32, u32), text: &str) -> Result<String, OperationError> {
        let doc = parse(src);
        let op = Operation::ReplaceCode {
            target: first_block(&doc),
            range: TextRange::new(TextSize::from(at.0), TextSize::from(at.1)),
            replacement: text.to_owned(),
        };
        run(src, &op)
    }

    #[test]
    fn code_typed_at_a_line_start_is_escaped() {
        let src = "#+begin_src sh\necho\n#+end_src\n";
        assert_eq!(
            code(src, (15, 15), "* x\n").unwrap(),
            "#+begin_src sh\n,* x\necho\n#+end_src\n"
        );
        assert_eq!(
            code(src, (15, 15), "#").unwrap(),
            "#+begin_src sh\n#echo\n#+end_src\n"
        );
        // A `+` after a `#` at a line's start makes a keyword line.
        let src = "#+begin_src sh\n#\n#+end_src\n";
        assert_eq!(
            code(src, (16, 16), "+end_src").unwrap(),
            "#+begin_src sh\n,#+end_src\n#+end_src\n"
        );
    }

    #[test]
    fn code_left_at_a_line_start_by_a_deletion_is_escaped() {
        let src = "#+begin_src c\na*p\n#+end_src\n";
        assert_eq!(
            code(src, (14, 15), "").unwrap(),
            "#+begin_src c\n,*p\n#+end_src\n"
        );
    }

    #[test]
    fn code_keeps_escapes_as_written_and_pastes_lines() {
        let src = "#+begin_example\n,* kept\n\n#+end_example\n";
        assert_eq!(
            code(src, (24, 24), "#+a\n  * b").unwrap(),
            "#+begin_example\n,* kept\n,#+a\n  ,* b\n#+end_example\n"
        );
    }

    #[test]
    fn code_refuses_outside_the_body_and_a_joined_end_line() {
        let src = "#+begin_src sh\necho\n#+end_src\n";
        assert_eq!(code(src, (0, 1), "x"), Err(OperationError::InvalidOffset));
        assert!(matches!(
            code(src, (19, 20), ""),
            Err(OperationError::NotAllowedHere { .. })
        ));
        let quote = parse("#+begin_quote\na\n#+end_quote\n");
        let op = Operation::ReplaceCode {
            target: first_block(&quote),
            range: TextRange::empty(TextSize::from(14)),
            replacement: "x".into(),
        };
        assert!(matches!(
            crate::compile(&quote, &op),
            Err(OperationError::WrongKind { .. })
        ));
    }

    fn data(src: &str, data: &str) -> Result<String, OperationError> {
        let doc = parse(src);
        let op = Operation::SetBlockData {
            target: first_block(&doc),
            data: data.to_owned(),
        };
        run(src, &op)
    }

    #[test]
    fn sets_a_blocks_data() {
        let src = "#+begin_src python :results output\nx\n#+end_src\n";
        assert_eq!(
            data(src, "rust :results output").unwrap(),
            "#+begin_src rust :results output\nx\n#+end_src\n"
        );
        assert_eq!(data(src, "").unwrap(), "#+begin_src\nx\n#+end_src\n");
        assert_eq!(
            data("#+BEGIN_SRC\nx\n#+END_SRC\n", "sh").unwrap(),
            "#+BEGIN_SRC sh\nx\n#+END_SRC\n"
        );
        assert_eq!(data(src, "a\nb"), Err(OperationError::InvalidText));
    }

    fn attr(src: &str, key: &str, value: Option<&str>) -> Result<String, OperationError> {
        let doc = parse(src);
        let op = Operation::SetAttribute {
            target: first_block(&doc),
            backend: "html".into(),
            key: key.into(),
            value: value.map(str::to_owned),
        };
        run(src, &op)
    }

    #[test]
    fn sets_an_attribute_on_a_new_line_after_the_others() {
        let src = "#+NAME: x\n#+begin_example\na\n#+end_example\n";
        assert_eq!(
            attr(src, "wrap", Some("yes")).unwrap(),
            "#+NAME: x\n#+ATTR_html: :wrap yes\n#+begin_example\na\n#+end_example\n"
        );
        assert_eq!(
            attr("  #+begin_src sh\n  a\n  #+end_src\n", "wrap", Some("no")).unwrap(),
            "  #+ATTR_html: :wrap no\n  #+begin_src sh\n  a\n  #+end_src\n"
        );
    }

    #[test]
    fn changes_and_removes_an_attribute() {
        let src = "#+ATTR_html: :wrap yes\n#+begin_example\na\n#+end_example\n";
        assert_eq!(
            attr(src, "wrap", Some("no")).unwrap(),
            "#+ATTR_html: :wrap no\n#+begin_example\na\n#+end_example\n"
        );
        assert_eq!(
            attr(src, "wrap", None).unwrap(),
            "#+begin_example\na\n#+end_example\n"
        );
        let two = "#+ATTR_html: :a 1 :wrap yes\n#+begin_example\na\n#+end_example\n";
        assert_eq!(
            attr(two, "wrap", None).unwrap(),
            "#+ATTR_html: :a 1\n#+begin_example\na\n#+end_example\n"
        );
        let none = "#+begin_example\na\n#+end_example\n";
        assert_eq!(attr(none, "wrap", None).unwrap(), none);
    }

    #[test]
    fn a_key_on_several_lines_of_one_backend_keeps_one_value_on_the_last() {
        let two = "#+ATTR_HTML: :width 300 :alt Plan\n#+ATTR_HTML: :class x\n[[file:a.png]]\n";
        let doc = parse(two);
        let paragraph = doc
            .root()
            .descendants()
            .find(|n| n.kind() == OrgSyntaxKind::PARAGRAPH)
            .expect("a paragraph");
        let set = |key: &str, value: Option<&str>| {
            run(
                two,
                &Operation::SetAttribute {
                    target: NodeRef::at(paragraph.text_range().start(), paragraph.kind()),
                    backend: "html".into(),
                    key: key.into(),
                    value: value.map(str::to_owned),
                },
            )
            .unwrap()
        };
        // Set: taken out of the first line, written on the last.
        assert_eq!(
            set("width", Some("200")),
            "#+ATTR_HTML: :alt Plan\n#+ATTR_HTML: :class x :width 200\n[[file:a.png]]\n"
        );
        // Cleared: taken out wherever it is, an emptied line with it.
        assert_eq!(
            set("class", None),
            "#+ATTR_HTML: :width 300 :alt Plan\n[[file:a.png]]\n"
        );
        let one = "#+ATTR_HTML: :alt Plan\n#+attr_html: :class x\n#+ATTR_LATEX: :width 5cm\n[[file:a.png]]\n";
        let doc = parse(one);
        let lines: Vec<String> = doc
            .root()
            .descendants()
            .filter_map(Element::cast)
            .filter_map(|e| e.affiliated())
            .flat_map(|run| run.attrs_of("HTML").map(|k| k.key()).collect::<Vec<_>>())
            .collect();
        assert_eq!(lines, ["ATTR_HTML", "attr_html"]);
    }

    fn affiliated(src: &str, key: &str, value: Option<&str>) -> Result<String, OperationError> {
        let doc = parse(src);
        let op = Operation::SetAffiliated {
            target: first_block(&doc),
            key: key.into(),
            value: value.map(str::to_owned),
        };
        run(src, &op)
    }

    #[test]
    fn names_a_block_and_changes_its_name() {
        let src = "#+begin_src sh\na\n#+end_src\n";
        assert_eq!(
            affiliated(src, "NAME", Some("check")).unwrap(),
            "#+NAME: check\n#+begin_src sh\na\n#+end_src\n"
        );
        let named = "#+name: check\n#+begin_src sh\na\n#+end_src\n";
        assert_eq!(
            affiliated(named, "NAME", Some("restart")).unwrap(),
            "#+name: restart\n#+begin_src sh\na\n#+end_src\n"
        );
        assert_eq!(affiliated(named, "NAME", Some("check")).unwrap(), named);
        // A synonym is the same keyword to Org.
        let table = "#+TBLNAME: t\n| a |\n";
        let doc = parse(table);
        let t = doc.tables().next().expect("a table");
        let op = Operation::SetAffiliated {
            target: NodeRef::of(&t),
            key: "NAME".into(),
            value: Some("u".into()),
        };
        assert_eq!(run(table, &op).unwrap(), "#+TBLNAME: u\n| a |\n");
    }

    #[test]
    fn adds_after_the_others_and_removes_every_line_of_a_key() {
        let src = "#+NAME: x\n#+begin_src sh\na\n#+end_src\n";
        assert_eq!(
            affiliated(src, "HEADER", Some(":dir /srv")).unwrap(),
            "#+NAME: x\n#+HEADER: :dir /srv\n#+begin_src sh\na\n#+end_src\n"
        );
        let two = "#+HEADER: :a 1\n#+NAME: x\n#+HEADER: :b 2\n#+begin_src sh\na\n#+end_src\n";
        assert_eq!(
            affiliated(two, "HEADER", Some(":b 3")).unwrap(),
            "#+HEADER: :a 1\n#+NAME: x\n#+HEADER: :b 3\n#+begin_src sh\na\n#+end_src\n"
        );
        assert_eq!(
            affiliated(two, "HEADER", None).unwrap(),
            "#+NAME: x\n#+begin_src sh\na\n#+end_src\n"
        );
    }

    #[test]
    fn refuses_what_would_not_read_back_as_the_elements() {
        let src = "#+begin_src sh\na\n#+end_src\n";
        assert!(matches!(
            affiliated(src, "TITLE", Some("x")),
            Err(OperationError::NotAllowedHere { .. })
        ));
        assert_eq!(
            affiliated(src, "NAME", Some("a\nb")),
            Err(OperationError::InvalidKeyword)
        );
        assert_eq!(
            affiliated(src, "", Some("x")),
            Err(OperationError::InvalidKeyword)
        );
    }

    fn latex(name: &str) -> ElementInput {
        ElementInput::LatexEnvironment {
            name: name.to_owned(),
            contents: String::new(),
        }
    }

    /// `src` with the element starting at `marker` turned into `element`.
    fn convert(src: &str, marker: &str, kind: OrgSyntaxKind, element: ElementInput) -> String {
        let at = TextSize::try_from(src.find(marker).expect("the element")).expect("small");
        match run(
            src,
            &Operation::ConvertElement {
                target: NodeRef::at(at, kind),
                element,
            },
        ) {
            Ok(out) => out,
            Err(e) => format!("refused: {e:?}"),
        }
    }

    #[test]
    fn wraps_paragraphs_in_a_latex_environment_as_written() {
        let src = "Before.\n\na^2 + b^2\n= c^2\n\nAfter.\n";
        assert_eq!(
            run(src, &wrap((9, 25), latex("equation*"))).unwrap(),
            "Before.\n\n\\begin{equation*}\na^2 + b^2\n= c^2\n\\end{equation*}\n\nAfter.\n"
        );
        // A run holding the environment's own end line does not read back.
        let src = "x\n\\end{equation*}\n";
        assert!(matches!(
            run(src, &wrap((0, 18), latex("equation*"))),
            Err(OperationError::NotAllowedHere { .. })
        ));
        assert_eq!(
            run("x\n", &wrap((0, 2), latex("a b"))),
            Err(OperationError::InvalidText)
        );
    }

    #[test]
    fn converts_code_into_a_latex_environment_unescaped() {
        let src =
            "#+NAME: sq\n#+begin_src python :results output\n,#+x^2\n\n  y\n#+end_src\n\nAfter.\n";
        assert_eq!(
            convert(src, "#+begin", OrgSyntaxKind::SRC_BLOCK, latex("equation*")),
            "#+NAME: sq\n\\begin{equation*}\n#+x^2\n\n  y\n\\end{equation*}\n\nAfter.\n"
        );
        // A line LaTeX would hold that Org reads as a heading ends it.
        let src = "#+begin_src latex\n,* x\n#+end_src\n";
        assert!(
            convert(src, "#+begin", OrgSyntaxKind::SRC_BLOCK, latex("equation*"))
                .starts_with("refused: NotAllowedHere")
        );
    }

    #[test]
    fn converts_a_latex_environment_into_code_escaped() {
        let src = "#+NAME: eq\n\\begin{align*}\n#+a &= b\n\\end{align*}\nAfter.\n";
        assert_eq!(
            convert(
                src,
                "\\begin",
                OrgSyntaxKind::LATEX_ENVIRONMENT,
                block("src", "latex", "")
            ),
            "#+NAME: eq\n#+begin_src latex\n,#+a &= b\n#+end_src\nAfter.\n"
        );
        // Into a quote: the LaTeX as Org text, kept as written.
        let src = "\\begin{equation*}\nx = 1\n\\end{equation*}\n";
        assert_eq!(
            convert(
                src,
                "\\begin",
                OrgSyntaxKind::LATEX_ENVIRONMENT,
                block("quote", "", "")
            ),
            "#+begin_quote\nx = 1\n#+end_quote\n"
        );
    }

    #[test]
    fn converts_keeping_indentation_and_empty_bodies() {
        let src = "- item\n  #+begin_quote\n  a\n  #+end_quote\n";
        assert_eq!(
            convert(
                src,
                "#+begin",
                OrgSyntaxKind::QUOTE_BLOCK,
                latex("equation*")
            ),
            "- item\n  \\begin{equation*}\n  a\n  \\end{equation*}\n"
        );
        let src = "#+begin_example\n#+end_example";
        assert_eq!(
            convert(
                src,
                "#+begin",
                OrgSyntaxKind::EXAMPLE_BLOCK,
                latex("equation*")
            ),
            "\\begin{equation*}\n\\end{equation*}"
        );
    }

    #[test]
    fn refuses_a_conversion_that_would_not_read_back() {
        // LaTeX holding a quote's end line, or a heading line, is no quote.
        let src = "\\begin{equation*}\n#+end_quote\n\\end{equation*}\n";
        assert!(
            convert(
                src,
                "\\begin",
                OrgSyntaxKind::LATEX_ENVIRONMENT,
                block("quote", "", "")
            )
            .starts_with("refused: NotAllowedHere")
        );
        // Code holding the environment's end line.
        let src = "#+begin_src latex\n\\end{equation*}\n#+end_src\n";
        assert!(
            convert(src, "#+begin", OrgSyntaxKind::SRC_BLOCK, latex("equation*"))
                .starts_with("refused: NotAllowedHere")
        );
        // A drawer is not converted, and the new element is given empty.
        let src = ":NOTES:\nx\n:END:\n";
        assert!(
            convert(src, ":NOTES:", OrgSyntaxKind::DRAWER, latex("equation*"))
                .starts_with("refused: WrongKind")
        );
        let src = "#+begin_quote\nx\n#+end_quote\n";
        assert_eq!(
            convert(
                src,
                "#+begin",
                OrgSyntaxKind::QUOTE_BLOCK,
                ElementInput::LatexEnvironment {
                    name: "equation*".to_owned(),
                    contents: "y".to_owned(),
                }
            ),
            "refused: InvalidText"
        );
    }

    #[test]
    fn converting_maps_an_offset_in_a_body_kept_as_it_was() {
        let src = "#+begin_quote\nabc\n#+end_quote\n";
        let doc = parse(src);
        let set = compile(
            &doc,
            &Operation::ConvertElement {
                target: NodeRef::at(TextSize::from(0), OrgSyntaxKind::QUOTE_BLOCK),
                element: latex("equation*"),
            },
        )
        .unwrap();
        // The `b` of `abc`, after the begin line.
        assert_eq!(
            set.map_offset(TextSize::from(15), crate::Bias::Left),
            TextSize::from(19)
        );
    }

    #[test]
    fn wrapping_from_an_elements_own_start_leaves_its_keywords_to_the_new_one() {
        let src = "#+NAME: p\nText.\n\nAfter.\n";
        assert_eq!(
            run(src, &wrap((10, 16), block("quote", "", ""))).unwrap(),
            "#+NAME: p\n#+begin_quote\nText.\n#+end_quote\n\nAfter.\n"
        );
        // From the keywords, they go inside.
        assert_eq!(
            run(src, &wrap((0, 16), block("quote", "", ""))).unwrap(),
            "#+begin_quote\n#+NAME: p\nText.\n#+end_quote\n\nAfter.\n"
        );
        let src = "#+NAME: eq\n\\begin{align*}\na &= b\n\\end{align*}\n";
        assert_eq!(
            run(src, &wrap((11, 46), block("src", "latex", ""))).unwrap(),
            "#+NAME: eq\n#+begin_src latex\n\\begin{align*}\na &= b\n\\end{align*}\n#+end_src\n"
        );
    }

    #[test]
    fn wraps_an_element_with_blank_lines_after_it() {
        // The run's container is the one holding the element whole, its
        // blank lines included, never the element itself.
        assert_eq!(
            run("| a |\n\nAfter.\n", &wrap((0, 6), block("quote", "", ""))).unwrap(),
            "#+begin_quote\n| a |\n#+end_quote\n\nAfter.\n"
        );
        let src = "#+NAME: eq\n\\begin{equation}\nx\n\\end{equation}\n\nAfter.\n";
        assert_eq!(
            run(src, &wrap((11, 46), block("quote", "", ""))).unwrap(),
            "#+NAME: eq\n#+begin_quote\n\\begin{equation}\nx\n\\end{equation}\n#+end_quote\n\nAfter.\n"
        );
    }
}
