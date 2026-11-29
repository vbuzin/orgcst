//! Emphasis, code and verbatim: `*bold*`, `/italic/`, `_underline_`,
//! `+strike-through+`, `~code~`, `=verbatim=`.
//!
//! The contents are checked against the parser's own rule
//! (`forms/markup.rs`): its whitespace predicate for the borders and its
//! closer search for a marker inside that would close the form first. Org
//! has no escape inside markup, so contents that cannot be written are
//! refused, never altered.

use crate::ast::MarkupKind;
use crate::parser::grammar::drive::atoms::is_whitespace_syntax;
use crate::parser::grammar::forms::markup::closer_in;

/// The characters other than whitespace that may stand right before an
/// emphasis, code or verbatim opener: Org's PRE
/// (`org-element--parse-generic-emphasis`). Whitespace, the start of a line
/// and the start of the object's region also may.
pub const MARKUP_PRE: &str = crate::parser::grammar::forms::markup::MARKUP_PRE_PUNCT;

/// The characters other than whitespace that may stand right after an
/// emphasis, code or verbatim closer: Org's POST
/// (`org-element--parse-generic-emphasis`). Whitespace, the end of a line
/// and the end of the object's region also may.
pub const MARKUP_POST: &str = crate::parser::grammar::forms::markup::MARKUP_POST_PUNCT;

/// Why contents cannot be written as markup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MarkupProblem {
    /// The contents are empty.
    Empty,
    /// The contents start with whitespace, so the opener would not open.
    LeadingWhitespace,
    /// The contents end with whitespace, so the closer would not close.
    TrailingWhitespace,
    /// A marker inside the contents would close the form first: `a~ b`
    /// written as code reads back as `~a~` followed by ` b~`. `at` is the
    /// marker's byte offset in the contents.
    ClosesEarly {
        /// Byte offset of the marker in the contents.
        at: usize,
    },
    /// The character before the place written cannot precede an opener: it
    /// is not whitespace or one of `- ( ' " {`, and the place is not at the
    /// start of a line or of the object's region.
    NoPreBefore,
    /// The character after the place written cannot follow a closer: it is
    /// not whitespace or one of `- . , ; : ! ? ' " ) } \ [`, and the place is
    /// not at the end of a line or of the object's region.
    NoPostAfter,
}

/// Markup as Org writes it, the contents between two markers: Org text for
/// bold, italic, underline and strike-through, the literal value for code
/// and verbatim. Whether it reads back as markup also depends on the
/// characters around the place it is written, which the operations check.
///
/// # Errors
///
/// [`crate::OperationError::InvalidMarkup`] with a [`MarkupProblem`] for
/// contents that are empty, start or end with whitespace, or hold a marker
/// that would close the form first.
pub fn markup(kind: MarkupKind, contents: &str) -> Result<String, crate::OperationError> {
    match contents_problem(kind, contents) {
        Some(problem) => Err(crate::OperationError::InvalidMarkup(problem)),
        None => Ok(render(kind, contents)),
    }
}

pub(crate) fn render(kind: MarkupKind, contents: &str) -> String {
    let m = kind.marker();
    format!("{m}{contents}{m}")
}

/// What is wrong with `contents` as markup of `kind`, by the parser's rule.
pub(crate) fn contents_problem(kind: MarkupKind, contents: &str) -> Option<MarkupProblem> {
    let (Some(first), Some(last)) = (contents.chars().next(), contents.chars().next_back()) else {
        return Some(MarkupProblem::Empty);
    };
    if is_whitespace_syntax(first) {
        return Some(MarkupProblem::LeadingWhitespace);
    }
    if is_whitespace_syntax(last) {
        return Some(MarkupProblem::TrailingWhitespace);
    }
    let text = render(kind, contents);
    let marker_len = kind.marker().len_utf8();
    match closer_in(&text) {
        Some(at) if at + marker_len == text.len() => None,
        Some(at) => Some(MarkupProblem::ClosesEarly {
            at: at - marker_len,
        }),
        None => unreachable!("grammar: contents with no edge whitespace always open markup"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OperationError;

    const KINDS: [MarkupKind; 6] = [
        MarkupKind::Bold,
        MarkupKind::Italic,
        MarkupKind::Underline,
        MarkupKind::StrikeThrough,
        MarkupKind::Code,
        MarkupKind::Verbatim,
    ];

    #[test]
    fn edge_classes_are_what_the_parser_reads() {
        // Each PRE character opens bold before it; a letter does not.
        for c in MARKUP_PRE.chars() {
            let doc = crate::parse(&format!("a{c}*b*\n"));
            assert_eq!(
                crate::tests::nodes_of_kind(doc.root(), crate::OrgSyntaxKind::BOLD).len(),
                1,
                "{c:?} before an opener"
            );
        }
        // Each POST character closes bold after it.
        for c in MARKUP_POST.chars() {
            let doc = crate::parse(&format!("*b*{c}a\n"));
            assert_eq!(
                crate::tests::nodes_of_kind(doc.root(), crate::OrgSyntaxKind::BOLD).len(),
                1,
                "{c:?} after a closer"
            );
        }
        let doc = crate::parse("a*b*\n");
        assert_eq!(
            crate::tests::nodes_of_kind(doc.root(), crate::OrgSyntaxKind::BOLD).len(),
            0,
            "a letter before an opener"
        );
    }

    #[test]
    fn writes_contents_between_markers() {
        assert_eq!(markup(MarkupKind::Bold, "a b").as_deref(), Ok("*a b*"));
        assert_eq!(markup(MarkupKind::Code, "x = 1").as_deref(), Ok("~x = 1~"));
        // A marker that cannot close stays: Org keeps searching past it.
        assert_eq!(markup(MarkupKind::Code, "a~b").as_deref(), Ok("~a~b~"));
        assert_eq!(
            markup(MarkupKind::Verbatim, "a\\=b").as_deref(),
            Ok("=a\\=b=")
        );
        // A trailing marker is followed by the closer, which is not POST.
        assert_eq!(markup(MarkupKind::Bold, "a*").as_deref(), Ok("*a**"));
        assert_eq!(
            markup(MarkupKind::Bold, "one\ntwo").as_deref(),
            Ok("*one\ntwo*")
        );
    }

    #[test]
    fn refuses_edges_and_early_closers() {
        for kind in KINDS {
            let m = kind.marker();
            let problem = |c: &str| match markup(kind, c) {
                Err(OperationError::InvalidMarkup(p)) => Some(p),
                _ => None,
            };
            assert_eq!(problem(""), Some(MarkupProblem::Empty));
            assert_eq!(problem(" a"), Some(MarkupProblem::LeadingWhitespace));
            assert_eq!(problem("a\n"), Some(MarkupProblem::TrailingWhitespace));
            assert_eq!(problem("a\u{a0}"), Some(MarkupProblem::TrailingWhitespace));
            assert_eq!(
                problem(&format!("a{m} b")),
                Some(MarkupProblem::ClosesEarly { at: 1 }),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn every_written_form_reads_back_whole() {
        for kind in KINDS {
            for contents in ["a", "a b", "x~y", "a*b", "a/b", "é ☕"] {
                let Ok(text) = markup(kind, contents) else {
                    continue;
                };
                assert_eq!(closer_in(&text), Some(text.len() - 1), "{text:?}");
            }
        }
    }
}
