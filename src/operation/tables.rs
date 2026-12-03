//! Table writers: rows, columns and cells of an Org table, and the table
//! written aligned, as Org's table editor writes them (`org-table.el`).
//!
//! The row and column operations write the rows they change unpadded,
//! `| a | b |`, and leave every other row as it is written; how wide
//! a cell is, and so how a table is padded, is the caller's, given to
//! [`Document::align_table`]. A table's lines are its rows, from the first
//! row's start to the last row's end; `#+TBLFM:` lines after them are not
//! rows and are never written here.

use rowan::{TextRange, TextSize};

use super::OperationError;
use super::element::TableRowInput;
use super::locate::{NodeRef, resolve_view};
use crate::ast::{AstNode, ColumnAlign, Table, TableCell, TableRow};
use crate::edit::{Edit, EditSet};
use crate::{Document, OrgSyntaxKind};

/// Where a table row is written by
/// [`Operation::InsertTableRow`](super::Operation::InsertTableRow), or
/// where one goes when moved or copied: before or after a row of the same
/// table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TableRowDest {
    /// Before the row.
    Before(NodeRef),
    /// After the row.
    After(NodeRef),
}

impl TableRowDest {
    /// The row it is written beside.
    #[must_use]
    pub fn row(self) -> NodeRef {
        match self {
            Self::Before(r) | Self::After(r) => r,
        }
    }
}

/// How [`Document::align_table`] writes one column: each cell padded to
/// `width`, by the caller's measure, and set `align` within it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ColumnLayout {
    /// The column's width, in the caller's measure.
    pub width: usize,
    /// Which way its text sits.
    pub align: ColumnAlign,
}

const ROW_KINDS: &[OrgSyntaxKind] = &[OrgSyntaxKind::TABLE_ROW, OrgSyntaxKind::TABLE_RULE_ROW];
const TABLE_KINDS: &[OrgSyntaxKind] = &[OrgSyntaxKind::TABLE];
const DATA_ROW_KINDS: &[OrgSyntaxKind] = &[OrgSyntaxKind::TABLE_ROW];

impl Document {
    /// The edits that write the table `target` aligned, as
    /// `org-table-align` writes it: every row indented as its first row
    /// is, each data row holding a cell for every column, each cell padded
    /// to its column's `width` by `measure` and set left, right or centred
    /// as its `align` says (centred text takes the odd space after it), one
    /// space and a pipe between cells, a rule row's dashes two longer than
    /// each column joined by `+`. A cell wider than its column is written
    /// whole, with no padding. A column past `columns` is written as wide
    /// as its widest cell, to the left.
    ///
    /// Only rows whose text changes are rewritten; an aligned table gives
    /// an empty set.
    ///
    /// # Errors
    ///
    /// [`OperationError::StaleTarget`] or [`OperationError::WrongKind`]
    /// when `target` is not a live table.
    pub fn align_table(
        &self,
        target: NodeRef,
        columns: &[ColumnLayout],
        measure: &dyn Fn(&TableCell) -> usize,
    ) -> Result<EditSet, OperationError> {
        let table: Table = resolve_view(self, target, TABLE_KINDS)?;
        let lines = Lines::read(self, &table);
        let count = column_count(&table).max(columns.len());
        let layout: Vec<ColumnLayout> = (0..count)
            .map(|i| {
                columns.get(i).copied().unwrap_or_else(|| ColumnLayout {
                    width: table.column(i).map(|c| measure(&c)).max().unwrap_or(0),
                    align: ColumnAlign::Left,
                })
            })
            .collect();
        let rule = layout
            .iter()
            .map(|c| "-".repeat(c.width + 2))
            .collect::<Vec<_>>()
            .join("+");
        let written: Vec<String> = table
            .rows()
            .map(|row| {
                let mut out = format!("{}|", lines.indent);
                if row.is_rule() {
                    out.push_str(&rule);
                    out.push('|');
                    return out;
                }
                let mut cells = row.cells();
                for column in &layout {
                    let (text, width) = match cells.next() {
                        Some(cell) => (
                            self.source()[cell.content_range()].to_string(),
                            measure(&cell),
                        ),
                        None => (String::new(), 0),
                    };
                    let spaces = column.width.saturating_sub(width);
                    let before = match column.align {
                        ColumnAlign::Left => 0,
                        ColumnAlign::Right => spaces,
                        ColumnAlign::Center => spaces / 2,
                    };
                    out.push(' ');
                    out.push_str(&" ".repeat(before));
                    out.push_str(&text);
                    out.push_str(&" ".repeat(spaces - before));
                    out.push_str(" |");
                }
                out
            })
            .collect();
        lines.write(self, &written)
    }
}

/// A table's rows as lines: each without its line break.
struct Lines {
    /// From the first row's start to the last row's end.
    range: TextRange,
    /// The rows' text.
    text: Vec<String>,
    /// Whether the last row ends in a line break.
    ends_line: bool,
    /// The first row's indentation, which Org writes on every row.
    indent: String,
}

impl Lines {
    fn read(doc: &Document, table: &Table) -> Self {
        let rows: Vec<TableRow> = table.rows().collect();
        let start = rows
            .first()
            .map_or(table.syntax().text_range().start(), |r| {
                r.syntax().text_range().start()
            });
        let end = rows.last().map_or(start, |r| r.syntax().text_range().end());
        let range = TextRange::new(start, end);
        let source = &doc.source()[range];
        let ends_line = source.ends_with('\n');
        let text: Vec<String> = rows
            .iter()
            .map(|r| {
                doc.source()[r.syntax().text_range()]
                    .trim_end_matches('\n')
                    .to_string()
            })
            .collect();
        let indent = text.first().map_or_else(String::new, |t| {
            t[..t.len() - t.trim_start_matches([' ', '\t']).len()].to_string()
        });
        Self {
            range,
            text,
            ends_line,
            indent,
        }
    }

    /// The edits that make the rows `new`: one per changed row when the
    /// count is the same, else one over the rows between what is unchanged
    /// at either end.
    fn write(&self, doc: &Document, new: &[String]) -> Result<EditSet, OperationError> {
        let old = segments(&self.text, self.ends_line);
        let new = segments(new, self.ends_line);
        let mut starts = Vec::with_capacity(old.len() + 1);
        let mut at = self.range.start();
        for s in &old {
            starts.push(at);
            at += TextSize::of(s.as_str());
        }
        starts.push(at);
        let mut edits = Vec::new();
        if old.len() == new.len() {
            for (i, (o, n)) in old.iter().zip(&new).enumerate() {
                if o != n {
                    edits.push(Edit {
                        range: TextRange::new(starts[i], starts[i + 1]),
                        replacement: n.clone(),
                    });
                }
            }
        } else {
            let prefix = old.iter().zip(&new).take_while(|(o, n)| o == n).count();
            let room = old.len().min(new.len()) - prefix;
            let suffix = old
                .iter()
                .rev()
                .zip(new.iter().rev())
                .take(room)
                .take_while(|(o, n)| o == n)
                .count();
            edits.push(Edit {
                range: TextRange::new(starts[prefix], starts[old.len() - suffix]),
                replacement: new[prefix..new.len() - suffix].concat(),
            });
        }
        EditSet::new(doc.source(), edits).map_err(OperationError::EditSet)
    }
}

/// Lines with their line breaks: every one but the last, which has one
/// only when the rows ended in one.
fn segments(lines: &[String], ends_line: bool) -> Vec<String> {
    let last = lines.len().saturating_sub(1);
    lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            if i < last || ends_line {
                format!("{l}\n")
            } else {
                l.clone()
            }
        })
        .collect()
}

/// How many columns the table has: the most cells on a data row, or, for
/// a table of rules only, the parts of its first rule.
fn column_count(table: &Table) -> usize {
    let cells = table.dimensions().1;
    if cells > 0 {
        return cells;
    }
    table.rows().next().map_or(1, |r| {
        r.syntax().text().to_string().matches('+').count() + 1
    })
}

/// A data row's cells' text, without their padding.
fn cell_texts(doc: &Document, row: &TableRow) -> Vec<String> {
    row.cells()
        .map(|c| doc.source()[c.content_range()].to_string())
        .collect()
}

/// A data row unpadded, one space either side of each cell's text.
fn plain_row(indent: &str, cells: &[String]) -> String {
    let mut out = format!("{indent}|");
    for c in cells {
        out.push(' ');
        out.push_str(c);
        out.push_str(" |");
    }
    out
}

/// A rule row of `columns` parts.
fn plain_rule(indent: &str, columns: usize) -> String {
    format!("{indent}|{}|", vec!["---"; columns.max(1)].join("+"))
}

/// A cell's text as written: what surrounds it is padding.
fn cell_text(text: &str) -> Result<String, OperationError> {
    if text.contains(['|', '\n', '\r']) {
        return Err(OperationError::InvalidText);
    }
    Ok(text.trim().to_string())
}

fn refused() -> OperationError {
    OperationError::NotAllowedHere {
        kind: OrgSyntaxKind::TABLE_ROW,
        scope: OrgSyntaxKind::TABLE,
    }
}

/// The row `target` and its index among its table's rows.
fn resolve_row(doc: &Document, target: NodeRef) -> Result<(Table, usize), OperationError> {
    let row: TableRow = resolve_view(doc, target, ROW_KINDS)?;
    let index = row.index();
    Ok((row.table(), index))
}

/// The index among `table`'s rows where `to` puts a row; a row of
/// another table is refused.
fn dest_index(doc: &Document, table: &Table, to: TableRowDest) -> Result<usize, OperationError> {
    let (other, index) = resolve_row(doc, to.row())?;
    if other.syntax() != table.syntax() {
        return Err(refused());
    }
    Ok(match to {
        TableRowDest::Before(_) => index,
        TableRowDest::After(_) => index + 1,
    })
}

/// A row as `line` gives it: trimmed, its leading `|` written when it has
/// none.
pub(super) fn table_line(line: &str) -> Result<String, OperationError> {
    if line.contains(['\n', '\r']) {
        return Err(OperationError::InvalidText);
    }
    let line = line.trim();
    Ok(if line.starts_with('|') {
        line.to_owned()
    } else {
        format!("| {line}")
    })
}

/// A new row's line: a data row holding at least `columns` cells, or a
/// line as written.
fn row_line(indent: &str, row: &TableRowInput, columns: usize) -> Result<String, OperationError> {
    Ok(match row {
        TableRowInput::Rule => plain_rule(indent, columns),
        TableRowInput::Line(line) => format!("{indent}{}", table_line(line)?),
        TableRowInput::Cells(cells) => {
            let mut texts = cells
                .iter()
                .map(|c| cell_text(c))
                .collect::<Result<Vec<_>, _>>()?;
            if texts.len() < columns {
                texts.resize(columns, String::new());
            }
            plain_row(indent, &texts)
        }
    })
}

pub(super) fn compile_insert_row(
    doc: &Document,
    at: TableRowDest,
    row: &TableRowInput,
) -> Result<EditSet, OperationError> {
    let (table, _) = resolve_row(doc, at.row())?;
    let lines = Lines::read(doc, &table);
    let index = dest_index(doc, &table, at)?;
    let line = row_line(&lines.indent, row, column_count(&table))?;
    let mut new = lines.text.clone();
    new.insert(index, line);
    lines.write(doc, &new)
}

pub(super) fn compile_delete_row(
    doc: &Document,
    target: NodeRef,
) -> Result<EditSet, OperationError> {
    let (table, index) = resolve_row(doc, target)?;
    let lines = Lines::read(doc, &table);
    if lines.text.len() < 2 {
        return Err(refused());
    }
    let mut new = lines.text.clone();
    new.remove(index);
    lines.write(doc, &new)
}

pub(super) fn compile_move_row(
    doc: &Document,
    target: NodeRef,
    to: TableRowDest,
) -> Result<EditSet, OperationError> {
    let (table, index) = resolve_row(doc, target)?;
    let lines = Lines::read(doc, &table);
    let dest = dest_index(doc, &table, to)?;
    let mut new = lines.text.clone();
    let line = new.remove(index);
    let dest = if dest > index { dest - 1 } else { dest };
    new.insert(dest, line);
    lines.write(doc, &new)
}

pub(super) fn compile_clone_row(
    doc: &Document,
    target: NodeRef,
    to: TableRowDest,
) -> Result<EditSet, OperationError> {
    let (table, index) = resolve_row(doc, target)?;
    let lines = Lines::read(doc, &table);
    let dest = dest_index(doc, &table, to)?;
    let mut new = lines.text.clone();
    new.insert(dest, lines.text[index].clone());
    lines.write(doc, &new)
}

pub(super) fn compile_reorder_rows(
    doc: &Document,
    rows: &[NodeRef],
) -> Result<EditSet, OperationError> {
    let Some(first) = rows.first() else {
        return Err(OperationError::InvalidOrder);
    };
    let (table, _) = resolve_row(doc, *first)?;
    let mut indices = Vec::with_capacity(rows.len());
    for r in rows {
        let (other, index) = resolve_row(doc, *r)?;
        if other.syntax() != table.syntax() {
            return Err(OperationError::InvalidOrder);
        }
        indices.push(index);
    }
    let mut sorted = indices.clone();
    sorted.sort_unstable();
    sorted.dedup();
    if sorted.len() != indices.len() || sorted.windows(2).any(|w| w[1] != w[0] + 1) {
        return Err(OperationError::InvalidOrder);
    }
    let lines = Lines::read(doc, &table);
    let mut new = lines.text.clone();
    for (slot, from) in sorted.iter().zip(&indices) {
        new[*slot].clone_from(&lines.text[*from]);
    }
    lines.write(doc, &new)
}

/// Every row rewritten with its cells changed by `change`, rule rows with
/// `columns` parts.
fn rewrite_columns(
    doc: &Document,
    table: &Table,
    columns: usize,
    change: impl Fn(&mut Vec<String>),
) -> Result<EditSet, OperationError> {
    let lines = Lines::read(doc, table);
    let count = column_count(table);
    let new: Vec<String> = table
        .rows()
        .map(|row| {
            if row.is_rule() {
                plain_rule(&lines.indent, columns)
            } else {
                let mut cells = cell_texts(doc, &row);
                if cells.len() < count {
                    cells.resize(count, String::new());
                }
                change(&mut cells);
                plain_row(&lines.indent, &cells)
            }
        })
        .collect();
    lines.write(doc, &new)
}

pub(super) fn compile_insert_column(
    doc: &Document,
    target: NodeRef,
    at: usize,
) -> Result<EditSet, OperationError> {
    let table: Table = resolve_view(doc, target, TABLE_KINDS)?;
    let count = column_count(&table);
    if at > count {
        return Err(OperationError::InvalidOffset);
    }
    rewrite_columns(doc, &table, count + 1, |cells| {
        cells.insert(at, String::new());
    })
}

pub(super) fn compile_delete_column(
    doc: &Document,
    target: NodeRef,
    column: usize,
) -> Result<EditSet, OperationError> {
    let table: Table = resolve_view(doc, target, TABLE_KINDS)?;
    let count = column_count(&table);
    if column >= count {
        return Err(OperationError::InvalidOffset);
    }
    if count < 2 {
        return Err(OperationError::NotAllowedHere {
            kind: OrgSyntaxKind::TABLE_CELL,
            scope: OrgSyntaxKind::TABLE,
        });
    }
    rewrite_columns(doc, &table, count - 1, |cells| {
        cells.remove(column);
    })
}

pub(super) fn compile_move_column(
    doc: &Document,
    target: NodeRef,
    column: usize,
    to: usize,
) -> Result<EditSet, OperationError> {
    let table: Table = resolve_view(doc, target, TABLE_KINDS)?;
    let count = column_count(&table);
    if column >= count || to >= count {
        return Err(OperationError::InvalidOffset);
    }
    if column == to {
        return EditSet::new(doc.source(), Vec::new()).map_err(OperationError::EditSet);
    }
    rewrite_columns(doc, &table, count, |cells| {
        let cell = cells.remove(column);
        cells.insert(to, cell);
    })
}

pub(super) fn compile_set_cell(
    doc: &Document,
    target: NodeRef,
    column: usize,
    text: &str,
) -> Result<EditSet, OperationError> {
    let row: TableRow = resolve_view(doc, target, DATA_ROW_KINDS)?;
    if row.is_rule() {
        return Err(OperationError::WrongKind {
            expected: DATA_ROW_KINDS,
            actual: OrgSyntaxKind::TABLE_RULE_ROW,
        });
    }
    let text = cell_text(text)?;
    let table = row.table();
    let lines = Lines::read(doc, &table);
    let mut cells = cell_texts(doc, &row);
    if cells.get(column) == Some(&text) {
        return EditSet::new(doc.source(), Vec::new()).map_err(OperationError::EditSet);
    }
    if cells.len() <= column {
        cells.resize(column + 1, String::new());
    }
    cells[column] = text;
    let mut new = lines.text.clone();
    new[row.index()] = plain_row(&lines.indent, &cells);
    lines.write(doc, &new)
}

#[cfg(test)]
mod tests {

    /// A line given as a row is written as Org's capture writes a table
    /// line: its leading pipe added when it has none, the rest as given.
    #[test]
    fn a_line_is_written_as_a_row_its_pipe_added() {
        let src = "| a | b |\n|---+---|\n| 1 | 2 |\n";
        let doc = crate::parse(src);
        let table = doc
            .root()
            .descendants()
            .find_map(Table::cast)
            .expect("a table");
        let last = NodeRef::of(&table.rows().last().expect("a row"));
        for (line, written) in [
            ("  x | y |", "| x | y |"),
            ("| p | q |", "| p | q |"),
            ("z", "| z"),
        ] {
            let set = doc
                .compile(&super::super::Operation::InsertTableRow {
                    at: TableRowDest::After(last),
                    row: TableRowInput::Line(line.into()),
                })
                .expect("written");
            assert_eq!(doc.apply(&set).source(), format!("{src}{written}\n"));
        }
        assert!(matches!(
            doc.compile(&super::super::Operation::InsertTableRow {
                at: TableRowDest::After(last),
                row: TableRowInput::Line("a\nb".into()),
            }),
            Err(OperationError::InvalidText)
        ));
    }

    use super::*;
    use crate::operation::Operation;
    use crate::parse;

    /// Compile `op`, check its edits stay in the table's rows, and give
    /// the text it leaves.
    fn run(doc: &Document, op: &Operation) -> Result<String, OperationError> {
        let set = crate::compile(doc, op)?;
        crate::operation::assert_envelope(doc, op, &set);
        Ok(doc.apply(&set).source().to_owned())
    }

    fn table(doc: &Document) -> Table {
        doc.root()
            .descendants()
            .find_map(Table::cast)
            .expect("a table")
    }

    fn row(doc: &Document, index: usize) -> NodeRef {
        NodeRef::of(&table(doc).rows().nth(index).expect("the row"))
    }

    fn cells(src: &str) -> Vec<Vec<String>> {
        let doc = parse(src);
        table(&doc).rows().map(|r| cell_texts(&doc, &r)).collect()
    }

    /// Characters, as Org counts a plain cell.
    fn chars(doc: &Document) -> impl Fn(&TableCell) -> usize + '_ {
        |c: &TableCell| doc.source()[c.content_range()].chars().count()
    }

    /// The table aligned by Org's rule for plain text: each column as wide
    /// as its widest cell, at least 1, to the right when at least half its
    /// cells are numbers.
    fn aligned(src: &str) -> String {
        let doc = parse(src);
        let t = table(&doc);
        let measure = chars(&doc);
        let layout: Vec<ColumnLayout> = (0..column_count(&t))
            .map(|i| {
                let texts: Vec<String> = t
                    .column(i)
                    .map(|c| doc.source()[c.content_range()].to_string())
                    .collect();
                let width = t.column(i).map(|c| measure(&c)).max().unwrap_or(0).max(1);
                let filled: Vec<&String> = texts
                    .iter()
                    .filter(|s| !s.is_empty() && !s.starts_with('<'))
                    .collect();
                let numbers = filled.iter().filter(|s| s.parse::<f64>().is_ok()).count();
                let fixed = t.column(i).find_map(|c| c.cookie()).and_then(|c| c.align);
                let align = if let Some(fixed) = fixed {
                    fixed
                } else if !filled.is_empty() && numbers * 2 >= filled.len() {
                    ColumnAlign::Right
                } else {
                    ColumnAlign::Left
                };
                ColumnLayout { width, align }
            })
            .collect();
        let set = doc
            .align_table(NodeRef::of(&t), &layout, &measure)
            .expect("a table");
        doc.apply(&set).source().to_owned()
    }

    #[test]
    fn a_row_reads_its_cells_as_org_does() {
        assert_eq!(cells("| a | b |\n"), vec![vec!["a", "b"]]);
        assert_eq!(cells("| a | b\n"), vec![vec!["a", "b"]]);
        assert_eq!(cells("|  |   |\n"), vec![vec!["", ""]]);
        assert_eq!(cells("|-+-|\n| x |\n")[1], vec!["x"]);
    }

    #[test]
    fn a_row_is_written_plain_and_the_others_are_left_as_written() {
        let doc = parse("| a  | bb |\n|----+----|\n| c  | d  |\n");
        let op = Operation::InsertTableRow {
            at: TableRowDest::After(row(&doc, 2)),
            row: TableRowInput::Cells(vec![" x ".into()]),
        };
        assert_eq!(
            run(&doc, &op).unwrap(),
            "| a  | bb |\n|----+----|\n| c  | d  |\n| x |  |\n"
        );
        let op = Operation::InsertTableRow {
            at: TableRowDest::After(row(&doc, 0)),
            row: TableRowInput::Rule,
        };
        assert_eq!(
            run(&doc, &op).unwrap(),
            "| a  | bb |\n|---+---|\n|----+----|\n| c  | d  |\n"
        );
        let op = Operation::InsertTableRow {
            at: TableRowDest::Before(row(&doc, 0)),
            row: TableRowInput::Cells(vec!["a|b".into()]),
        };
        assert_eq!(run(&doc, &op), Err(OperationError::InvalidText));
    }

    #[test]
    fn rows_take_the_first_rows_indentation_and_a_table_at_the_end_keeps_no_line_break() {
        let doc = parse("- item\n  | a |\n  | b |");
        let op = Operation::InsertTableRow {
            at: TableRowDest::After(row(&doc, 1)),
            row: TableRowInput::Cells(vec!["c".into()]),
        };
        assert_eq!(run(&doc, &op).unwrap(), "- item\n  | a |\n  | b |\n  | c |");
        let op = Operation::DeleteTableRow {
            target: row(&doc, 1),
        };
        assert_eq!(run(&doc, &op).unwrap(), "- item\n  | a |");
    }

    #[test]
    fn a_row_is_removed_moved_and_copied_with_its_line() {
        let src = "| a |\n|---|\n| b |\n| c |\n#+TBLFM: $1=1\n";
        let doc = parse(src);
        let op = Operation::DeleteTableRow {
            target: row(&doc, 1),
        };
        assert_eq!(
            run(&doc, &op).unwrap(),
            "| a |\n| b |\n| c |\n#+TBLFM: $1=1\n"
        );
        let op = Operation::MoveTableRow {
            target: row(&doc, 3),
            to: TableRowDest::Before(row(&doc, 2)),
        };
        assert_eq!(
            run(&doc, &op).unwrap(),
            "| a |\n|---|\n| c |\n| b |\n#+TBLFM: $1=1\n"
        );
        let op = Operation::MoveTableRow {
            target: row(&doc, 2),
            to: TableRowDest::After(row(&doc, 3)),
        };
        assert_eq!(
            run(&doc, &op).unwrap(),
            "| a |\n|---|\n| c |\n| b |\n#+TBLFM: $1=1\n"
        );
        let op = Operation::MoveTableRow {
            target: row(&doc, 2),
            to: TableRowDest::Before(row(&doc, 3)),
        };
        assert_eq!(run(&doc, &op).unwrap(), src);
        let op = Operation::CloneTableRow {
            target: row(&doc, 0),
            to: TableRowDest::After(row(&doc, 3)),
        };
        assert_eq!(
            run(&doc, &op).unwrap(),
            "| a |\n|---|\n| b |\n| c |\n| a |\n#+TBLFM: $1=1\n"
        );
        let only = parse("| a |\n");
        let op = Operation::DeleteTableRow {
            target: row(&only, 0),
        };
        assert_eq!(run(&only, &op), Err(refused()));
    }

    #[test]
    fn a_row_goes_only_beside_a_row_of_its_own_table() {
        let doc = parse("| a |\n| b |\n\n| c |\n");
        let other = doc
            .root()
            .descendants()
            .filter_map(Table::cast)
            .nth(1)
            .expect("two tables");
        let op = Operation::MoveTableRow {
            target: row(&doc, 0),
            to: TableRowDest::After(NodeRef::of(&other.rows().next().expect("a row"))),
        };
        assert_eq!(run(&doc, &op), Err(refused()));
    }

    #[test]
    fn a_run_of_rows_is_written_in_a_new_order() {
        let doc = parse("| h |\n|---|\n| b |\n| c |\n| a |\n");
        let op = Operation::ReorderTableRows {
            rows: vec![row(&doc, 4), row(&doc, 2), row(&doc, 3)],
        };
        assert_eq!(
            run(&doc, &op).unwrap(),
            "| h |\n|---|\n| a |\n| b |\n| c |\n"
        );
        let op = Operation::ReorderTableRows {
            rows: vec![row(&doc, 4), row(&doc, 2)],
        };
        assert_eq!(run(&doc, &op), Err(OperationError::InvalidOrder));
        let op = Operation::ReorderTableRows {
            rows: vec![row(&doc, 2), row(&doc, 2)],
        };
        assert_eq!(run(&doc, &op), Err(OperationError::InvalidOrder));
        let op = Operation::ReorderTableRows { rows: vec![] };
        assert_eq!(run(&doc, &op), Err(OperationError::InvalidOrder));
    }

    #[test]
    fn a_column_is_inserted_removed_and_moved_in_every_row() {
        let doc = parse("| a | b |\n|---+---|\n| c |\n");
        let t = NodeRef::of(&table(&doc));
        let op = Operation::InsertTableColumn { target: t, at: 1 };
        assert_eq!(
            run(&doc, &op).unwrap(),
            "| a |  | b |\n|---+---+---|\n| c |  |  |\n"
        );
        let op = Operation::InsertTableColumn { target: t, at: 2 };
        assert_eq!(
            run(&doc, &op).unwrap(),
            "| a | b |  |\n|---+---+---|\n| c |  |  |\n"
        );
        let op = Operation::InsertTableColumn { target: t, at: 3 };
        assert_eq!(run(&doc, &op), Err(OperationError::InvalidOffset));
        let op = Operation::DeleteTableColumn {
            target: t,
            column: 0,
        };
        assert_eq!(run(&doc, &op).unwrap(), "| b |\n|---|\n|  |\n");
        let op = Operation::MoveTableColumn {
            target: t,
            column: 0,
            to: 1,
        };
        assert_eq!(run(&doc, &op).unwrap(), "| b | a |\n|---+---|\n|  | c |\n");
        let op = Operation::MoveTableColumn {
            target: t,
            column: 1,
            to: 1,
        };
        assert_eq!(run(&doc, &op).unwrap(), "| a | b |\n|---+---|\n| c |\n");
        let one = parse("| a |\n");
        let op = Operation::DeleteTableColumn {
            target: NodeRef::of(&table(&one)),
            column: 0,
        };
        assert!(matches!(
            run(&one, &op),
            Err(OperationError::NotAllowedHere { .. })
        ));
    }

    #[test]
    fn a_cell_is_set_and_a_short_row_grows_to_it() {
        let doc = parse("| a | b |\n| c |\n");
        let op = Operation::SetTableCell {
            target: row(&doc, 0),
            column: 1,
            text: "<10>".into(),
        };
        assert_eq!(run(&doc, &op).unwrap(), "| a | <10> |\n| c |\n");
        let op = Operation::SetTableCell {
            target: row(&doc, 1),
            column: 2,
            text: "x".into(),
        };
        assert_eq!(run(&doc, &op).unwrap(), "| a | b |\n| c |  | x |\n");
        let op = Operation::SetTableCell {
            target: row(&doc, 0),
            column: 0,
            text: "a".into(),
        };
        assert_eq!(run(&doc, &op).unwrap(), "| a | b |\n| c |\n");
        let op = Operation::SetTableCell {
            target: row(&doc, 0),
            column: 0,
            text: "a\nb".into(),
        };
        assert_eq!(run(&doc, &op), Err(OperationError::InvalidText));
        let rule = parse("|---|\n");
        let op = Operation::SetTableCell {
            target: row(&rule, 0),
            column: 0,
            text: "a".into(),
        };
        assert!(matches!(
            run(&rule, &op),
            Err(OperationError::WrongKind { .. })
        ));
    }

    #[test]
    fn a_table_is_written_aligned_as_org_aligns_it() {
        assert_eq!(
            aligned("|a|bb|\n|-\n|ccc|1|\n| | 22 |\n"),
            "| a   | bb |\n|-----+----|\n| ccc |  1 |\n|     | 22 |\n"
        );
        // Short rows get every column; a rule of rules alone keeps its parts.
        assert_eq!(aligned("| a | b |\n| c\n"), "| a | b |\n| c |   |\n");
        assert_eq!(aligned("  | x |\n | y |\n"), "  | x |\n  | y |\n");
    }

    #[test]
    fn only_the_rows_that_change_are_rewritten() {
        let doc = parse("| a | b |\n| c |\n");
        let t = table(&doc);
        let layout = [
            ColumnLayout {
                width: 1,
                align: ColumnAlign::Left,
            },
            ColumnLayout {
                width: 1,
                align: ColumnAlign::Left,
            },
        ];
        let set = doc
            .align_table(NodeRef::of(&t), &layout, &chars(&doc))
            .unwrap();
        assert_eq!(set.edits().len(), 1);
        assert_eq!(set.edits()[0].replacement, "| c |   |\n");
        let aligned = parse("| a | b |\n");
        let set = aligned
            .align_table(NodeRef::of(&table(&aligned)), &layout, &chars(&aligned))
            .unwrap();
        assert_eq!(set.edits().len(), 0);
    }

    #[test]
    fn a_column_is_centred_with_the_odd_space_after_and_a_wide_cell_is_kept_whole() {
        let doc = parse("| a | long text |\n");
        let layout = [
            ColumnLayout {
                width: 4,
                align: ColumnAlign::Center,
            },
            ColumnLayout {
                width: 4,
                align: ColumnAlign::Right,
            },
        ];
        let set = doc
            .align_table(NodeRef::of(&table(&doc)), &layout, &chars(&doc))
            .unwrap();
        assert_eq!(doc.apply(&set).source(), "|  a   | long text |\n");
    }

    #[test]
    fn a_cookie_is_read_and_written() {
        use crate::ast::ColumnCookie;
        let c = ColumnCookie::read("<r10>").unwrap();
        assert_eq!(c.align, Some(ColumnAlign::Right));
        assert_eq!(c.width, Some(10));
        assert_eq!(c.written().as_deref(), Some("<r10>"));
        assert_eq!(
            ColumnCookie::read("<12>").unwrap().written().as_deref(),
            Some("<12>")
        );
        assert_eq!(
            ColumnCookie::read("<c>").unwrap().written().as_deref(),
            Some("<c>")
        );
        assert_eq!(ColumnCookie::read("<>"), None);
        assert_eq!(ColumnCookie::read("<x1>"), None);
        assert_eq!(ColumnCookie::read("< 1>"), None);
        let doc = parse("| a | b |\n|   | <r5> |\n| <l> | x |\n");
        let rows: Vec<TableRow> = table(&doc).rows().collect();
        assert!(!rows[0].is_cookie_row());
        assert!(rows[1].is_cookie_row());
        assert!(!rows[2].is_cookie_row());
        assert_eq!(
            rows[2].cells().next().and_then(|c| c.cookie()),
            Some(ColumnCookie {
                align: Some(ColumnAlign::Left),
                width: None
            })
        );
    }

    /// The text a case leaves in Emacs, from `tables/emacs.json`.
    fn emacs(case: &str) -> String {
        let json = include_str!("tables/emacs.json");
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

    /// A case's operation, from the table it runs on.
    type Case = Box<dyn Fn(&Document) -> Operation>;

    /// What a step writes: the operation, then the table aligned.
    fn step(src: &str, op: impl Fn(&Document) -> Operation) -> String {
        let doc = parse(src);
        aligned(&run(&doc, &op(&doc)).expect("the operation"))
    }

    #[test]
    fn a_table_is_aligned_as_emacs_aligns_it() {
        for (case, src) in [
            ("align", "|a|bb|\n|-\n|ccc|1|\n| | 22 |\n"),
            ("align-short", "| a | b |\n| c\n"),
            ("align-indent", "  | x |\n | y |\n"),
            ("align-cookie", "| a | b |\n| <c> |  |\n| xyz | 1 |\n"),
        ] {
            assert_eq!(aligned(src), emacs(case), "{case}");
        }
    }

    /// Org aligns after some commands and not others; a step always does,
    /// so each case is compared with Emacs's text aligned.
    #[test]
    fn rows_columns_and_cells_are_written_as_emacs_writes_them() {
        let t = |d: &Document| NodeRef::of(&table(d));
        let cases: Vec<(&str, &str, Case)> = vec![
            (
                "insert-row-above",
                "| a | bb |\n|---+----|\n| c | 1 |\n",
                Box::new(|d| Operation::InsertTableRow {
                    at: TableRowDest::Before(row(d, 2)),
                    row: TableRowInput::Cells(vec![]),
                }),
            ),
            (
                "insert-row-below",
                "| a | bb |\n|---+----|\n| c | 1 |\n",
                Box::new(|d| Operation::InsertTableRow {
                    at: TableRowDest::After(row(d, 2)),
                    row: TableRowInput::Cells(vec![]),
                }),
            ),
            (
                "kill-row",
                "| a | bb |\n|---+----|\n| c | 1 |\n| d | 2 |\n",
                Box::new(|d| Operation::DeleteTableRow { target: row(d, 2) }),
            ),
            (
                "kill-rule",
                "| a | bb |\n|---+----|\n| c | 1 |\n",
                Box::new(|d| Operation::DeleteTableRow { target: row(d, 1) }),
            ),
            (
                "move-row-down",
                "| a | bb |\n| c | 1 |\n| d | 2 |\n",
                Box::new(|d| Operation::MoveTableRow {
                    target: row(d, 1),
                    to: TableRowDest::After(row(d, 2)),
                }),
            ),
            (
                "move-row-up",
                "| a | bb |\n| c | 1 |\n| d | 2 |\n",
                Box::new(|d| Operation::MoveTableRow {
                    target: row(d, 2),
                    to: TableRowDest::Before(row(d, 1)),
                }),
            ),
            (
                "insert-hline",
                "| a | bb |\n| c | 1 |\n",
                Box::new(|d| Operation::InsertTableRow {
                    at: TableRowDest::After(row(d, 0)),
                    row: TableRowInput::Rule,
                }),
            ),
            (
                "insert-column",
                "| a | bb |\n|---+----|\n| c | 1 |\n",
                Box::new(move |d| Operation::InsertTableColumn {
                    target: t(d),
                    at: 1,
                }),
            ),
            (
                "delete-column",
                "| a | bb |\n|---+----|\n| c | 1 |\n",
                Box::new(move |d| Operation::DeleteTableColumn {
                    target: t(d),
                    column: 0,
                }),
            ),
            (
                "move-column-right",
                "| a | bb |\n|---+----|\n| c | 1 |\n",
                Box::new(move |d| Operation::MoveTableColumn {
                    target: t(d),
                    column: 0,
                    to: 1,
                }),
            ),
            (
                "set-cell",
                "| a | bb |\n| c | 1 |\n",
                Box::new(|d| Operation::SetTableCell {
                    target: row(d, 1),
                    column: 1,
                    text: "long text".into(),
                }),
            ),
            (
                "sort",
                "| h |\n|---|\n| b |\n| c |\n| a |\n",
                Box::new(|d| Operation::ReorderTableRows {
                    rows: vec![row(d, 4), row(d, 2), row(d, 3)],
                }),
            ),
        ];
        for (case, src, op) in cases {
            assert_eq!(step(src, op), aligned(&emacs(case)), "{case}");
        }
    }
}
