//! Property-drawer and planning-line ops.

use super::empty_edit_set;
use super::locate::resolve_task;
use super::{ClockInput, PlanningPatch, PropertyEdit, SlotPatch, TimestampInput, map_synthesis};
use crate::ast::{
    AstNode, HasParts, InsertPoint, Planning, PlanningPart, PropertyDrawer, Timestamp,
};
use crate::edit::EditSet;
use crate::writer::{
    NodePropertySpec, PlanningKeywordSpec, is_valid_property_key, render_node_property,
    render_planning_line, render_planning_slot, render_property_drawer, wrap_insert,
};
use crate::{Bias, Document, NodeRef, OperationError, OrgSyntaxKind, TextRange};

pub(super) fn compile_set_property(
    doc: &Document,
    target: NodeRef,
    key: &str,
    edit: &PropertyEdit,
) -> Result<EditSet, OperationError> {
    if !is_valid_property_key(key) {
        return Err(OperationError::InvalidPropertyKey(key.to_string()));
    }
    let (drawer, insert) = if target.kind == OrgSyntaxKind::DOCUMENT {
        (
            doc.file_property_drawer(),
            doc.file_property_drawer_insert_point(),
        )
    } else {
        let task = resolve_task(doc, target)?;
        (task.property_drawer(), task.property_drawer_insert_point())
    };
    match edit {
        PropertyEdit::Delete => compile_property_delete(doc, drawer.as_ref(), key),
        PropertyEdit::Set { value } => {
            compile_property_set(doc, drawer.as_ref(), insert, key, value.as_deref(), false)
        }
        PropertyEdit::Append { value } => {
            compile_property_set(doc, drawer.as_ref(), insert, key, Some(value), true)
        }
    }
}

fn compile_property_delete(
    doc: &Document,
    drawer: Option<&PropertyDrawer>,
    key: &str,
) -> Result<EditSet, OperationError> {
    let Some(drawer) = drawer else {
        return Ok(empty_edit_set(doc.source()));
    };
    let Some(np) = drawer.get(key) else {
        return Ok(empty_edit_set(doc.source()));
    };
    let remaining = drawer.properties().count();
    let range = if remaining <= 1 {
        drawer.range()
    } else {
        np.range()
    };
    Ok(EditSet::single(doc.source(), range, "")?)
}

fn compile_property_set(
    doc: &Document,
    drawer: Option<&PropertyDrawer>,
    insert: InsertPoint,
    key: &str,
    value: Option<&str>,
    append: bool,
) -> Result<EditSet, OperationError> {
    if matches!(value, Some(v) if v.is_empty() || v.contains(['\n', '\r'])) {
        return Err(OperationError::InvalidPropertyValue(key.to_string()));
    }
    if let Some(drawer) = drawer {
        if let Some(np) = drawer.get(key) {
            if np.is_append() == append && np.value().as_deref() == value {
                return Ok(empty_edit_set(doc.source()));
            }
            let base = np.written_base_key();
            let line = render_node_property(NodePropertySpec {
                key: &base,
                value,
                append,
            })
            .map_err(map_synthesis)?;
            return Ok(EditSet::single(doc.source(), np.range(), line)?);
        }
        let line =
            render_node_property(NodePropertySpec { key, value, append }).map_err(map_synthesis)?;
        let dest = drawer.new_property_insert_point();
        return Ok(EditSet::single(
            doc.source(),
            TextRange::empty(dest.offset()),
            wrap_insert(dest, &line),
        )?);
    }
    let drawer = render_property_drawer(&[NodePropertySpec { key, value, append }])
        .map_err(map_synthesis)?;
    Ok(EditSet::single(
        doc.source(),
        TextRange::empty(insert.offset()),
        wrap_insert(insert, &drawer),
    )?)
}

/// A clock line first in the entry's drawer named `drawer`, the drawer
/// written with it where a log drawer goes when there is none. The result
/// is read back: the entry's drawer of that name holds the line first.
pub(super) fn compile_insert_clock(
    doc: &Document,
    target: NodeRef,
    drawer: &str,
    clock: &ClockInput,
) -> Result<EditSet, OperationError> {
    let task = resolve_task(doc, target)?;
    if drawer.is_empty()
        || !drawer
            .chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
    {
        return Err(OperationError::InvalidText);
    }
    let line = crate::clock(clock)?;
    let (dest, text) = match task.drawer(drawer) {
        Some(d) => (d.log_prepend_insert_point(), format!("{line}\n")),
        None => (
            task.log_drawer_insert_point(),
            format!(":{drawer}:\n{line}\n:END:\n"),
        ),
    };
    let set = EditSet::single(
        doc.source(),
        TextRange::empty(dest.offset()),
        wrap_insert(dest, &text),
    )?;
    let after = crate::parse_with(&set.apply_to_text(doc.source()), doc.config());
    let start = set.map_offset(task.syntax().text_range().start(), Bias::Right);
    let reads = after
        .root()
        .descendants()
        .filter(|n| {
            matches!(
                n.kind(),
                OrgSyntaxKind::OUTLINE | OrgSyntaxKind::INLINE_TASK
            ) && n.text_range().start() == start
        })
        .find_map(|n| match n.kind() {
            OrgSyntaxKind::OUTLINE => crate::Outline::cast(n).map(crate::Task::from),
            _ => crate::InlineTask::cast(n).map(crate::Task::from),
        })
        .and_then(|t| t.drawer(drawer))
        .and_then(|d| d.syntax().descendants().find_map(crate::Clock::cast))
        .is_some_and(|c| after.slice(c.range()).trim_end() == line);
    if !reads {
        return Err(OperationError::NotAllowedHere {
            kind: OrgSyntaxKind::CLOCK,
            scope: task.syntax().kind(),
        });
    }
    Ok(set)
}

pub(super) fn compile_set_planning(
    doc: &Document,
    target: NodeRef,
    patch: &PlanningPatch,
) -> Result<EditSet, OperationError> {
    let task = resolve_task(doc, target)?;
    if matches!(
        (&patch.deadline, &patch.scheduled, &patch.closed),
        (SlotPatch::Keep, SlotPatch::Keep, SlotPatch::Keep)
    ) {
        return Ok(empty_edit_set(doc.source()));
    }

    let planning = task.planning();
    let effective = effective_slots(doc, planning.as_ref(), patch)?;
    if effective.is_empty() {
        return match planning.as_ref() {
            Some(p) => Ok(EditSet::single(doc.source(), p.range(), "")?),
            None => Ok(empty_edit_set(doc.source())),
        };
    }

    let Some(p) = planning.as_ref() else {
        let line = render_planning_line(&effective).map_err(map_synthesis)?;
        let dest = task.planning_insert_point();
        return Ok(EditSet::single(
            doc.source(),
            TextRange::empty(dest.offset()),
            wrap_insert(dest, &line),
        )?);
    };

    let timestamped = usize::from(p.deadline().is_some())
        + usize::from(p.scheduled().is_some())
        + usize::from(p.closed().is_some());
    let mut only: Option<(PlanningPart, &SlotPatch<TimestampInput>)> = None;
    let mut rebuild = timestamped == 0;
    for (part, slot) in patch_slots(patch) {
        if matches!(slot, SlotPatch::Keep) {
            continue;
        }
        if only.is_some() {
            rebuild = true;
            break;
        }
        only = Some((part, slot));
        if matches!(slot, SlotPatch::Clear) && p.slot_is_bare(part) {
            rebuild = true;
        }
    }
    if rebuild {
        let line = render_planning_line(&effective).map_err(map_synthesis)?;
        return Ok(EditSet::single(doc.source(), p.range(), line)?);
    }
    match only {
        Some((part, SlotPatch::Clear)) => surgical_clear(doc, p, part),
        Some((part, SlotPatch::Set(_))) => {
            let Some((_, ts)) = effective.iter().find(|(k, _)| *k == spec_kind(part)) else {
                unreachable!("Set slot is in effective");
            };
            surgical_set(doc, p, part, ts)
        }
        Some((_, SlotPatch::Keep)) | None => {
            unreachable!("all-Keep returned empty; rebuild handled above")
        }
    }
}

fn surgical_clear(
    doc: &Document,
    planning: &Planning,
    part: PlanningPart,
) -> Result<EditSet, OperationError> {
    let Some(range) = planning.part_removal_range(part) else {
        unreachable!("surgical Clear of a timestamped slot has a removal range");
    };
    Ok(EditSet::single(doc.source(), range, "")?)
}

fn surgical_set(
    doc: &Document,
    planning: &Planning,
    part: PlanningPart,
    ts: &str,
) -> Result<EditSet, OperationError> {
    if let Some(existing) = timestamp_of(planning, part) {
        if doc.slice(existing.range()) == ts {
            return Ok(empty_edit_set(doc.source()));
        }
        return Ok(EditSet::single(
            doc.source(),
            existing.range(),
            ts.to_string(),
        )?);
    }
    let dest = planning
        .part_insert_point(part)
        .expect("absent planning slot has an insert dest");
    let body = if planning.slot_is_bare(part) {
        ts.to_string()
    } else {
        render_planning_slot(spec_kind(part), ts)
    };
    Ok(EditSet::single(
        doc.source(),
        TextRange::empty(dest.offset()),
        wrap_insert(dest, &body),
    )?)
}

fn patch_slots(patch: &PlanningPatch) -> [(PlanningPart, &SlotPatch<TimestampInput>); 3] {
    [
        (PlanningPart::Deadline, &patch.deadline),
        (PlanningPart::Scheduled, &patch.scheduled),
        (PlanningPart::Closed, &patch.closed),
    ]
}

fn effective_slots(
    doc: &Document,
    planning: Option<&Planning>,
    patch: &PlanningPatch,
) -> Result<Vec<(PlanningKeywordSpec, String)>, OperationError> {
    let mut out = Vec::new();
    for (part, slot) in patch_slots(patch) {
        match slot {
            SlotPatch::Keep => {
                if let Some(p) = planning
                    && let Some(ts) = timestamp_of(p, part)
                {
                    out.push((spec_kind(part), doc.slice(ts.range()).to_string()));
                }
            }
            SlotPatch::Clear => {}
            SlotPatch::Set(input) => {
                out.push((spec_kind(part), render_input(input)?));
            }
        }
    }
    Ok(out)
}

fn render_input(input: &TimestampInput) -> Result<String, OperationError> {
    crate::writer::timestamp(input)
}

fn timestamp_of(planning: &Planning, part: PlanningPart) -> Option<Timestamp> {
    match part {
        PlanningPart::Deadline => planning.deadline(),
        PlanningPart::Scheduled => planning.scheduled(),
        PlanningPart::Closed => planning.closed(),
    }
}

fn spec_kind(part: PlanningPart) -> PlanningKeywordSpec {
    match part {
        PlanningPart::Deadline => PlanningKeywordSpec::Deadline,
        PlanningPart::Scheduled => PlanningKeywordSpec::Scheduled,
        PlanningPart::Closed => PlanningKeywordSpec::Closed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{AstNode, HasParts, Heading, Outline, PlanningPart};
    use crate::operation::compile_write;
    use crate::{
        NodeRef, Operation, OrgSyntaxKind, TimestampPoint, TimestampProblem, TimestampShape,
        compile, compile_all, parse,
    };

    fn first_heading(doc: &Document) -> Heading {
        doc.map::<Heading>().next().expect("heading")
    }

    fn heading_ref(doc: &Document) -> NodeRef {
        NodeRef::of(&first_heading(doc))
    }

    fn ymd(year: u16, month: u8, day: u8) -> TimestampInput {
        TimestampInput {
            shape: TimestampShape::Active,
            start: Some(TimestampPoint {
                year,
                month,
                day,
                hour: None,
                minute: None,
            }),
            end: None,
            repeater: None,
            delay: None,
            diary_sexp: None,
            day_name: None,
            end_day_name: None,
        }
    }

    fn inactive_ymd(year: u16, month: u8, day: u8) -> TimestampInput {
        TimestampInput {
            shape: TimestampShape::Inactive,
            start: Some(TimestampPoint {
                year,
                month,
                day,
                hour: Some(12),
                minute: Some(0),
            }),
            end: None,
            repeater: None,
            delay: None,
            diary_sexp: None,
            day_name: None,
            end_day_name: None,
        }
    }

    fn running(hour: u8) -> ClockInput {
        let mut timestamp = inactive_ymd(2026, 11, 30);
        if let Some(start) = timestamp.start.as_mut() {
            start.hour = Some(hour);
        }
        ClockInput {
            timestamp,
            minutes: None,
        }
    }

    fn insert_clock(src: &str, clock: ClockInput) -> String {
        let doc = parse(src);
        compile_write(
            &doc,
            &Operation::InsertClock {
                target: heading_ref(&doc),
                drawer: "LOGBOOK".to_owned(),
                clock,
            },
        )
        .1
    }

    #[test]
    fn a_clock_line_goes_first_in_the_logbook() {
        assert_eq!(
            insert_clock("* T\n:LOGBOOK:\nCLOCK: => 1:00\n:END:\nText\n", running(9)),
            "* T\n:LOGBOOK:\nCLOCK: [2026-11-30 09:00]\nCLOCK: => 1:00\n:END:\nText\n"
        );
    }

    #[test]
    fn a_logbook_is_made_where_org_makes_one() {
        assert_eq!(
            insert_clock("* T\nText\n", running(9)),
            "* T\n:LOGBOOK:\nCLOCK: [2026-11-30 09:00]\n:END:\nText\n"
        );
        assert_eq!(
            insert_clock(
                "* T\nSCHEDULED: <2026-11-30>\n:PROPERTIES:\n:A: 1\n:END:\n",
                running(9)
            ),
            "* T\nSCHEDULED: <2026-11-30>\n:PROPERTIES:\n:A: 1\n:END:\n:LOGBOOK:\nCLOCK: [2026-11-30 09:00]\n:END:\n"
        );
        assert_eq!(
            insert_clock("* T", running(9)),
            "* T\n:LOGBOOK:\nCLOCK: [2026-11-30 09:00]\n:END:\n"
        );
    }

    #[test]
    fn a_clock_refuses_a_drawer_name_and_a_wrong_shape() {
        let doc = parse("* T\n");
        let op = |drawer: &str, clock: ClockInput| Operation::InsertClock {
            target: heading_ref(&doc),
            drawer: drawer.to_owned(),
            clock,
        };
        assert_eq!(
            compile(&doc, &op("LOG BOOK", running(9))).err(),
            Some(OperationError::InvalidText)
        );
        let mut wrong = running(9);
        wrong.minutes = Some(3);
        assert_eq!(
            compile(&doc, &op("LOGBOOK", wrong)).err(),
            Some(OperationError::InvalidClock)
        );
    }

    fn patch(
        deadline: SlotPatch<TimestampInput>,
        scheduled: SlotPatch<TimestampInput>,
        closed: SlotPatch<TimestampInput>,
    ) -> PlanningPatch {
        PlanningPatch {
            deadline,
            scheduled,
            closed,
        }
    }

    fn set_prop(target: NodeRef, key: &str, edit: PropertyEdit) -> Operation {
        Operation::SetProperty {
            target,
            key: key.to_string(),
            edit,
        }
    }

    fn set_plan(target: NodeRef, patch: PlanningPatch) -> Operation {
        Operation::SetPlanning {
            target,
            patch: Box::new(patch),
        }
    }

    #[test]
    fn set_property_on_the_file_writes_its_own_drawer() {
        let doc = parse("#+TITLE: T\n\nText.\n* H\n");
        let target = NodeRef::at(crate::TextSize::from(0), OrgSyntaxKind::DOCUMENT);
        let (_, text) = compile_write(
            &doc,
            &set_prop(
                target,
                "ID",
                PropertyEdit::Set {
                    value: Some("abc".into()),
                },
            ),
        );
        assert_eq!(
            text,
            ":PROPERTIES:\n:ID: abc\n:END:\n#+TITLE: T\n\nText.\n* H\n"
        );
        let doc = parse(&text);
        assert_eq!(
            doc.file_property_drawer()
                .unwrap()
                .get("ID")
                .unwrap()
                .value()
                .as_deref(),
            Some("abc")
        );

        let doc = parse(":PROPERTIES:\n:AREA: home\n:END:\n#+TITLE: T\n");
        let (_, text) = compile_write(
            &doc,
            &set_prop(
                target,
                "ID",
                PropertyEdit::Set {
                    value: Some("abc".into()),
                },
            ),
        );
        assert_eq!(
            text,
            ":PROPERTIES:\n:AREA: home\n:ID: abc\n:END:\n#+TITLE: T\n"
        );

        let doc = parse("");
        let (_, text) = compile_write(
            &doc,
            &set_prop(
                target,
                "ID",
                PropertyEdit::Set {
                    value: Some("abc".into()),
                },
            ),
        );
        assert_eq!(text, ":PROPERTIES:\n:ID: abc\n:END:\n");
    }

    #[test]
    fn append_writes_a_plus_line_and_keeps_one_in_its_spelling() {
        let append = |src: &str, v: &str| {
            let doc = parse(src);
            compile_write(
                &doc,
                &set_prop(
                    heading_ref(&doc),
                    "header-args",
                    PropertyEdit::Append { value: v.into() },
                ),
            )
            .1
        };
        assert_eq!(
            append("* H\n", ":session s"),
            "* H\n:PROPERTIES:\n:header-args+: :session s\n:END:\n"
        );
        assert_eq!(
            append("* H\n:PROPERTIES:\n:ID: x\n:END:\n", ":dir /a"),
            "* H\n:PROPERTIES:\n:ID: x\n:header-args+: :dir /a\n:END:\n"
        );
        assert_eq!(
            append(
                "* H\n:PROPERTIES:\n:header-args+: :dir /a\n:END:\n",
                ":dir /b"
            ),
            "* H\n:PROPERTIES:\n:header-args+: :dir /b\n:END:\n"
        );
    }

    #[test]
    fn set_property_insert_drawer_valueless() {
        let doc = parse("* H\n");
        let (set, text) = compile_write(
            &doc,
            &set_prop(heading_ref(&doc), "KEY", PropertyEdit::Set { value: None }),
        );
        assert!(set.edits()[0].range.is_empty());
        assert_eq!(
            set.edits()[0].range.start(),
            first_heading(&doc).range().end()
        );
        assert_eq!(text, "* H\n:PROPERTIES:\n:KEY:\n:END:\n");
    }

    #[test]
    fn set_property_valued_valueless_roundtrip_and_last_delete() {
        let doc = parse("* H\n:PROPERTIES:\n:FOO: v\n:END:\n");
        let target = heading_ref(&doc);
        let (_, text) = compile_write(
            &doc,
            &set_prop(target, "FOO", PropertyEdit::Set { value: None }),
        );
        assert_eq!(text, "* H\n:PROPERTIES:\n:FOO:\n:END:\n");

        let doc = parse(&text);
        let (_, text) = compile_write(
            &doc,
            &set_prop(
                heading_ref(&doc),
                "FOO",
                PropertyEdit::Set {
                    value: Some("v".into()),
                },
            ),
        );
        assert_eq!(text, "* H\n:PROPERTIES:\n:FOO: v\n:END:\n");

        let doc = parse("* H\n:PROPERTIES:\n:KEY:\n:END:\n");
        let (set, text) = compile_write(
            &doc,
            &set_prop(heading_ref(&doc), "KEY", PropertyEdit::Delete),
        );
        assert_eq!(
            set.edits()[0].range,
            doc.root_outlines()
                .next()
                .unwrap()
                .property_drawer()
                .unwrap()
                .range()
        );
        assert_eq!(text, "* H\n");
    }

    #[test]
    fn set_property_drops_plus_on_update() {
        let doc = parse("* H\n:PROPERTIES:\n:FOO+: v\n:END:\n");
        let (_, text) = compile_write(
            &doc,
            &set_prop(
                heading_ref(&doc),
                "FOO",
                PropertyEdit::Set {
                    value: Some("v".into()),
                },
            ),
        );
        assert_eq!(text, "* H\n:PROPERTIES:\n:FOO: v\n:END:\n");
    }

    #[test]
    fn set_property_preserves_written_case_and_inserts_caller_spelling() {
        let doc = parse("* H\n:PROPERTIES:\n:foo: v\n:END:\n");
        let (_, text) = compile_write(
            &doc,
            &set_prop(
                heading_ref(&doc),
                "FOO",
                PropertyEdit::Set {
                    value: Some("w".into()),
                },
            ),
        );
        assert_eq!(text, "* H\n:PROPERTIES:\n:foo: w\n:END:\n");

        let doc = parse("* H\n:PROPERTIES:\n:FOO: v\n:END:\n");
        let (_, text) = compile_write(
            &doc,
            &set_prop(
                heading_ref(&doc),
                "BAR",
                PropertyEdit::Set {
                    value: Some("x".into()),
                },
            ),
        );
        assert_eq!(text, "* H\n:PROPERTIES:\n:FOO: v\n:BAR: x\n:END:\n");
    }

    #[test]
    fn set_property_delete_one_of_two_keeps_drawer() {
        let doc = parse("* H\n:PROPERTIES:\n:A: 1\n:B: 2\n:END:\n");
        let (_, text) = compile_write(
            &doc,
            &set_prop(heading_ref(&doc), "A", PropertyEdit::Delete),
        );
        assert_eq!(text, "* H\n:PROPERTIES:\n:B: 2\n:END:\n");
    }

    #[test]
    fn set_property_noop_and_invalid() {
        let doc = parse("* H\n:PROPERTIES:\n:FOO: v\n:END:\n");
        let target = heading_ref(&doc);
        let set = compile(
            &doc,
            &set_prop(
                target,
                "FOO",
                PropertyEdit::Set {
                    value: Some("v".into()),
                },
            ),
        )
        .expect("no-op");
        assert!(set.is_empty());

        let set = compile(&doc, &set_prop(target, "MISSING", PropertyEdit::Delete))
            .expect("missing delete");
        assert!(set.is_empty());

        let err = compile(
            &doc,
            &set_prop(
                target,
                "FOO",
                PropertyEdit::Set {
                    value: Some(String::new()),
                },
            ),
        )
        .unwrap_err();
        assert!(matches!(err, OperationError::InvalidPropertyValue(s) if s == "FOO"));

        let err = compile(
            &doc,
            &set_prop(
                target,
                "FOO",
                PropertyEdit::Set {
                    value: Some("a\nb".into()),
                },
            ),
        )
        .unwrap_err();
        assert!(matches!(err, OperationError::InvalidPropertyValue(_)));

        let err = compile(&doc, &set_prop(target, "FOO+", PropertyEdit::Delete)).unwrap_err();
        assert!(matches!(err, OperationError::InvalidPropertyKey(s) if s == "FOO+"));

        for key in ["END", "end", ""] {
            let err = compile(&doc, &set_prop(target, key, PropertyEdit::Delete)).unwrap_err();
            assert!(
                matches!(err, OperationError::InvalidPropertyKey(s) if s == key),
                "{key:?}"
            );
        }
    }

    #[test]
    fn set_planning_canonical_set_and_keep_locale() {
        let doc = parse("* H\n");
        let (_, text) = compile_write(
            &doc,
            &set_plan(
                heading_ref(&doc),
                patch(
                    SlotPatch::Keep,
                    SlotPatch::Set(ymd(2020, 1, 1)),
                    SlotPatch::Keep,
                ),
            ),
        );
        assert_eq!(text, "* H\nSCHEDULED: <2020-01-01>\n");

        let doc = parse("* H\nSCHEDULED: <2020-01-01 Mi>\n");
        let (_, text) = compile_write(
            &doc,
            &set_plan(
                heading_ref(&doc),
                patch(
                    SlotPatch::Set(ymd(2020, 1, 2)),
                    SlotPatch::Keep,
                    SlotPatch::Set(inactive_ymd(2020, 1, 3)),
                ),
            ),
        );
        assert_eq!(
            text,
            "* H\nDEADLINE: <2020-01-02> SCHEDULED: <2020-01-01 Mi> CLOSED: [2020-01-03 12:00]\n"
        );
        assert!(text.contains("<2020-01-01 Mi>"));
    }

    #[test]
    fn set_planning_bare_rebuild_and_all_clear() {
        let doc = parse("* H\nDEADLINE:\n");
        let (_, text) = compile_write(
            &doc,
            &set_plan(
                heading_ref(&doc),
                patch(
                    SlotPatch::Keep,
                    SlotPatch::Set(ymd(2020, 1, 1)),
                    SlotPatch::Keep,
                ),
            ),
        );
        assert_eq!(text, "* H\nSCHEDULED: <2020-01-01>\n");

        let doc = parse("* H\nSCHEDULED:\n");
        let (set, text) = compile_write(
            &doc,
            &set_plan(
                heading_ref(&doc),
                patch(SlotPatch::Clear, SlotPatch::Clear, SlotPatch::Clear),
            ),
        );
        assert_eq!(
            set.edits()[0].range,
            doc.root_outlines()
                .next()
                .unwrap()
                .planning()
                .unwrap()
                .range()
        );
        assert_eq!(text, "* H\n");
    }

    #[test]
    fn set_planning_fill_in_and_surgical_timestamp() {
        let doc = parse("* H\nSCHEDULED: <2020-01-01 Wed> DEADLINE:\n");
        let (set, text) = compile_write(
            &doc,
            &set_plan(
                heading_ref(&doc),
                patch(
                    SlotPatch::Set(ymd(2020, 1, 2)),
                    SlotPatch::Keep,
                    SlotPatch::Keep,
                ),
            ),
        );
        assert!(set.edits()[0].range.is_empty());
        assert_eq!(
            text,
            "* H\nSCHEDULED: <2020-01-01 Wed> DEADLINE: <2020-01-02>\n"
        );
        assert_eq!(text.matches("DEADLINE:").count(), 1);

        let doc = parse("* H\nscheduled: <2020-01-01 Wed>\n");
        let (set, text) = compile_write(
            &doc,
            &set_plan(
                heading_ref(&doc),
                patch(
                    SlotPatch::Keep,
                    SlotPatch::Set(ymd(2020, 1, 2)),
                    SlotPatch::Keep,
                ),
            ),
        );
        let p = doc.root_outlines().next().unwrap().planning().unwrap();
        assert_eq!(set.edits()[0].range, p.scheduled().unwrap().range());
        assert_eq!(text, "* H\nscheduled: <2020-01-02>\n");

        let doc = parse("* H\nDEADLINE: <2020-01-01 Wed> SCHEDULED:\n");
        let (set, text) = compile_write(
            &doc,
            &set_plan(
                heading_ref(&doc),
                patch(
                    SlotPatch::Keep,
                    SlotPatch::Set(ymd(2020, 1, 2)),
                    SlotPatch::Keep,
                ),
            ),
        );
        assert!(set.edits()[0].range.is_empty());
        assert_eq!(
            text,
            "* H\nDEADLINE: <2020-01-01 Wed> SCHEDULED: <2020-01-02>\n"
        );
        assert_eq!(text.matches("SCHEDULED:").count(), 1);
    }

    #[test]
    fn set_planning_clear_one_of_two_and_last() {
        let doc = parse("* H\nSCHEDULED: <2020-01-01 Wed> DEADLINE: <2020-01-02 Thu>\n");
        let p = doc.root_outlines().next().unwrap().planning().unwrap();
        let (set, text) = compile_write(
            &doc,
            &set_plan(
                heading_ref(&doc),
                patch(SlotPatch::Clear, SlotPatch::Keep, SlotPatch::Keep),
            ),
        );
        assert_eq!(
            set.edits()[0].range,
            p.part_removal_range(PlanningPart::Deadline).unwrap()
        );
        assert!(!text.contains("DEADLINE"));
        assert!(text.contains("SCHEDULED: <2020-01-01 Wed>"));

        let doc = parse("* H\nSCHEDULED: <2020-01-01 Wed>\n");
        let (_, text) = compile_write(
            &doc,
            &set_plan(
                heading_ref(&doc),
                patch(SlotPatch::Keep, SlotPatch::Clear, SlotPatch::Keep),
            ),
        );
        assert_eq!(text, "* H\n");
    }

    #[test]
    fn set_planning_eof_lead_and_keep_noop() {
        let doc = parse("* H");
        let dest = doc.root_outlines().next().unwrap().planning_insert_point();
        let (set, text) = compile_write(
            &doc,
            &set_plan(
                heading_ref(&doc),
                patch(
                    SlotPatch::Keep,
                    SlotPatch::Set(ymd(2020, 1, 1)),
                    SlotPatch::Keep,
                ),
            ),
        );
        assert!(set.edits()[0].range.is_empty());
        assert_eq!(set.edits()[0].range.start(), dest.offset());
        assert_eq!(text, "* H\nSCHEDULED: <2020-01-01>\n");

        let doc = parse("* H\nSCHEDULED: <2020-01-01>\n");
        let set = compile(
            &doc,
            &set_plan(
                heading_ref(&doc),
                patch(SlotPatch::Keep, SlotPatch::Keep, SlotPatch::Keep),
            ),
        )
        .expect("all keep");
        assert!(set.is_empty());

        let doc = parse("* H\nDEADLINE:\n");
        let set = compile(
            &doc,
            &set_plan(
                heading_ref(&doc),
                patch(SlotPatch::Keep, SlotPatch::Keep, SlotPatch::Keep),
            ),
        )
        .expect("bare all-keep");
        assert!(set.is_empty());

        let doc = parse("* H\n");
        let set = compile(
            &doc,
            &set_plan(
                heading_ref(&doc),
                patch(SlotPatch::Clear, SlotPatch::Clear, SlotPatch::Clear),
            ),
        )
        .expect("clear absent");
        assert!(set.is_empty());
    }

    #[test]
    fn set_planning_invalid_timestamp() {
        let doc = parse("* H\n");
        let bad = TimestampInput {
            shape: TimestampShape::Active,
            start: None,
            end: None,
            repeater: None,
            delay: None,
            diary_sexp: None,
            day_name: None,
            end_day_name: None,
        };
        let err = compile(
            &doc,
            &set_plan(
                heading_ref(&doc),
                patch(SlotPatch::Keep, SlotPatch::Set(bad), SlotPatch::Keep),
            ),
        )
        .unwrap_err();
        assert_eq!(
            err,
            OperationError::InvalidTimestamp(TimestampProblem::MissingStart)
        );
    }

    #[test]
    fn compile_all_property_and_planning_both_absent_conflict() {
        let doc = parse("* H\n");
        let target = heading_ref(&doc);
        let err = compile_all(
            &doc,
            &[
                set_prop(target, "KEY", PropertyEdit::Set { value: None }),
                set_plan(
                    target,
                    patch(
                        SlotPatch::Keep,
                        SlotPatch::Set(ymd(2020, 1, 1)),
                        SlotPatch::Keep,
                    ),
                ),
            ],
        )
        .unwrap_err();
        assert_eq!(
            err,
            OperationError::ConflictingInserts {
                offset: first_heading(&doc).range().end()
            }
        );

        let doc = parse("* H\nSCHEDULED: <2020-01-01 Wed>\n");
        let target = heading_ref(&doc);
        let set = compile_all(
            &doc,
            &[
                set_prop(target, "KEY", PropertyEdit::Set { value: None }),
                set_plan(
                    target,
                    patch(
                        SlotPatch::Set(ymd(2020, 1, 2)),
                        SlotPatch::Keep,
                        SlotPatch::Keep,
                    ),
                ),
            ],
        )
        .expect("planning present: dests differ");
        assert_eq!(
            set.apply_to_text(doc.source()),
            "* H\nSCHEDULED: <2020-01-01 Wed> DEADLINE: <2020-01-02>\n:PROPERTIES:\n:KEY:\n:END:\n"
        );
    }

    #[test]
    fn heading_sugar_and_inline_task_metadata() {
        let doc = parse("* H\n");
        let outline: Outline = doc.root_outlines().next().unwrap();
        let (_, text) = compile_write(
            &doc,
            &set_plan(
                NodeRef::of(&outline.heading()),
                patch(
                    SlotPatch::Keep,
                    SlotPatch::Set(ymd(2020, 1, 1)),
                    SlotPatch::Keep,
                ),
            ),
        );
        assert_eq!(text, "* H\nSCHEDULED: <2020-01-01>\n");

        let src = "*************** T\n*************** END\n";
        let doc = parse(src);
        let it = doc.map::<crate::ast::InlineTask>().next().unwrap();
        let (_, text) = compile_write(
            &doc,
            &set_prop(
                NodeRef::of(&it),
                "ID",
                PropertyEdit::Set {
                    value: Some("x".into()),
                },
            ),
        );
        assert_eq!(
            text,
            "*************** T\n:PROPERTIES:\n:ID: x\n:END:\n*************** END\n"
        );
    }

    #[test]
    fn set_planning_missing_kind_appends_slot() {
        let doc = parse("* H\nSCHEDULED: <2020-01-01 Wed>\n");
        let (_, text) = compile_write(
            &doc,
            &set_plan(
                heading_ref(&doc),
                patch(
                    SlotPatch::Set(ymd(2020, 1, 2)),
                    SlotPatch::Keep,
                    SlotPatch::Keep,
                ),
            ),
        );
        assert_eq!(
            text,
            "* H\nSCHEDULED: <2020-01-01 Wed> DEADLINE: <2020-01-02>\n"
        );
    }

    #[test]
    fn set_planning_set_same_stamp_is_noop() {
        let doc = parse("* H\nSCHEDULED: <2020-01-01>\n");
        let set = compile(
            &doc,
            &set_plan(
                heading_ref(&doc),
                patch(
                    SlotPatch::Keep,
                    SlotPatch::Set(ymd(2020, 1, 1)),
                    SlotPatch::Keep,
                ),
            ),
        )
        .expect("canonical same bytes");
        assert!(set.is_empty());
    }

    #[test]
    fn set_property_on_outline_kind() {
        let doc = parse("* H\n");
        let o = doc.root_outlines().next().unwrap();
        let (_, text) = compile_write(
            &doc,
            &set_prop(
                NodeRef::of(&o),
                "ID",
                PropertyEdit::Set {
                    value: Some("abc".into()),
                },
            ),
        );
        assert_eq!(text, "* H\n:PROPERTIES:\n:ID: abc\n:END:\n");
    }

    #[test]
    fn metadata_stale_and_wrong_kind() {
        let doc = parse("* H\nbody\n");
        let err = compile(
            &doc,
            &set_prop(
                NodeRef::at(crate::TextSize::from(99), OrgSyntaxKind::OUTLINE),
                "K",
                PropertyEdit::Delete,
            ),
        )
        .unwrap_err();
        assert_eq!(err, OperationError::StaleTarget);

        let body_off = crate::TextSize::from(
            u32::try_from(doc.source().find("body").expect("body")).expect("offset"),
        );
        let err = compile(
            &doc,
            &set_plan(
                NodeRef::at(body_off, OrgSyntaxKind::PARAGRAPH),
                patch(SlotPatch::Keep, SlotPatch::Keep, SlotPatch::Clear),
            ),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            OperationError::WrongKind { actual, .. } if actual == OrgSyntaxKind::PARAGRAPH
        ));
    }

    #[test]
    fn set_planning_clear_bare_while_stamp_remains_rebuilds() {
        let doc = parse("* H\nSCHEDULED: <2020-01-01 Wed> DEADLINE:\n");
        let p = doc.root_outlines().next().unwrap().planning().unwrap();
        let (set, text) = compile_write(
            &doc,
            &set_plan(
                heading_ref(&doc),
                patch(SlotPatch::Clear, SlotPatch::Keep, SlotPatch::Keep),
            ),
        );
        assert_eq!(set.edits()[0].range, p.range());
        assert_eq!(text, "* H\nSCHEDULED: <2020-01-01 Wed>\n");
    }

    #[test]
    fn set_property_delete_last_valued_removes_drawer() {
        let doc = parse("* H\n:PROPERTIES:\n:FOO: v\n:END:\n");
        let drawer = doc
            .root_outlines()
            .next()
            .unwrap()
            .property_drawer()
            .unwrap();
        let (set, text) = compile_write(
            &doc,
            &set_prop(heading_ref(&doc), "FOO", PropertyEdit::Delete),
        );
        assert_eq!(set.edits()[0].range, drawer.range());
        assert_eq!(text, "* H\n");
    }

    #[test]
    fn set_planning_clear_plus_set_rebuilds_line() {
        let doc = parse("* H\nSCHEDULED: <2020-01-01 Wed> DEADLINE: <2020-01-02 Thu>\n");
        let p = doc.root_outlines().next().unwrap().planning().unwrap();
        let (set, text) = compile_write(
            &doc,
            &set_plan(
                heading_ref(&doc),
                patch(
                    SlotPatch::Set(ymd(2020, 1, 3)),
                    SlotPatch::Clear,
                    SlotPatch::Keep,
                ),
            ),
        );
        assert_eq!(set.len(), 1);
        assert_eq!(set.edits()[0].range, p.range());
        assert_eq!(text, "* H\nDEADLINE: <2020-01-03>\n");
        assert!(!text.contains("SCHEDULED"));
    }

    #[test]
    fn set_planning_set_writes_the_date_without_its_day_name() {
        let doc = parse("* H\nSCHEDULED: <2020-01-01 Mi>\n");
        let p = doc.root_outlines().next().unwrap().planning().unwrap();
        let (set, text) = compile_write(
            &doc,
            &set_plan(
                heading_ref(&doc),
                patch(
                    SlotPatch::Keep,
                    SlotPatch::Set(ymd(2020, 1, 1)),
                    SlotPatch::Keep,
                ),
            ),
        );
        assert_eq!(set.edits()[0].range, p.scheduled().unwrap().range());
        assert_eq!(text, "* H\nSCHEDULED: <2020-01-01>\n");
    }

    #[test]
    fn property_and_planning_insert_dests_with_the_other_present() {
        let doc = parse("* H\nSCHEDULED: <2020-01-01 Wed>\n");
        let dest = doc
            .root_outlines()
            .next()
            .unwrap()
            .property_drawer_insert_point();
        let (set, text) = compile_write(
            &doc,
            &set_prop(heading_ref(&doc), "KEY", PropertyEdit::Set { value: None }),
        );
        assert!(set.edits()[0].range.is_empty());
        assert_eq!(set.edits()[0].range.start(), dest.offset());
        assert_eq!(
            text,
            "* H\nSCHEDULED: <2020-01-01 Wed>\n:PROPERTIES:\n:KEY:\n:END:\n"
        );

        let doc = parse("* H\n:PROPERTIES:\n:FOO: v\n:END:\n");
        let dest = doc.root_outlines().next().unwrap().planning_insert_point();
        let (set, text) = compile_write(
            &doc,
            &set_plan(
                heading_ref(&doc),
                patch(
                    SlotPatch::Keep,
                    SlotPatch::Set(ymd(2020, 1, 1)),
                    SlotPatch::Keep,
                ),
            ),
        );
        assert!(set.edits()[0].range.is_empty());
        assert_eq!(set.edits()[0].range.start(), dest.offset());
        assert_eq!(
            text,
            "* H\nSCHEDULED: <2020-01-01>\n:PROPERTIES:\n:FOO: v\n:END:\n"
        );
    }
}
