//! Stage, validate, undo and commit data changes.
use super::*;
use crate::{
    i18n::{count_text, tf, tr},
    state::QueryOutcome,
};
mod changes;
pub(super) mod conflict;
pub(super) mod preview;
use crate::db::schema::TableColumn;

pub(super) fn automatic_value(
    kind: &DatabaseKind,
    schema: &TableSchema,
    column: &TableColumn,
) -> bool {
    import::is_generated_column(kind, column)
        || (column.primary_key && column.default_value.is_some())
        || kind
            .engine()
            .data()
            .is_some_and(|data| data.assigns(schema, column))
}

/// Whether a new row cannot go without a value for this column.
pub(super) fn needs_value(kind: &DatabaseKind, schema: &TableSchema, column: &TableColumn) -> bool {
    !column.nullable && column.default_value.is_none() && !automatic_value(kind, schema, column)
}

/// The first column of an added row that needs a value and has none.
fn missing_value(
    draft: &StagedRowInsert,
    schema: &TableSchema,
    kind: &DatabaseKind,
) -> Option<usize> {
    draft
        .columns
        .iter()
        .zip(&draft.explicit_values)
        .position(|(name, explicit)| {
            !explicit
                && schema
                    .columns
                    .iter()
                    .any(|column| column.name == *name && needs_value(kind, schema, column))
        })
}

fn missing_value_text(name: &str) -> String {
    tf!("请填写必填字段“{name}”", "“{name}” needs a value")
}

/// What to say about the cell being edited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum EditHint {
    /// The new row cannot be added until this column has a value.
    Missing(String),
    /// The column takes no null.
    NotNull,
    /// The column takes a null, or nothing is known about it.
    Nullable,
    /// The text was not taken, for this reason.
    Rejected(String),
}

impl EditHint {
    fn new(
        name: &str,
        draft: Option<&StagedRowInsert>,
        schema: &TableSchema,
        kind: &DatabaseKind,
    ) -> Self {
        let Some(column) = schema.columns.iter().find(|column| column.name == name) else {
            return Self::Nullable;
        };
        let unset = draft.is_some_and(|draft| {
            draft
                .columns
                .iter()
                .zip(&draft.explicit_values)
                .any(|(column, explicit)| column == name && !explicit)
        });
        if unset && needs_value(kind, schema, column) {
            Self::Missing(name.to_owned())
        } else if column.nullable {
            Self::Nullable
        } else {
            Self::NotNull
        }
    }

    /// The color that says how urgent the hint is, or `None` for plain advice.
    pub(super) fn alert(&self) -> Option<Rgba> {
        match self {
            Self::Missing(_) => Some(warning()),
            Self::Rejected(_) => Some(danger()),
            Self::NotNull | Self::Nullable => None,
        }
    }

    pub(super) fn text(&self) -> String {
        match self {
            Self::Missing(name) => missing_value_text(name),
            Self::Rejected(reason) => reason.clone(),
            Self::NotNull => tr("Tab 切换字段 · 此字段不能为空").to_owned(),
            Self::Nullable => tr("Tab 切换字段 · 输入 NULL 设为空值").to_owned(),
        }
    }
}

fn first_entry_column(
    order: &[usize],
    columns: &[String],
    schema: Option<&TableSchema>,
    kind: &DatabaseKind,
) -> Option<usize> {
    // A blank row should lead with a required field. Keep the user's pinned
    // order for ties and never move the cursor into a hidden/generated field.
    order
        .iter()
        .copied()
        .filter_map(|i| {
            let name = columns.get(i)?;
            let Some(schema) = schema else {
                return Some((i, 0));
            };
            let column = schema.columns.iter().find(|c| c.name == *name)?;
            if import::is_non_importable_column(kind, column) {
                return None;
            }
            let priority = if automatic_value(kind, schema, column) {
                3
            } else if column.default_value.is_some() {
                2
            } else if column.nullable && !column.primary_key {
                1
            } else {
                0
            };
            Some((i, priority))
        })
        .min_by_key(|(_, priority)| *priority)
        .map(|(i, _)| i)
}

/// Edits belong to the current result page of one table tab. Replacing the
/// page, committing, discarding or dropping that tab also drops its history.
#[derive(Default)]
pub(super) struct GridHistory {
    past: std::collections::VecDeque<GridDraftSnapshot>,
    future: Vec<GridDraftSnapshot>,
}

impl GridHistory {
    const LIMIT: usize = 100;
    pub(super) fn clear(&mut self) {
        self.past.clear();
        self.future.clear();
    }
    pub(super) fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }
    pub(super) fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }
    pub(super) fn record(&mut self, snapshot: GridDraftSnapshot) {
        self.future.clear();
        if self.past.len() >= Self::LIMIT {
            self.past.pop_front();
        }
        self.past.push_back(snapshot);
    }
    fn step(&mut self, redo: bool, current: GridDraftSnapshot) -> Option<GridDraftSnapshot> {
        if redo {
            let next = self.future.pop()?;
            self.past.push_back(current);
            Some(next)
        } else {
            let previous = self.past.pop_back()?;
            self.future.push(current);
            Some(previous)
        }
    }
}

impl Workspace {
    fn insert_index(&self, row: usize) -> Option<usize> {
        // Page changes and sorting are disabled while the page has drafts.
        let local = row.checked_sub(self.page_offset as usize)?;
        let index = local.checked_sub(self.results.lock().get(self.selected_result)?.rows.len())?;
        (index < self.staged_row_inserts.len()).then_some(index)
    }

    /// What to say about the cell being edited, from what its column accepts.
    pub(super) fn edit_hint(&self) -> EditHint {
        if let Some(reason) = &self.cell_error {
            return EditHint::Rejected(reason.clone());
        }
        let schema = self.schema.lock();
        let (Some(pick), Some(schema), Some(active)) =
            (&self.selected_cell, schema.as_ref(), &self.session.active)
        else {
            return EditHint::Nullable;
        };
        let Some(name) = pick.columns.get(pick.col) else {
            return EditHint::Nullable;
        };
        let draft = self
            .insert_index(pick.row)
            .and_then(|index| self.staged_row_inserts.get(index));
        EditHint::new(name, draft, schema, &active.config.kind)
    }

    pub(super) fn cell_uses_default(&self, pick: &GridPick) -> bool {
        let Some(i) = self.insert_index(pick.row) else {
            return false;
        };
        if self.staged_row_inserts[i].explicit_values[pick.col] {
            return false;
        }
        let Some(active) = self.session.active.as_ref() else {
            return false;
        };
        self.schema.lock().as_ref().is_some_and(|schema| {
            schema
                .columns
                .iter()
                .find(|c| c.name == pick.columns[pick.col])
                .is_some_and(|column| {
                    column.default_value.is_some()
                        || automatic_value(&active.config.kind, schema, column)
                })
        })
    }

    pub(super) fn grid_snapshot(&self) -> GridDraftSnapshot {
        GridDraftSnapshot {
            edits: self.staged_row_edits.clone(),
            deletions: self.staged_row_deletions.clone(),
            inserts: self.staged_row_inserts.clone(),
        }
    }
    fn record_grid_undo(&mut self) {
        self.keep_current_table();
        let current = self.grid_snapshot();
        self.query_tabs[self.active_tab_index]
            .edit_history
            .record(current);
    }
    /// Puts the keyboard on the grid, or back in the cell that is still being edited.
    pub(super) fn focus_grid(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing_cell.is_some() {
            let editor = self.fields.grid_edit.read(cx).focus_handle(cx);
            window.focus(&editor, cx);
        } else if let Some(tab) = self.query_tabs.get(self.active_tab_index) {
            window.focus(&tab.presentation.focus, cx);
        }
    }
    pub(super) fn step_grid_history(
        &mut self,
        redo: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.grid_query
            || self.grid_is_read_only()
            || self.is_importing
            || self.has_overlay()
            || self.editing_cell.is_some()
        {
            return;
        }
        let current = self.grid_snapshot();
        let Some(snapshot) = self.query_tabs[self.active_tab_index]
            .edit_history
            .step(redo, current)
        else {
            *self.notice.lock() = if redo {
                tr("没有可重做的修改")
            } else {
                tr("没有可撤销的修改")
            }
            .into();
            cx.notify();
            return;
        };
        self.staged_row_edits = snapshot.edits;
        self.staged_row_deletions = snapshot.deletions;
        self.staged_row_inserts = snapshot.inserts;
        self.grid_sql_preview = None;
        self.clear_cell_selection();
        self.focus_grid(window, cx);
        *self.notice.lock() = if redo {
            tr("已重做修改")
        } else {
            tr("已撤销最近的修改")
        }
        .into();
        cx.notify();
    }

    pub(super) fn stage_grid_cell_edit(&mut self, cx: &mut Context<Self>) {
        let input = &self.fields.grid_edit;
        let value = input.read(cx).value().to_string();
        self.stage_grid_value(&value, cx);
    }

    pub(super) fn stage_grid_value(&mut self, value: &str, cx: &mut Context<Self>) {
        self.cell_error = None;
        if self.grid_is_read_only() || !self.grid_query || self.is_importing {
            *self.notice.lock() = tr("当前表格为只读").into();
            cx.notify();
            return;
        }
        let Some(cell) = self
            .selected_cell
            .clone()
            .filter(|p| self.editing_cell == Some((p.row, p.col)))
        else {
            return;
        };
        let implicit = self.cell_uses_default(&cell);
        if implicit && value.eq_ignore_ascii_case("DEFAULT") {
            self.editing_cell = None;
            *self.notice.lock() = tr("将使用数据库默认值").into();
            cx.notify();
            return;
        }
        let col = cell.col;
        let Some(previous) = cell.values.values().get(col) else {
            return;
        };
        let kind = self
            .session
            .active
            .as_ref()
            .map(|a| a.config.kind.clone())
            .unwrap_or_default();
        let field = self
            .schema
            .lock()
            .as_ref()
            .and_then(|s| s.columns.iter().find(|c| c.name == cell.columns[col]))
            .cloned();
        let updated_value = match parse_grid_input(value, previous, &kind, field.as_ref()) {
            Ok(value) => value,
            Err(error) => {
                *self.notice.lock() =
                    tf!("无效的单元格值 · {error}", "Invalid cell value · {error}");
                self.cell_error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        self.stage_typed_cell(cell, updated_value, cx);
    }

    pub(super) fn stage_typed_cell(
        &mut self,
        cell: GridPick,
        updated_value: DbValue,
        cx: &mut Context<Self>,
    ) {
        if self.grid_is_read_only()
            || !self.grid_query
            || self.is_importing
            || self.session.is_running
            || self.staged_row_deletions.contains_key(&cell.row)
        {
            *self.notice.lock() = tr("当前单元格不可编辑").into();
            cx.notify();
            return;
        }
        let implicit = self.cell_uses_default(&cell);
        let GridPick {
            row,
            col,
            columns,
            values,
            ..
        } = cell;
        let Some(previous) = values.values().get(col) else {
            return;
        };
        if &updated_value == previous && !implicit {
            self.editing_cell = None;
            *self.notice.lock() = tr("数值未改变").into();
            cx.notify();
            return;
        }
        self.record_grid_undo();
        let updated = if let Some(i) = self.insert_index(row) {
            let insert = &mut self.staged_row_inserts[i];
            Arc::make_mut(&mut insert.values)[col] = updated_value;
            insert.explicit_values[col] = true;
            insert.values.clone()
        } else {
            let original = self
                .staged_row_edits
                .get(&row)
                .map_or_else(|| values.clone(), |s| s.original.clone());
            let mut updated = values.values().to_vec();
            updated[col] = updated_value;
            let updated = Arc::new(updated);
            self.staged_row_deletions.remove(&row);
            if original.values() == updated.as_slice() {
                self.staged_row_edits.remove(&row);
            } else {
                self.staged_row_edits.insert(
                    row,
                    StagedRowEdit {
                        columns,
                        original,
                        updated: updated.clone(),
                    },
                );
            }
            updated
        };
        self.selection_revision = self.selection_revision.wrapping_add(1);
        if let Some(pick) = self.selected_cell.as_mut() {
            pick.values = GridRowSelection::Owned(updated);
        }
        self.grid_sql_preview = None;
        self.editing_cell = None;
        *self.notice.lock() = tr("单元格修改已暂存").into();
        cx.notify();
    }

    pub(super) fn restore_grid_cell_original(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((row, col)) = self.editing_cell else {
            return;
        };
        self.cell_error = None;
        let Some(cell) = self
            .selected_cell
            .as_ref()
            .filter(|p| (p.row, p.col) == (row, col))
        else {
            return;
        };
        let value = if let Some(staged) = self.staged_row_edits.get(&row) {
            staged.original.values()[col].clone()
        } else if self.insert_index(row).is_some() {
            DbValue::Null
        } else {
            cell.values.values()[col].clone()
        };
        if let Some(i) = self.insert_index(row) {
            if self.staged_row_inserts[i].explicit_values[col] {
                self.record_grid_undo();
                let insert = &mut self.staged_row_inserts[i];
                Arc::make_mut(&mut insert.values)[col] = DbValue::Null;
                insert.explicit_values[col] = false;
                self.selection_revision = self.selection_revision.wrapping_add(1);
                if let Some(cell) = self.selected_cell.as_mut() {
                    cell.values = GridRowSelection::Owned(insert.values.clone());
                }
            }
        } else if cell.values.values()[col] != value {
            self.stage_grid_value(&grid_edit_text(&value), cx);
            self.editing_cell = Some((row, col));
        }
        {
            let input = &self.fields.grid_edit;
            let text = if self
                .selected_cell
                .as_ref()
                .is_some_and(|p| self.cell_uses_default(p))
            {
                "DEFAULT".into()
            } else {
                grid_edit_text(&value)
            };
            input.update(cx, |state, cx| {
                state.set_value(text, window, cx);
                state.select_all(window, cx);
            });
            window.focus(&input.read(cx).focus_handle(cx), cx);
        }
        *self.notice.lock() = tr("已还原原始值").into();
        self.grid_sql_preview = None;
        cx.notify();
    }

    pub(super) fn cancel_grid_cell_edit(&mut self, cx: &mut Context<Self>) {
        self.editing_cell = None;
        *self.notice.lock() = tr("已取消单元格编辑").into();
        cx.notify();
    }

    pub(super) fn stage_grid_row_delete(&mut self, cx: &mut Context<Self>) {
        if !self.grid_query
            || self.grid_is_read_only()
            || self.editing_cell.is_some()
            || self.is_importing
        {
            *self.notice.lock() = tr("请先结束编辑，并确认表格可写").into();
            cx.notify();
            return;
        }
        let Some(cell) = self.selected_cell.clone() else {
            *self.notice.lock() = tr("请先选择一行").into();
            cx.notify();
            return;
        };
        self.record_grid_undo();
        let row = cell.row;
        let notice = if let Some(index) = self.insert_index(row) {
            self.staged_row_inserts.remove(index);
            tr("已移除新增行")
        } else if self.staged_row_deletions.remove(&row).is_some() {
            tr("已取消删除")
        } else {
            let original = self
                .staged_row_edits
                .remove(&row)
                .map_or(cell.values, |s| s.original);
            self.staged_row_deletions
                .insert(row, (cell.columns, original));
            tr("已标记删除")
        };
        self.clear_cell_selection();
        self.grid_sql_preview = None;
        *self.notice.lock() = notice.into();
        cx.notify();
    }

    pub(super) fn duplicate_grid_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cell) = self.selected_cell.clone() else {
            return;
        };
        if self.staged_row_deletions.contains_key(&cell.row) {
            *self.notice.lock() = tr("所选行已标记删除，请先撤销删除").into();
            cx.notify();
            return;
        }
        self.start_grid_insert(Some(cell), window, cx);
    }

    pub(super) fn clear_grid_changes(&mut self, cx: &mut Context<Self>) {
        self.staged_row_edits.clear();
        self.staged_row_deletions.clear();
        self.staged_row_inserts.clear();
        self.query_tabs[self.active_tab_index].edit_history.clear();
        self.grid_sql_preview = None;
        self.clear_cell_selection();
        *self.notice.lock() = tr("已放弃表格修改").into();
        cx.notify();
    }

    pub(super) fn has_grid_drafts(&self) -> bool {
        !self.staged_row_edits.is_empty()
            || !self.staged_row_deletions.is_empty()
            || !self.staged_row_inserts.is_empty()
    }

    pub(super) fn grid_is_read_only(&self) -> bool {
        self.selected_table_is_view
            || self.editor_transaction().is_open()
            || self.session.active.as_ref().is_none_or(|active| {
                active.config.read_only || !active.driver.supports_transactions()
            })
    }

    pub(super) fn add_grid_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_grid_insert(None, window, cx);
    }

    fn start_grid_insert(
        &mut self,
        source: Option<GridPick>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.grid_query
            || self.grid_is_read_only()
            || self.editing_cell.is_some()
            || self.is_importing
        {
            *self.notice.lock() = tr("请先结束编辑，并确认表格可写").into();
            cx.notify();
            return;
        }
        let Some(result) = self.results.lock().get(self.selected_result).cloned() else {
            return;
        };
        let Some(active) = &self.session.active else {
            return;
        };
        let kind = &active.config.kind;
        let schema = self.schema.lock().clone();
        let order =
            results::column_order(&result.columns, &self.hidden_columns, &self.frozen_columns);
        let columns = Arc::new(
            result
                .columns
                .iter()
                .map(|c| c.name.clone())
                .collect::<Vec<_>>(),
        );
        let Some(col) = first_entry_column(&order, &columns, schema.as_ref(), kind) else {
            *self.notice.lock() = tr("请先显示至少一个可编辑字段").into();
            cx.notify();
            return;
        };
        let mut values = vec![DbValue::Null; columns.len()];
        let mut explicit_values = vec![false; columns.len()];
        if let Some(cell) = &source {
            let copied = self
                .insert_index(cell.row)
                .map(|index| &self.staged_row_inserts[index]);
            for (i, name) in columns.iter().enumerate() {
                if copied.is_some_and(|draft| !draft.explicit_values[i]) {
                    continue;
                }
                if let Some(schema) = schema.as_ref()
                    && let Some(field) = schema.columns.iter().find(|c| c.name == *name)
                    && automatic_value(kind, schema, field)
                {
                    continue;
                }
                values[i] = cell.values.values()[i].clone();
                explicit_values[i] = true;
            }
        }
        let values = Arc::new(values);
        self.record_grid_undo();
        let local = result.rows.len() + self.staged_row_inserts.len();
        let row = self.page_offset as usize + local;
        self.staged_row_inserts.push(StagedRowInsert {
            columns: columns.clone(),
            values: values.clone(),
            explicit_values,
        });
        self.grid_sql_preview = None;
        self.reveal_grid_column(&result, &order, col);
        self.grid_vertical_scroll
            .scroll_to_item(local, ScrollStrategy::Bottom);
        self.pick_cell(
            &GridPick {
                order: Arc::new(order),
                columns,
                values: GridRowSelection::Owned(values),
                row,
                col,
            },
            false,
            cx,
        );
        self.begin_cell_edit(row, col, window, cx);
        *self.notice.lock() = if source.is_some() {
            tr("已复制为新行，请核对唯一字段")
        } else {
            tr("已新增一行 · 按回车暂存字段值")
        }
        .into();
        cx.notify();
    }

    fn grid_change_statements(
        &self,
        kind: &DatabaseKind,
        table: &str,
        schema: &TableSchema,
    ) -> anyhow::Result<Vec<String>> {
        if schema.name != table {
            anyhow::bail!(tr("表结构与所选数据表不匹配，请刷新"));
        }
        let mut statements = Vec::new();
        for staged in self.staged_row_edits.values() {
            statements.push(import::build_update_row_statement(
                kind,
                table,
                &staged.columns,
                staged.original.values(),
                &staged.updated,
                schema,
            )?);
        }
        for (columns, original) in self.staged_row_deletions.values() {
            statements.push(import::build_delete_row_statement(
                kind,
                table,
                columns,
                original.values(),
                schema,
            )?);
        }
        for staged in &self.staged_row_inserts {
            let mut columns = Vec::new();
            let mut values = Vec::new();
            for ((name, value), explicitly_set) in staged
                .columns
                .iter()
                .zip(staged.values.iter())
                .zip(&staged.explicit_values)
            {
                let column = schema
                    .columns
                    .iter()
                    .find(|column| column.name == *name)
                    .ok_or_else(|| {
                        anyhow::anyhow!(tf!(
                            "目标表中没有字段 {name}",
                            "The target table has no column {name}"
                        ))
                    })?;
                let explicitly_set = *explicitly_set;
                if !explicitly_set {
                    if needs_value(kind, schema, column) {
                        anyhow::bail!(missing_value_text(name));
                    }
                    continue;
                }
                if import::is_non_importable_column(kind, column) {
                    anyhow::bail!(tf!(
                        "字段 {name} 由数据库生成，不能直接写入",
                        "The database generates column {name}. It cannot be written directly"
                    ));
                }
                columns.push(name.clone());
                values.push(value.clone());
            }
            if columns.is_empty() {
                statements.push(import::build_default_insert_statement(kind, table, schema)?);
            } else {
                statements.extend(import::build_insert_statements(
                    kind,
                    table,
                    &columns,
                    &[values],
                    schema,
                    import::ConflictStrategy::Abort,
                )?);
            }
        }
        if statements.is_empty() {
            anyhow::bail!(tr("没有待提交的修改"));
        }
        Ok(statements)
    }

    /// Shows the SQL of the staged changes, or opens the first cell that still needs a value.
    pub(super) fn review_grid_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.edit_missing_value(window, cx) {
            self.preview_grid_changes(cx);
        }
    }

    /// Opens the first required cell without a value in the added rows. Returns whether it did.
    fn edit_missing_value(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let missing = {
            let schema = self.schema.lock();
            let (Some(active), Some(schema)) = (&self.session.active, schema.as_ref()) else {
                return false;
            };
            self.staged_row_inserts
                .iter()
                .enumerate()
                .find_map(|(index, draft)| {
                    let col = missing_value(draft, schema, &active.config.kind)?;
                    Some((index, col, draft.columns.clone(), draft.values.clone()))
                })
        };
        let Some((index, col, columns, values)) = missing else {
            return false;
        };
        let Some(result) = self.results.lock().get(self.selected_result).cloned() else {
            return false;
        };
        let Some(name) = columns.get(col).cloned() else {
            return false;
        };
        // The message has to do for a column that is not shown.
        if self.editing_cell.is_some() || self.hidden_columns.contains(&name) {
            return false;
        }
        let order =
            results::column_order(&result.columns, &self.hidden_columns, &self.frozen_columns);
        let local = result.rows.len() + index;
        let row = self.page_offset as usize + local;
        self.reveal_grid_column(&result, &order, col);
        self.grid_vertical_scroll
            .scroll_to_item(local, ScrollStrategy::Nearest);
        self.pick_cell(
            &GridPick {
                order: Arc::new(order),
                columns,
                values: GridRowSelection::Owned(values),
                row,
                col,
            },
            false,
            cx,
        );
        self.begin_cell_edit(row, col, window, cx);
        *self.notice.lock() = missing_value_text(&name);
        cx.notify();
        true
    }

    pub(super) fn preview_grid_changes(&mut self, cx: &mut Context<Self>) {
        let (Some(active), Some(table), Some(schema)) = (
            self.session.active.as_ref(),
            self.selected_table.lock().clone(),
            self.schema.lock().clone(),
        ) else {
            *self.notice.lock() = tr("暂存修改前请加载表结构").into();
            cx.notify();
            return;
        };
        match self.grid_change_statements(&active.config.kind, &table, &schema) {
            Ok(statements) => {
                let count = statements.len();
                let sql = preview::GridPreview::new(statements);
                self.grid_conflict = None;
                self.grid_sql_preview = Some(sql);
                *self.notice.lock() = tf!(
                    "提交前核对 {} 条 SQL。若记录已变化，本批修改将回滚。",
                    "Check the SQL before you commit (statements: {}). If a record has changed, \
                     the whole batch is rolled back.",
                    count
                );
            }
            Err(error) => *self.notice.lock() = error.to_string(),
        }
        cx.notify();
    }

    pub(super) fn commit_grid_changes(&mut self, cx: &mut Context<Self>) {
        let (Some(active), Some(table), Some(schema)) = (
            self.session.active.clone(),
            self.selected_table.lock().clone(),
            self.schema.lock().clone(),
        ) else {
            *self.notice.lock() = tr("提交修改前请加载表结构").into();
            cx.notify();
            return;
        };
        if self.grid_is_read_only() {
            *self.notice.lock() = tr("当前表格为只读").into();
            cx.notify();
            return;
        }
        let statements = match self.grid_change_statements(&active.config.kind, &table, &schema) {
            Ok(statements) => statements,
            Err(error) => {
                *self.notice.lock() = error.to_string();
                cx.notify();
                return;
            }
        };
        if !self
            .grid_sql_preview
            .as_ref()
            .is_some_and(|approved| approved.matches(&statements))
        {
            *self.notice.lock() = tr("修改内容已变化，请重新预览").into();
            cx.notify();
            return;
        }
        if self.session.is_running || self.is_importing || self.session.export_cancel.is_some() {
            *self.notice.lock() = tr("请等待当前操作完成").into();
            cx.notify();
            return;
        }
        let driver = active.driver.clone();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let history = self.state.clone();
        let connection_name = active.config.name.clone();
        let history_database = history_database_name(&active.config);
        // Optimistic predicates contain the entire original row, including
        // untouched fields. Keep that data out of the on-disk query history.
        let logged_sql = tf!(
            "-- 表格修改 · {}  ·  新增 {}  更新 {}  删除 {}",
            "-- Table changes · {}  ·  inserted {}  updated {}  deleted {}",
            table.replace(char::is_control, " "),
            self.staged_row_inserts.len(),
            self.staged_row_edits.len(),
            self.staged_row_deletions.len()
        );
        let started = std::time::Instant::now();
        let count = statements.len();
        self.is_importing = true;
        *notice.lock() = tf!("正在提交 {count} 条修改…", "Committing changes ({count})…");
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    driver.ensure_atomic_import_target(&table).await?;
                    driver.execute_transaction(&statements).await
                })
                .await;
            let elapsed = started.elapsed().as_millis() as u64;
            match result {
                Ok(Ok(affected)) => {
                    let _ = history
                        .record_query(
                            &runtime,
                            &connection_name,
                            &history_database,
                            &logged_sql,
                            elapsed,
                            QueryOutcome::Success(affected),
                        )
                        .await;
                    let outcome = tf!(
                        "已提交修改，影响 {} 行",
                        "Changes committed · rows affected: {}",
                        count_text(affected)
                    );
                    let _ = this.update(cx, |state, cx| {
                        state.is_importing = false;
                        state.staged_row_edits.clear();
                        state.staged_row_deletions.clear();
                        state.staged_row_inserts.clear();
                        state.query_tabs[state.active_tab_index]
                            .edit_history
                            .clear();
                        state.grid_sql_preview = None;
                        state.refresh_after(outcome, cx);
                    });
                }
                Ok(Err(error)) | Err(error) => {
                    let raw_error = error_text(&error);
                    let failed_index = import::error_row_index(&raw_error, count);
                    let error_detail = match failed_index {
                        Some(i) => tf!(
                            "第 {} 条修改 · {}",
                            "Change {} · {}",
                            i + 1,
                            import::import_error_detail(&raw_error, None)
                        ),
                        None => import::import_error_detail(&raw_error, None),
                    };
                    let rollback_failed = error.chain().any(|cause| {
                        cause
                            .to_string()
                            .contains("transaction rollback also failed")
                    });
                    let commit_uncertain = error
                        .chain()
                        .any(|cause| cause.to_string().contains("transaction commit failed"));
                    let conflict = failed_index.filter(|_| {
                        error.is::<crate::db::StaleRow>() && !rollback_failed && !commit_uncertain
                    });
                    let _ = history
                        .record_query(
                            &runtime,
                            &connection_name,
                            &history_database,
                            &logged_sql,
                            elapsed,
                            QueryOutcome::Failed,
                        )
                        .await;
                    *notice.lock() = if rollback_failed {
                        tf!(
                            "无法确认事务已回滚，已保留修改 · {error_detail}",
                            "Cannot confirm that the transaction was rolled back. Your changes \
                             were kept · {error_detail}"
                        )
                    } else if commit_uncertain {
                        tf!(
                            "无法确认提交结果，已保留修改 · {error_detail}",
                            "Cannot confirm the commit result. Your changes were kept · \
                             {error_detail}"
                        )
                    } else {
                        tf!(
                            "提交失败，已保留修改 · {error_detail}",
                            "Commit failed. Your changes were kept · {error_detail}"
                        )
                    };
                    let _ = this.update(cx, |state, cx| {
                        state.is_importing = false;
                        if let Some(index) = conflict {
                            state.read_conflict(index, cx);
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{
        DatabaseKind, DbValue, EditHint, StagedRowInsert, TableColumn, TableSchema,
        automatic_value, first_entry_column, grid_edit_text, missing_value, parse_grid_input,
        parse_grid_value,
    };

    #[test]
    fn grid_history_is_bounded_and_forgets_redo_on_new_edits_or_reload() {
        use super::{GridDraftSnapshot, GridHistory, StagedRowInsert};
        let snapshot = |v: i64| GridDraftSnapshot {
            inserts: vec![StagedRowInsert {
                columns: vec!["id".into()].into(),
                values: vec![DbValue::Int(v)].into(),
                explicit_values: vec![true],
            }],
            ..Default::default()
        };
        let mut history = GridHistory::default();
        for i in 0..120 {
            history.record(snapshot(i));
        }
        assert_eq!(history.past.len(), GridHistory::LIMIT);
        let last = history.step(false, snapshot(120)).unwrap();
        assert_eq!(last.inserts[0].values[0], DbValue::Int(119));
        let next = history.step(true, last).unwrap();
        assert_eq!(next.inserts[0].values[0], DbValue::Int(120));
        history.step(false, next);
        assert!(history.can_redo());
        history.record(snapshot(14));
        assert!(!history.can_redo());
        history.step(false, snapshot(16));
        history.clear();
        assert!(!history.can_undo() && !history.can_redo());
    }

    fn column(name: &str, ty: &str) -> TableColumn {
        TableColumn {
            name: name.into(),
            data_type: ty.into(),
            nullable: false,
            default_value: None,
            primary_key: false,
            extra: String::new(),
            comment: None,
        }
    }

    #[test]
    fn entry_prefers_visible_required_columns_in_display_order() {
        let mut id = column("id", "INTEGER");
        id.primary_key = true;
        let mut computed = column("total", "numeric");
        computed.extra = "GENERATED STORED".into();
        let mut state = column("state", "TEXT");
        state.default_value = Some("'pending'".into());
        let fields = vec![
            id,
            computed,
            state,
            column("name", "TEXT"),
            column("amount", "numeric(10,2)"),
        ];
        let names = fields.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
        let mut table = TableSchema {
            name: "test".into(),
            columns: fields,
            indexes: vec![],
            foreign_keys: vec![],
            ddl: String::new(),
        };
        let kind = DatabaseKind::Sqlite;
        assert_eq!(
            first_entry_column(&[0, 1, 2, 3, 4], &names, Some(&table), &kind),
            Some(3)
        );
        assert_eq!(
            first_entry_column(&[4, 0, 1, 2, 3], &names, Some(&table), &kind),
            Some(4)
        );
        assert_eq!(
            first_entry_column(&[1, 2, 4], &names, Some(&table), &kind),
            Some(4)
        );
        assert_eq!(first_entry_column(&[1], &names, Some(&table), &kind), None);

        let mut draft = StagedRowInsert {
            values: Arc::new(vec![DbValue::Null; names.len()]),
            explicit_values: vec![false; names.len()],
            columns: Arc::new(names),
        };
        for missing in [Some(3), Some(4), None] {
            assert_eq!(missing_value(&draft, &table, &kind), missing);
            if let Some(column) = missing {
                draft.explicit_values[column] = true;
            }
        }
        table.columns[3].primary_key = true;
        assert!(
            !automatic_value(&kind, &table, &table.columns[0]),
            "composite keys are not rowid aliases"
        );
        table.columns[3].primary_key = false;
        assert!(!automatic_value(
            &DatabaseKind::Postgres,
            &table,
            &table.columns[0]
        ));
        table.columns[0].extra = "BIGSERIAL".into();
        assert!(automatic_value(
            &DatabaseKind::Postgres,
            &table,
            &table.columns[0]
        ));
    }

    #[test]
    fn test_should_say_what_an_edited_cell_accepts() {
        let mut note = column("note", "TEXT");
        note.nullable = true;
        let table = TableSchema {
            name: "test".into(),
            columns: vec![column("name", "TEXT"), note],
            indexes: vec![],
            foreign_keys: vec![],
            ddl: String::new(),
        };
        let mut draft = StagedRowInsert {
            columns: Arc::new(vec!["name".into(), "note".into()]),
            values: Arc::new(vec![DbValue::Null; 2]),
            explicit_values: vec![false; 2],
        };
        let hint = |name: &str, draft: Option<&StagedRowInsert>| {
            EditHint::new(name, draft, &table, &DatabaseKind::Sqlite)
        };
        assert_eq!(hint("name", Some(&draft)), EditHint::Missing("name".into()));
        assert_eq!(hint("note", Some(&draft)), EditHint::Nullable);
        assert_eq!(hint("name", None), EditHint::NotNull);
        assert_eq!(hint("other", None), EditHint::Nullable);
        draft.explicit_values[0] = true;
        assert_eq!(hint("name", Some(&draft)), EditHint::NotNull);
    }

    #[test]
    fn grid_edit_preserves_null_literals_decimal_precision_and_binary_types() {
        for literal in [
            "NULL",
            "Null",
            r"\NULL",
            r"\\null",
            r"\NULL + text",
            "",
            "  ",
        ] {
            let value = DbValue::Text(literal.into());
            assert_eq!(
                parse_grid_value(&grid_edit_text(&value), &value).unwrap(),
                value
            );
        }
        assert_eq!(
            parse_grid_value("NULL", &DbValue::Text("data".into())).unwrap(),
            DbValue::Null
        );
        let price = column("price", "NUMERIC(34,8)");
        let input = "12345678901234567890.01230000";
        assert_eq!(
            parse_grid_input(
                input,
                &DbValue::Int(0),
                &DatabaseKind::Postgres,
                Some(&price)
            )
            .unwrap(),
            DbValue::Text(input.into())
        );
        let binary = column("raw", "BLOB");
        let parse =
            |input| parse_grid_input(input, &DbValue::Null, &DatabaseKind::Sqlite, Some(&binary));
        assert_eq!(parse("00FF").unwrap(), DbValue::Bytes(vec![0, 255]));
        assert!(parse("00x").is_err());
    }
}
