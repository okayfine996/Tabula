//! A virtual row for each staged value, in the same order as the SQL review.
//! The index stores one entry per record and only the changed column offsets
//! for updates. Cells, including binary attachments, stay in their snapshots.
use std::ops::Range;

use super::*;
use crate::i18n::by_locale;

enum Values {
    Update(StagedRowEdit, Vec<usize>),
    Delete(StagedRowDelete),
    Insert(StagedRowInsert),
}

struct Record {
    row: usize,
    range: Range<usize>,
    values: Values,
}

#[derive(Default)]
pub(super) struct Changes {
    records: Vec<Record>,
    length: usize,
}

impl Changes {
    pub(super) fn new(snapshot: GridDraftSnapshot, first_insert: usize) -> Self {
        let mut changes = Self::default();
        for (row, edit) in snapshot.edits {
            let columns = edit
                .original
                .values()
                .iter()
                .zip(edit.updated.iter())
                .enumerate()
                .filter_map(|(i, (a, b))| (a != b).then_some(i))
                .collect::<Vec<_>>();
            changes.add(row, columns.len(), Values::Update(edit, columns));
        }
        for (row, delete) in snapshot.deletions {
            changes.add(row, delete.0.len(), Values::Delete(delete));
        }
        for (index, insert) in snapshot.inserts.into_iter().enumerate() {
            changes.add(
                first_insert.saturating_add(index),
                insert.columns.len(),
                Values::Insert(insert),
            );
        }
        changes
    }

    fn add(&mut self, row: usize, count: usize, values: Values) {
        let start = self.length;
        self.length = start.saturating_add(count);
        self.records.push(Record {
            row,
            range: start..self.length,
            values,
        });
    }

    fn value(&self, index: usize) -> Option<Cell<'_>> {
        let record = self
            .records
            .get(self.records.partition_point(|r| r.range.end <= index))?;
        let offset = index.checked_sub(record.range.start)?;
        let (kind, name, before, after, implicit) = match &record.values {
            Values::Update(edit, cols) => {
                let i = *cols.get(offset)?;
                (
                    by_locale("修改", "Edit"),
                    edit.columns.get(i)?,
                    edit.original.values().get(i),
                    edit.updated.get(i),
                    false,
                )
            }
            Values::Delete((names, original)) => (
                by_locale("删除", "Delete"),
                names.get(offset)?,
                original.values().get(offset),
                None,
                false,
            ),
            Values::Insert(insert) => {
                let implicit = !*insert.explicit_values.get(offset)?;
                (
                    by_locale("新增", "Add"),
                    insert.columns.get(offset)?,
                    None,
                    insert.values.get(offset).filter(|_| !implicit),
                    implicit,
                )
            }
        };
        Some(Cell {
            row: record.row.saturating_add(1),
            kind,
            name,
            before,
            after,
            implicit,
        })
    }

    pub(super) fn view(self: &Rc<Self>, height: f32) -> Div {
        let changes = self.clone();
        let list = uniform_list("staged-changes", self.length, move |range, _, _| {
            range
                .filter_map(|index| {
                    let cell = changes.value(index)?;
                    let field = format!("{} {} · {}", cell.kind, cell.row, cell.name);
                    let item = |left: bool, value: Option<&DbValue>| {
                        let label = if left {
                            by_locale("复制原值", "Copy original value")
                        } else {
                            by_locale("复制新值", "Copy new value")
                        };
                        let text = if !left && cell.implicit {
                            tf!("数据库默认值", "Database default")
                        } else {
                            comparison::preview(value)
                        };
                        let data = changes.clone();
                        Button::new(format!("change-{left}-{}-{}", cell.row, cell.name))
                            .ghost()
                            .small()
                            .px_1()
                            .flex_1()
                            .min_w_0()
                            .justify_start()
                            .disabled(value.is_none())
                            .accessibility_label(format!("{label} · {field} · {text}"))
                            .tooltip(format!("{label} · {text}"))
                            .child(comparison::value_text(text, value.is_some(), left))
                            .on_click(move |_, _, cx| {
                                if let Some(cell) = data.value(index)
                                    && let Some(value) = if left { cell.before } else { cell.after }
                                {
                                    cx.write_to_clipboard(value.display().into());
                                }
                            })
                    };
                    Some(
                        comparison::field_row()
                            .child(div().min_w_0().flex_1().truncate().child(field.clone()))
                            .child(item(true, cell.before))
                            .child(item(false, cell.after)),
                    )
                })
                .collect::<Vec<_>>()
        })
        .size_full();
        column()
            .min_w_0()
            .gap_1()
            .child(comparison::field_headings(
                by_locale("修改前", "Before"),
                by_locale("修改后", "After"),
            ))
            .child(div().h(px((height - 325.).clamp(96., 320.))).child(list))
    }
}

struct Cell<'a> {
    row: usize,
    kind: &'static str,
    name: &'a str,
    before: Option<&'a DbValue>,
    after: Option<&'a DbValue>,
    implicit: bool,
}
