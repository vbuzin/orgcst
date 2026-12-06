//! Queries that combine a headline with its document: TODO state,
//! priorities, tags and properties.
//!
//! Tag and property results carry their origin (written here, inherited,
//! file-level). Applying Emacs user options such as
//! `org-use-tag-inheritance` or `org-use-property-inheritance` is left to the
//! caller.

use super::declarations::{inherited, tag_chain};
use super::{
    DeclaredTags, InheritedProperty, Property, PropertyOrigin, TagDeclaration, TagGroup,
    TagGroupKind, lead_in_file_drawer, merged_drawer_properties, property_from_drawer,
    property_from_raw, tag_from_raw,
};
use crate::ast::{AstNode, Headline, Tag, TagOrigin, Task};
use crate::settings::{
    RawTagEntry, declared_priority_range, file_keyword_properties, parse_filetags_from_settings,
    parse_tags_from_settings,
};
use crate::{Document, PriorityRange, TodoKind, TodoSequence};

// ---------------------------------------------------------------------------
// Contextual queries
// ---------------------------------------------------------------------------

impl Document {
    /// Whether the headline's TODO keyword is a not-done or a done state.
    /// `None` when the headline has no TODO keyword.
    #[must_use]
    pub fn todo_kind(&self, heading: &impl Headline) -> Option<TodoKind> {
        let kw = heading.todo_keyword()?;
        crate::ast::layout::with_node_text(kw.syntax(), |s| self.config().todo_kind(s))
    }

    /// The TODO sequence the headline's keyword belongs to; the last one
    /// declared when several contain it.
    #[must_use]
    pub fn todo_sequence(&self, heading: &impl Headline) -> Option<&TodoSequence> {
        let kw = heading.todo_keyword()?;
        crate::ast::layout::with_node_text(kw.syntax(), |s| {
            self.config()
                .todo_sequences()
                .iter()
                .rfind(|seq| seq.keywords().iter().any(|k| k == s))
        })
    }

    /// The TODO sequences this document was parsed with: the caller's
    /// configuration with the file's `#+TODO:` lines applied.
    #[must_use]
    pub fn todo_sequences(&self) -> &[TodoSequence] {
        self.config().todo_sequences()
    }

    /// Whether a written priority lies in the declared `#+PRIORITIES:` range.
    ///
    /// Without a `#+PRIORITIES:` range every priority is valid; this crate
    /// does not assume Org's default of `A` to `C`.
    #[must_use]
    pub fn priority_is_valid(&self, priority: &crate::ast::Priority) -> bool {
        match self.priority_range() {
            None => true,
            Some(range) => range.contains(priority.value()),
        }
    }

    /// Declared `#+PRIORITIES:` range, if the file has a well-formed line.
    ///
    /// The first live line wins, including when it does not parse. A second
    /// line does not override it. A file with no `#+PRIORITIES:` line is
    /// `None`.
    ///
    /// # Examples
    ///
    /// ```
    /// use orgcst::{PriorityAtom, parse};
    ///
    /// let doc = parse("#+PRIORITIES: 1 9 5\n#+PRIORITIES: A C B\n");
    /// let range = doc.priority_range().expect("the first line parses");
    /// assert_eq!(range.highest, PriorityAtom::Number(1));
    /// assert_eq!(range.lowest, PriorityAtom::Number(9));
    /// assert_eq!(range.default, PriorityAtom::Number(5));
    ///
    /// assert!(parse("* heading\n").priority_range().is_none());
    /// ```
    #[must_use]
    pub fn priority_range(&self) -> Option<PriorityRange> {
        declared_priority_range(self.root())
    }

    /// The vocabulary lines that do not say what they are written to say:
    /// a `#+TODO:`-family line naming no state, and the `#+PRIORITIES:`
    /// line Org reads when its words are not three priorities making one
    /// run. Org reads past each silently; a reader may say so.
    ///
    /// ```
    /// use orgcst::{SettingProblemKind, parse};
    ///
    /// let doc = parse("#+TODO: ()\n#+PRIORITIES: A\n");
    /// let kinds: Vec<_> = doc.setting_problems().iter().map(|p| p.kind()).collect();
    /// assert_eq!(
    ///     kinds,
    ///     [SettingProblemKind::TodoNamesNothing, SettingProblemKind::PrioritiesNotRead]
    /// );
    /// ```
    #[must_use]
    pub fn setting_problems(&self) -> Vec<crate::SettingProblem> {
        crate::settings::setting_problems(self.root())
    }

    /// `#+TAGS:` tags and groups, in the order the lines write them. `None`
    /// when no live line exists.
    #[must_use]
    pub fn declared_tags(&self) -> Option<DeclaredTags> {
        let entries = parse_tags_from_settings(self.root())?;
        Some(DeclaredTags::new(
            entries
                .into_iter()
                .map(|e| match e {
                    RawTagEntry::Tag(t) => TagDeclaration::Tag(tag_from_raw(t)),
                    RawTagEntry::Group(g) => TagDeclaration::Group(TagGroup::new(
                        if g.exclusive {
                            TagGroupKind::Exclusive
                        } else {
                            TagGroupKind::GroupTag
                        },
                        g.name.map(tag_from_raw),
                        g.members.into_iter().map(tag_from_raw).collect(),
                    )),
                })
                .collect(),
        ))
    }

    /// Tags from every live `#+FILETAGS:` line, in document order.
    pub fn file_tags(&self) -> impl Iterator<Item = Tag> + '_ {
        parse_filetags_from_settings(self.root())
            .into_iter()
            .map(tag_from_raw)
    }

    /// File-level properties: the property drawer at the top of the file,
    /// then the merged `#+PROPERTY:` lines.
    pub fn file_properties(&self) -> impl Iterator<Item = (Property, PropertyOrigin)> + '_ {
        file_properties_vec(self).into_iter()
    }

    /// The headline's own tags, then each ancestor outline's, then
    /// `#+FILETAGS:`, each with its origin.
    ///
    /// Each call reads the file's `#+FILETAGS:` lines from the tree; to ask
    /// about many headlines, ask [`Document::declarations`] instead, which
    /// reads them once.
    pub fn tags<'a>(
        &'a self,
        heading: &'a impl Headline,
    ) -> impl Iterator<Item = (Tag, TagOrigin)> + 'a {
        tag_chain(heading, self.file_tags()).into_iter()
    }

    /// The property `key` from the task's own drawer, without inheritance.
    ///
    /// `task` is a [`crate::ast::Outline`], a [`crate::ast::InlineTask`] or a
    /// [`Task`].
    #[must_use]
    pub fn property(&self, task: impl Into<Task>, key: &str) -> Option<Property> {
        property_from_drawer(task.into().property_drawer(), key)
    }

    /// `key` as Org reads it from `task`, inheriting, with where each part
    /// came from: the task's own drawer, then the ancestor outlines (for an
    /// inline task, its enclosing outline first), then the file's property
    /// drawer, then `#+PROPERTY:` lines, walking out until a level sets it
    /// rather than adding to it with `KEY+`, as `org-entry-get` with
    /// inheritance does. Values are inherited only from outlines, never from
    /// another inline task.
    ///
    /// The file's `#+PROPERTY:` lines are read from the tree on each call;
    /// to ask about many headlines, ask [`Document::declarations`] instead.
    ///
    /// ```
    /// use orgcst::{parse, Task};
    ///
    /// let doc = parse("#+PROPERTY: var a=1\n* Plan\n:PROPERTIES:\n:var+: b=2\n:END:\n");
    /// let plan = doc.outlines().next().expect("one heading");
    /// let var = doc.property_inherited(Task::from(plan), "var").expect("written");
    /// assert_eq!(var.value(), "a=1 b=2");
    /// assert_eq!(var.parts().len(), 2);
    /// ```
    #[must_use]
    pub fn property_inherited(
        &self,
        task: impl Into<Task>,
        key: &str,
    ) -> Option<InheritedProperty> {
        inherited(
            Some(&task.into()),
            lead_in_file_drawer(self),
            file_keyword_properties(self.root())
                .into_iter()
                .map(property_from_raw),
            key,
        )
    }

    /// `key` as Org reads it before the first heading: the file's property
    /// drawer, then its `#+PROPERTY:` lines, as
    /// [`Self::property_inherited`] ends.
    #[must_use]
    pub fn file_property_inherited(&self, key: &str) -> Option<InheritedProperty> {
        inherited(
            None,
            lead_in_file_drawer(self),
            file_keyword_properties(self.root())
                .into_iter()
                .map(property_from_raw),
            key,
        )
    }
}

fn file_properties_vec(doc: &Document) -> Vec<(Property, PropertyOrigin)> {
    let mut out = Vec::new();
    if let Some(drawer) = lead_in_file_drawer(doc) {
        out.extend(
            merged_drawer_properties(&drawer)
                .into_iter()
                .map(|p| (p, PropertyOrigin::FileDrawer)),
        );
    }
    out.extend(
        file_keyword_properties(doc.root())
            .into_iter()
            .map(|p| (property_from_raw(p), PropertyOrigin::FileKeyword)),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::*;
    use crate::parse;
    use crate::syntax::OrgSyntaxKind;
    use crate::tests::nodes_of_kind;
    use crate::*;

    #[test]
    fn todo_kind_agrees_with_tree() {
        let src = "#+TODO: NEXT | DONE\n* NEXT Hello\n* Plain\n";
        let doc = parse(src);
        let mut outlines = doc.root_outlines();
        let next = outlines.next().unwrap().heading();
        let plain = outlines.next().unwrap().heading();
        assert_eq!(doc.todo_kind(&next), Some(TodoKind::Active));
        assert!(doc.todo_kind(&plain).is_none());
        assert!(next.todo_keyword().is_some());
        assert!(plain.todo_keyword().is_none());
    }

    #[test]
    fn todo_sequence_takes_the_last_sequence_that_names_the_keyword() {
        let src = "#+TODO: X | B\n#+TODO: A | X\n* X Hello\n";
        let doc = parse(src);
        let h = doc.root_outlines().next().unwrap().heading();
        assert_eq!(doc.todo_kind(&h), Some(TodoKind::Done));
        let seq = doc.todo_sequence(&h).expect("sequence");
        assert_eq!(
            (
                seq.active().iter().map(String::as_str).collect::<Vec<_>>(),
                seq.done().iter().map(String::as_str).collect::<Vec<_>>(),
            ),
            (vec!["A"], vec!["X"])
        );

        let flipped = parse("#+TODO: A | X\n#+TODO: X | B\n* X Hello\n");
        let h = flipped.root_outlines().next().unwrap().heading();
        assert_eq!(flipped.todo_kind(&h), Some(TodoKind::Active));
        let seq = flipped.todo_sequence(&h).expect("sequence");
        assert_eq!(
            (
                seq.active().iter().map(String::as_str).collect::<Vec<_>>(),
                seq.done().iter().map(String::as_str).collect::<Vec<_>>(),
            ),
            (vec!["X"], vec!["B"])
        );
    }

    #[test]
    fn priority_validity_file_only() {
        let none = parse("* [#Z] H\n");
        let p = none
            .root_outlines()
            .next()
            .unwrap()
            .heading()
            .priority()
            .unwrap();
        assert!(none.priority_is_valid(&p));
        assert!(none.priority_range().is_none());

        let declared = parse("#+PRIORITIES: A C B\n* [#Z] H\n");
        let p = declared
            .root_outlines()
            .next()
            .unwrap()
            .heading()
            .priority()
            .unwrap();
        assert!(!declared.priority_is_valid(&p));
    }

    #[test]
    fn tags_provenance_and_filetags() {
        let src = "#+FILETAGS: :file:\n* Parent :p:\n** Child :c:\n";
        let doc = parse(src);
        let parent = doc.root_outlines().next().unwrap();
        let child = parent.children().next().unwrap().heading();
        let chain: Vec<_> = doc.tags(&child).collect();
        assert_eq!(chain[0].0.name(), "c");
        assert!(matches!(chain[0].1, TagOrigin::Written));
        assert_eq!(chain[1].0.name(), "p");
        assert!(matches!(chain[1].1, TagOrigin::Inherited { .. }));
        assert_eq!(chain[2].0.name(), "file");
        assert!(matches!(chain[2].1, TagOrigin::FileTags));
    }

    #[test]
    fn tags_on_task_outline_match_heading() {
        let src = "* Parent :p:\n** Child :c:\n";
        let doc = parse(src);
        let parent = doc.root_outlines().next().unwrap();
        let child = parent.children().next().unwrap();
        let via_task: Vec<_> = doc.tags(&Task::from(&child)).collect();
        let via_heading: Vec<_> = doc.tags(&child.heading()).collect();
        assert_eq!(via_task, via_heading);
        assert_eq!(via_task[0].0.name(), "c");
        assert!(matches!(via_task[0].1, TagOrigin::Written));
        assert_eq!(via_task[1].0.name(), "p");
        assert!(matches!(via_task[1].1, TagOrigin::Inherited { .. }));
    }

    #[test]
    fn inline_task_tag_walk_uses_enclosing_outline() {
        let src = "* Parent :p:\n*************** T :t:\n*************** END\n";
        let doc = parse(src);
        let task = InlineTask::cast(
            nodes_of_kind(doc.root(), OrgSyntaxKind::INLINE_TASK)
                .into_iter()
                .next()
                .unwrap(),
        )
        .unwrap();
        let names: Vec<_> = doc.tags(&task).map(|(t, _)| t.name().to_string()).collect();
        assert_eq!(names, ["t", "p"]);
        let via_task: Vec<_> = doc.tags(&Task::from(&task)).collect();
        let via_inline: Vec<_> = doc.tags(&task).collect();
        assert_eq!(via_task, via_inline);
    }

    #[test]
    fn property_local_versus_inherited() {
        let src = "* A\n:PROPERTIES:\n:FOO: a\n:END:\n** B\n:PROPERTIES:\n:BAR: b\n:END:\n";
        let doc = parse(src);
        let a = doc.root_outlines().next().unwrap();
        let b = a.children().next().unwrap();
        assert_eq!(doc.property(&b, "FOO").map(|p| p.value().to_string()), None);
        assert_eq!(
            doc.property_inherited(&b, "FOO").map(|i| i.value()),
            Some("a".into())
        );
        assert_eq!(
            doc.property(&b, "BAR").map(|p| p.value().to_string()),
            Some("b".into())
        );
        let inherited = doc.property_inherited(&b, "FOO").unwrap();
        assert!(
            matches!(&inherited.nearest().1, PropertyOrigin::Inherited { from } if from.syntax() == a.syntax())
        );
    }

    #[test]
    fn property_on_inline_task_local_and_inherited() {
        let src = "* Parent\n:PROPERTIES:\n:FOO: from-parent\n:END:\n*************** T\n:PROPERTIES:\n:BAR: from-task\n:END:\n*************** END\n";
        let doc = parse(src);
        let parent = doc.root_outlines().next().unwrap();
        let task = InlineTask::cast(
            nodes_of_kind(doc.root(), OrgSyntaxKind::INLINE_TASK)
                .into_iter()
                .next()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            doc.property(&task, "BAR").map(|p| p.value().to_string()),
            Some("from-task".into())
        );
        assert_eq!(
            doc.property(&task, "FOO").map(|p| p.value().to_string()),
            None
        );
        let inherited = doc.property_inherited(&task, "FOO").unwrap();
        assert_eq!(inherited.nearest().0.value(), "from-parent");
        assert!(matches!(
            &inherited.nearest().1,
            PropertyOrigin::Inherited { from } if from.syntax() == parent.syntax()
        ));
        let local = doc.property_inherited(&task, "BAR").unwrap();
        assert_eq!(local.nearest().0.value(), "from-task");
        assert!(matches!(local.nearest().1, PropertyOrigin::Local));

        let no_drawer = parse(
            "* Parent\n:PROPERTIES:\n:FOO: from-parent\n:END:\n*************** T\n*************** END\n",
        );
        let parent = no_drawer.root_outlines().next().unwrap();
        let task = InlineTask::cast(
            nodes_of_kind(no_drawer.root(), OrgSyntaxKind::INLINE_TASK)
                .into_iter()
                .next()
                .unwrap(),
        )
        .unwrap();
        assert!(no_drawer.property(&task, "FOO").is_none());
        let inherited = no_drawer.property_inherited(&task, "FOO").unwrap();
        assert_eq!(inherited.nearest().0.value(), "from-parent");
        assert!(matches!(
            &inherited.nearest().1,
            PropertyOrigin::Inherited { from } if from.syntax() == parent.syntax()
        ));
    }

    #[test]
    fn property_inherited_walks_past_the_immediate_outline() {
        let src = "* A\n:PROPERTIES:\n:FOO: from-a\n:END:\n** B\n*** C\n";
        let doc = parse(src);
        let a = doc.root_outlines().next().unwrap();
        let b = a.children().next().unwrap();
        let c = b.children().next().unwrap();
        assert!(doc.property(&c, "FOO").is_none());
        let inherited = doc.property_inherited(&c, "FOO").unwrap();
        assert_eq!(inherited.nearest().0.value(), "from-a");
        assert!(matches!(
            &inherited.nearest().1,
            PropertyOrigin::Inherited { from } if from.syntax() == a.syntax()
        ));

        let src = "* A\n:PROPERTIES:\n:FOO: from-a\n:END:\n** B\n*************** T\n*************** END\n";
        let doc = parse(src);
        let a = doc.root_outlines().next().unwrap();
        let task = InlineTask::cast(
            nodes_of_kind(doc.root(), OrgSyntaxKind::INLINE_TASK)
                .into_iter()
                .next()
                .unwrap(),
        )
        .unwrap();
        assert!(doc.property(&task, "FOO").is_none());
        let inherited = doc.property_inherited(&task, "FOO").unwrap();
        assert_eq!(inherited.nearest().0.value(), "from-a");
        assert!(matches!(
            &inherited.nearest().1,
            PropertyOrigin::Inherited { from } if from.syntax() == a.syntax()
        ));
    }

    #[test]
    fn filetags_both_spellings_and_accumulate() {
        let doc = parse("#+FILETAGS: :a:b:\n#+FILETAGS: c d\n");
        let names: Vec<_> = doc.file_tags().map(|t| t.name().to_string()).collect();
        assert_eq!(names, ["a", "b", "c", "d"]);
    }

    #[test]
    fn declared_tags_exclusive_and_group_tag() {
        let doc = parse("#+TAGS: { a(x) b }\n#+TAGS: [work : @office @home]\n");
        let tags = doc.declared_tags().expect("tags");
        let groups: Vec<&TagGroup> = tags.groups().collect();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].kind(), TagGroupKind::Exclusive);
        assert_eq!(groups[0].members()[0].name(), "a");
        assert_eq!(groups[0].members()[0].fast_key(), Some('x'));
        assert_eq!(groups[1].kind(), TagGroupKind::GroupTag);
        assert_eq!(groups[1].name().unwrap().name(), "work");
        assert_eq!(
            groups[1]
                .members()
                .iter()
                .map(crate::Tag::name)
                .collect::<Vec<_>>(),
            ["@office", "@home"]
        );
    }

    #[test]
    fn declared_tags_keep_their_order_keys_and_patterns() {
        // As `org-tag-string-to-alist` reads them: `{ name : ... }` is a
        // group tag whose tags exclude each other, and `{P@.+}` a member
        // standing for the tags it matches.
        let doc = parse(
            "#+TAGS: urgent(u) { where : @home @office } later\n#+TAGS: [ Project : {P@.+}(p) ]\n",
        );
        let tags = doc.declared_tags().expect("tags");
        let words: Vec<String> = tags
            .entries()
            .iter()
            .map(|e| match e {
                TagDeclaration::Tag(t) => t.name().to_owned(),
                TagDeclaration::Group(g) => {
                    format!("{:?}:{}", g.kind(), g.name().map_or("", crate::Tag::name))
                }
            })
            .collect();
        assert_eq!(
            words,
            ["urgent", "Exclusive:where", "later", "GroupTag:Project"]
        );
        assert_eq!(tags.free().next().and_then(crate::Tag::fast_key), Some('u'));
        let project = tags.groups().nth(1).expect("the second group");
        assert_eq!(project.members()[0].name(), "{P@.+}");
        assert_eq!(project.members()[0].pattern(), Some("P@.+"));
        assert_eq!(project.members()[0].fast_key(), Some('p'));
    }

    #[test]
    fn property_keyword_merge_caseless_append() {
        let doc = parse("#+PROPERTY: FOO bar\n#+PROPERTY: foo+ baz\n");
        let props: Vec<_> = doc.file_properties().collect();
        assert_eq!(props.len(), 1);
        assert!(props[0].0.base_key().eq_ignore_ascii_case("FOO"));
        assert_eq!(props[0].0.value(), "bar baz");
        assert!(matches!(props[0].1, PropertyOrigin::FileKeyword));
    }

    #[test]
    fn drawer_property_merge_uses_the_same_rule() {
        let src = "* A\n:PROPERTIES:\n:FOO: bar\n:foo+: baz\n:END:\n";
        let doc = parse(src);
        let a = doc.root_outlines().next().unwrap();
        assert_eq!(
            doc.property(&a, "FOO").map(|p| p.value().to_string()),
            Some("bar baz".into())
        );
    }

    #[test]
    fn file_properties_lead_in_drawer_not_mid_section() {
        let lead = parse(":PROPERTIES:\n:ID: file\n:END:\npara\n");
        let got: Vec<_> = lead.file_properties().collect();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0.base_key(), "ID");
        assert!(matches!(got[0].1, PropertyOrigin::FileDrawer));

        let mid = parse("para\n:PROPERTIES:\n:ID: no\n:END:\n");
        assert!(mid.file_properties().next().is_none());
    }

    #[test]
    fn a_plus_adds_to_the_value_above_it_across_levels() {
        let src = concat!(
            "#+PROPERTY: var a=1\n",
            "* P\n:PROPERTIES:\n:var+: b=2\n:END:\n",
            "** C\n:PROPERTIES:\n:var+: c=3\n:END:\n",
        );
        let doc = parse(src);
        let c = doc.outlines().nth(1).expect("two outlines");
        let var = doc.property_inherited(&c, "var").expect("written");
        assert_eq!(var.value(), "a=1 b=2 c=3");
        let origins: Vec<_> = var
            .parts()
            .iter()
            .map(|(_, o)| std::mem::discriminant(o))
            .collect();
        assert_eq!(
            origins,
            [
                std::mem::discriminant(&PropertyOrigin::Local),
                std::mem::discriminant(&var.parts()[1].1),
                std::mem::discriminant(&PropertyOrigin::FileKeyword),
            ]
        );
        assert!(matches!(var.parts()[1].1, PropertyOrigin::Inherited { .. }));
        assert_eq!(
            doc.declarations()
                .property_inherited(c.clone(), "var")
                .map(|i| i.value()),
            Some("a=1 b=2 c=3".to_owned())
        );
    }

    #[test]
    fn the_nearest_level_that_sets_a_property_ends_the_walk() {
        let src = concat!(
            "#+PROPERTY: K x\n",
            "* P\n:PROPERTIES:\n:K: y\n:END:\n",
            "** C\n:PROPERTIES:\n:K+: z\n:END:\n",
            "** D\n:PROPERTIES:\n:K: w\n:END:\n",
        );
        let doc = parse(src);
        let mut outlines = doc.outlines().skip(1);
        let c = outlines.next().expect("C");
        let d = outlines.next().expect("D");
        let k = doc.property_inherited(&c, "K").expect("written");
        assert_eq!(k.value(), "y z");
        assert_eq!(k.parts().len(), 2);
        let k = doc.property_inherited(&d, "K").expect("written");
        assert_eq!(k.value(), "w");
        assert_eq!(k.parts().len(), 1);
    }

    #[test]
    fn before_the_first_heading_the_file_level_answers() {
        let doc = parse(":PROPERTIES:\n:K+: b\n:END:\n#+PROPERTY: K a\npara\n");
        let k = doc.file_property_inherited("K").expect("written");
        assert_eq!(k.value(), "a b");
        assert!(matches!(k.nearest().1, PropertyOrigin::FileDrawer));
        assert!(doc.file_property_inherited("NONE").is_none());
    }
}
