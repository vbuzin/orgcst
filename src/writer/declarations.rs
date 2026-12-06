//! The values of Org's vocabulary lines: `#+TODO:`, `#+TAGS:` and
//! `#+PRIORITIES:`, as Org writes them and [`crate::Document`] reads them
//! back.

use super::escape::is_valid_tag_name;
use crate::{OperationError, PriorityAtom, PriorityRange, TodoLog, TodoSequence};

/// A `#+TODO:` line's value for one sequence, as Org writes a keyword in
/// `org-todo-keywords`: each name with its parentheses where it has a key
/// or records something (`WAIT(w@/!)`), the active names, a bar, then the
/// done names. The bar is always written, so the line reads back with the
/// same split however many names stand on each side; which key the line
/// is written under (`TODO`, `SEQ_TODO` or `TYP_TODO`) is the caller's.
///
/// ```
/// use orgcst::{TodoInterpretation, TodoLog, TodoSequence, TodoSettings, todo_value};
///
/// let waiting = TodoSettings { key: Some('w'), enter: Some(TodoLog::Note), leave: Some(TodoLog::Time) };
/// let seq = TodoSequence::with_settings(
///     TodoInterpretation::Sequence,
///     [("TODO", TodoSettings::default()), ("WAITING", waiting), ("DONE", TodoSettings::default())],
///     2,
/// );
/// assert_eq!(todo_value(&seq).unwrap(), "TODO WAITING(w@/!) | DONE");
/// ```
///
/// # Errors
///
/// [`OperationError::InvalidTodoKeyword`] for a name Org cannot read as one
/// keyword: empty, or holding whitespace, a parenthesis or a bar.
pub fn todo_value(sequence: &TodoSequence) -> Result<String, OperationError> {
    let word = |name: &str, i: usize| -> Result<String, OperationError> {
        if name.is_empty()
            || name
                .chars()
                .any(|c| c.is_whitespace() || matches!(c, '(' | ')' | '|'))
        {
            return Err(OperationError::InvalidTodoKeyword(name.to_owned()));
        }
        let settings = sequence.settings().get(i).copied().unwrap_or_default();
        let mark = |log: Option<TodoLog>| match log {
            Some(TodoLog::Time) => "!",
            Some(TodoLog::Note) => "@",
            None => "",
        };
        let mut inside = String::new();
        if let Some(k) = settings.key {
            inside.push(k);
        }
        inside.push_str(mark(settings.enter));
        if settings.leave.is_some() {
            inside.push('/');
            inside.push_str(mark(settings.leave));
        }
        Ok(if inside.is_empty() {
            name.to_owned()
        } else {
            format!("{name}({inside})")
        })
    };
    let active = sequence.active().len();
    let mut words = Vec::with_capacity(sequence.keywords().len() + 1);
    for (i, name) in sequence.keywords().iter().enumerate() {
        if i == active {
            words.push("|".to_owned());
        }
        words.push(word(name, i)?);
    }
    if active == sequence.keywords().len() {
        words.push("|".to_owned());
    }
    Ok(words.join(" "))
}

/// A tag to write on a `#+TAGS:` line, with its key in Org's fast tag
/// selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagInput {
    /// The tag's name; in a group, a regular expression between braces
    /// (`{P@.+}`) stands for the tags it matches.
    pub name: String,
    /// Its fast-selection key.
    pub key: Option<char>,
}

/// One entry of a `#+TAGS:` line to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagDeclarationInput {
    /// A tag outside any group.
    Tag(TagInput),
    /// A group of tags.
    Group {
        /// The tag that stands for its members.
        tag: Option<TagInput>,
        /// Whether a heading carries one of its tags at a time.
        exclusive: bool,
        /// Its tags.
        members: Vec<TagInput>,
    },
}

/// A `#+TAGS:` line's value as Org writes it (`org-tag-alist-to-string`):
/// tags with their keys (`urgent(u)`), a group whose tags exclude each
/// other between braces, a group tag's group between brackets with a colon
/// after the group tag, `{ name : children }` for both.
///
/// ```
/// use orgcst::{TagDeclarationInput, TagInput, tags_value};
///
/// let tag = |n: &str| TagInput { name: n.to_owned(), key: None };
/// let line = tags_value(&[
///     TagDeclarationInput::Tag(TagInput { name: "urgent".into(), key: Some('u') }),
///     TagDeclarationInput::Group { tag: Some(tag("house")), exclusive: false, members: vec![tag("electrics")] },
///     TagDeclarationInput::Group { tag: None, exclusive: true, members: vec![tag("low"), tag("high")] },
/// ]);
/// assert_eq!(line.unwrap(), "urgent(u) [ house : electrics ] { low high }");
/// ```
///
/// # Errors
///
/// [`OperationError::InvalidTag`] for a name Org cannot read as a tag (a
/// pattern is allowed only in a group);
/// [`OperationError::InvalidTagGroup`] for a group with neither a group
/// tag nor its tags excluding each other.
pub fn tags_value(entries: &[TagDeclarationInput]) -> Result<String, OperationError> {
    let tag = |t: &TagInput, in_group: bool| -> Result<String, OperationError> {
        let pattern = in_group
            && t.name.len() > 2
            && t.name.starts_with('{')
            && t.name.ends_with('}')
            && !t.name.contains(char::is_whitespace);
        if !pattern && !is_valid_tag_name(&t.name) {
            return Err(OperationError::InvalidTag(t.name.clone()));
        }
        Ok(match t.key {
            Some(k) if !k.is_whitespace() && !matches!(k, '(' | ')') => {
                format!("{}({k})", t.name)
            }
            Some(_) => return Err(OperationError::InvalidTag(t.name.clone())),
            None => t.name.clone(),
        })
    };
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        match entry {
            TagDeclarationInput::Tag(t) => out.push(tag(t, false)?),
            TagDeclarationInput::Group {
                tag: head,
                exclusive,
                members,
            } => {
                if head.is_none() && !exclusive {
                    return Err(OperationError::InvalidTagGroup);
                }
                let (open, close) = if *exclusive { ("{", "}") } else { ("[", "]") };
                let mut words = vec![open.to_owned()];
                if let Some(h) = head {
                    words.push(tag(h, false)?);
                    words.push(":".to_owned());
                }
                for m in members {
                    words.push(tag(m, true)?);
                }
                words.push(close.to_owned());
                out.push(words.join(" "));
            }
        }
    }
    Ok(out.join(" "))
}

/// A `#+PRIORITIES:` line's value, `highest lowest default`, as
/// [`crate::Document::priority_range`] reads it back.
///
/// ```
/// use orgcst::{PriorityAtom, PriorityRange, priorities_value};
///
/// assert_eq!(priorities_value(PriorityRange::default()).unwrap(), "A C B");
/// ```
///
/// # Errors
///
/// [`OperationError::InvalidPriorityRange`] when the three atoms do not
/// make one run ([`PriorityRange::problem`]);
/// [`OperationError::InvalidPriority`] for a letter not `A` to `Z` or a
/// number above [`PriorityAtom::MAX_NUMBER`].
pub fn priorities_value(range: PriorityRange) -> Result<String, OperationError> {
    let atom = |a: PriorityAtom| match a {
        PriorityAtom::Letter(c) if c.is_ascii_uppercase() => Ok(c.to_string()),
        PriorityAtom::Number(n) if n <= PriorityAtom::MAX_NUMBER => Ok(n.to_string()),
        _ => Err(OperationError::InvalidPriority),
    };
    let words = [
        atom(range.highest)?,
        atom(range.lowest)?,
        atom(range.default)?,
    ];
    if let Some(problem) = range.problem() {
        return Err(OperationError::InvalidPriorityRange(problem));
    }
    Ok(words.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PriorityProblem, TodoInterpretation, TodoSettings, parse};

    fn seq(names: &[(&str, TodoSettings)], done_from: usize) -> TodoSequence {
        TodoSequence::with_settings(
            TodoInterpretation::Sequence,
            names.iter().map(|(n, s)| (*n, *s)),
            done_from,
        )
    }

    #[test]
    fn a_sequence_reads_back_as_written() {
        let keys = |k: char| TodoSettings {
            key: Some(k),
            ..TodoSettings::default()
        };
        let leave = TodoSettings {
            leave: Some(TodoLog::Time),
            ..TodoSettings::default()
        };
        let written = seq(
            &[
                ("TODO", keys('t')),
                ("WAIT", leave),
                (
                    "DONE",
                    TodoSettings {
                        key: Some('d'),
                        enter: Some(TodoLog::Time),
                        leave: None,
                    },
                ),
            ],
            2,
        );
        let line = todo_value(&written).expect("writes");
        assert_eq!(line, "TODO(t) WAIT(/!) | DONE(d!)");
        let doc = parse(&format!("#+TODO: {line}\n"));
        assert_eq!(doc.todo_sequences(), [written]);
        // No done state: the bar still written, so it reads back all active.
        let open = seq(&[("A", TodoSettings::default())], 1);
        assert_eq!(todo_value(&open).expect("writes"), "A |");
        let doc = parse("#+TODO: A |\n");
        assert_eq!(doc.todo_sequences()[0].done().len(), 0);
    }

    #[test]
    fn a_name_that_is_not_one_word_is_refused() {
        for bad in ["", "TO DO", "A(b", "A|B"] {
            assert_eq!(
                todo_value(&seq(&[(bad, TodoSettings::default())], 0)),
                Err(OperationError::InvalidTodoKeyword(bad.to_owned()))
            );
        }
    }

    #[test]
    fn tags_read_back_in_order_with_groups_and_patterns() {
        let t = |n: &str, k: Option<char>| TagInput {
            name: n.to_owned(),
            key: k,
        };
        let line = tags_value(&[
            TagDeclarationInput::Group {
                tag: Some(t("house", None)),
                exclusive: true,
                members: vec![t("electrics", Some('e')), t("plumbing", None)],
            },
            TagDeclarationInput::Tag(t("agreed", Some('g'))),
            TagDeclarationInput::Group {
                tag: Some(t("Project", None)),
                exclusive: false,
                members: vec![t("{P@.+}", None)],
            },
        ])
        .expect("writes");
        assert_eq!(
            line,
            "{ house : electrics(e) plumbing } agreed(g) [ Project : {P@.+} ]"
        );
        let doc = parse(&format!("#+TAGS: {line}\n"));
        let tags = doc.declared_tags().expect("tags");
        let entries = tags.entries();
        assert_eq!(entries.len(), 3);
        let crate::TagDeclaration::Group(house) = &entries[0] else {
            panic!("a group first");
        };
        assert_eq!(house.kind(), crate::TagGroupKind::Exclusive);
        assert_eq!(house.name().map(crate::Tag::name), Some("house"));
        assert_eq!(house.members()[0].fast_key(), Some('e'));
        let crate::TagDeclaration::Tag(agreed) = &entries[1] else {
            panic!("a tag second");
        };
        assert_eq!(agreed.fast_key(), Some('g'));
        let crate::TagDeclaration::Group(project) = &entries[2] else {
            panic!("a group last");
        };
        assert_eq!(project.members()[0].pattern(), Some("P@.+"));
        // A pattern stands only in a group; a group needs a group tag or
        // its tags excluding each other.
        assert_eq!(
            tags_value(&[TagDeclarationInput::Tag(t("{x}", None))]),
            Err(OperationError::InvalidTag("{x}".to_owned()))
        );
        assert_eq!(
            tags_value(&[TagDeclarationInput::Group {
                tag: None,
                exclusive: false,
                members: vec![t("a", None)],
            }]),
            Err(OperationError::InvalidTagGroup)
        );
    }

    #[test]
    fn priorities_are_one_run() {
        let range = |h, l, d| PriorityRange {
            highest: h,
            lowest: l,
            default: d,
        };
        let line = priorities_value(range(
            PriorityAtom::Number(1),
            PriorityAtom::Number(9),
            PriorityAtom::Number(5),
        ))
        .expect("writes");
        assert_eq!(line, "1 9 5");
        assert_eq!(
            parse(&format!("#+PRIORITIES: {line}\n")).priority_range(),
            Some(range(
                PriorityAtom::Number(1),
                PriorityAtom::Number(9),
                PriorityAtom::Number(5)
            ))
        );
        assert_eq!(
            priorities_value(range(
                PriorityAtom::Letter('C'),
                PriorityAtom::Letter('A'),
                PriorityAtom::Letter('B')
            )),
            Err(OperationError::InvalidPriorityRange(
                PriorityProblem::Reversed
            ))
        );
        assert_eq!(
            priorities_value(range(
                PriorityAtom::Letter('A'),
                PriorityAtom::Letter('C'),
                PriorityAtom::Letter('E')
            )),
            Err(OperationError::InvalidPriorityRange(
                PriorityProblem::DefaultOutside
            ))
        );
    }
}
