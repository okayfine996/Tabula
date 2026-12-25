//! A paste is one undoable grid change. Build it in a private snapshot,
//! so a failure in the last cell cannot leave the first cells modified.
use anyhow::{Result, ensure};

use super::{results::GridRange, *};
use crate::i18n::{tf, tr};

/// Spreadsheet text can contain a quoted tab, line break, doubled quote or
/// a completely empty row. Skipping an empty record would shift later edits.
fn spreadsheet(text: &str, max_rows: usize, max_columns: usize) -> Result<Vec<Vec<String>>> {
    let mut chars = text.chars().peekable();
    let mut rows = Vec::new();
    let mut row = Vec::new();
    loop {
        ensure!(
            rows.len() < max_rows,
            tr("粘贴范围超过当前页，请缩小范围或使用文件导入")
        );
        ensure!(row.len() < max_columns, tr("粘贴范围超过可见列数"));
        let mut value = String::new();
        if chars.next_if_eq(&'"').is_some() {
            loop {
                let c = chars.next().context(tr("引号未闭合，请检查粘贴的表格"))?;
                if c == '"' && chars.next_if_eq(&'"').is_none() {
                    break;
                }
                value.push(c);
            }
            ensure!(
                matches!(chars.peek(), None | Some('\t' | '\r' | '\n')),
                tr("引号后存在多余内容")
            );
        } else {
            while let Some(c) = chars.next_if(|c| !matches!(c, '\t' | '\r' | '\n')) {
                value.push(c);
            }
        }
        row.push(value);
        match chars.next() {
            Some('\t') => continue,
            Some('\r') => {
                chars.next_if_eq(&'\n');
            }
            _ => {}
        }
        ensure!(
            rows.first()
                .is_none_or(|first: &Vec<String>| first.len() == row.len()),
            tr("粘贴数据的列数不一致")
        );
        rows.push(std::mem::take(&mut row));
        if chars.peek().is_none() {
            return Ok(rows);
        }
    }
}

struct GridPage<'a> {
    result: &'a QueryResultSet,
    schema: &'a TableSchema,
    kind: &'a DatabaseKind,
    order: &'a [usize],
    offset: usize,
}

struct Pasted {
    drafts: GridDraftSnapshot,
    range: GridRange,
    first: GridRowSelection,
    count: usize,
}

fn stage(
    text: &str,
    selection: &GridRange,
    page: &GridPage<'_>,
    mut drafts: GridDraftSnapshot,
) -> Result<Pasted> {
    let start = selection
        .first
        .checked_sub(page.offset)
        .context(tr("请在当前页选择起始单元格"))?;
    let remaining = (page.result.rows.len() + drafts.inserts.len()).saturating_sub(start);
    let left = page
        .order
        .iter()
        .position(|&i| Some(&i) == selection.columns.first())
        .context(tr("选区已隐藏，请重新选择"))?;
    let matrix = spreadsheet(text, remaining, page.order.len() - left)?;
    let scalar = matrix.len() == 1 && matrix[0].len() == 1;
    let selected_rows = selection.last.saturating_sub(selection.first) + 1;
    let selected_cols = selection.columns.len();
    let (height, width) = if scalar {
        (selected_rows, selected_cols)
    } else {
        (matrix.len(), matrix[0].len())
    };
    ensure!(height <= remaining, tr("选区超过当前页"));
    ensure!(
        selected_rows * selected_cols == 1 || (height, width) == (selected_rows, selected_cols),
        tr("粘贴数据大小与选区不符，请只选左上角或选择同样大小的区域")
    );
    let target = page
        .order
        .get(left..left + width)
        .context(tr("选区包含隐藏列，请重新选择"))?;
    ensure!(
        selected_cols == 1 || target == selection.columns,
        tr("列布局已变化，请重新选择")
    );
    let names = Arc::new(
        page.result
            .columns
            .iter()
            .map(|c| c.name.clone())
            .collect::<Vec<_>>(),
    );
    let fields = target
        .iter()
        .map(|&i| {
            let name = names.get(i).context(tr("无效的列位置"))?;
            page.schema
                .columns
                .iter()
                .find(|f| &f.name == name)
                .with_context(|| {
                    tf!(
                        "缺少字段 {name}，请刷新表结构",
                        "Column {name} is missing. Refresh the table structure"
                    )
                })
        })
        .collect::<Result<Vec<_>>>()?;
    let mut count = 0;
    let mut first = None;
    for y in 0..height {
        let row = selection.first + y;
        ensure!(
            !drafts.deletions.contains_key(&row),
            tf!(
                "第 {} 行已标记删除",
                "Row {} is marked for deletion",
                row + 1
            )
        );
        let local = start + y;
        let insert_index = local.checked_sub(page.result.rows.len());
        let mut values = if let Some(index) = insert_index {
            (*drafts.inserts[index].values).clone()
        } else if let Some(edit) = drafts.edits.get(&row) {
            (*edit.updated).clone()
        } else {
            page.result.rows[local].clone()
        };
        let mut changed = false;
        for (x, (&col, field)) in target.iter().zip(&fields).enumerate() {
            let input = if scalar { &matrix[0][0] } else { &matrix[y][x] };
            let previous = values
                .get(col)
                .context(tr("字段数量已变化，请刷新后重试"))?;
            let next = parse_grid_input(input, previous, page.kind, Some(field))
                .with_context(|| tf!("第 {} 行 · {}", "Row {} · {}", row + 1, field.name))?;
            ensure!(
                field.nullable || !matches!(next, DbValue::Null),
                tf!(
                    "第 {} 行 · {} 不能为空",
                    "Row {} · {} cannot be null",
                    row + 1,
                    field.name
                )
            );
            let implicit = insert_index.is_some_and(|i| !drafts.inserts[i].explicit_values[col]);
            if next == *previous && !implicit {
                continue;
            }
            values[col] = next;
            if let Some(i) = insert_index {
                drafts.inserts[i].explicit_values[col] = true;
            }
            changed = true;
            count += 1;
        }
        let updated = Arc::new(values);
        if y == 0 {
            first = Some(GridRowSelection::Owned(updated.clone()));
        }
        if !changed {
            continue;
        }
        if let Some(i) = insert_index {
            drafts.inserts[i].values = updated;
        } else {
            let original = GridRowSelection::Query {
                rows: page.result.rows.clone(),
                index: local,
            };
            if updated.as_ref() == original.values() {
                drafts.edits.remove(&row);
            } else {
                // Reuse row-key and generated-column validation from commit preview.
                import::build_update_row_statement(
                    page.kind,
                    &page.schema.name,
                    &names,
                    original.values(),
                    &updated,
                    page.schema,
                )?;
                drafts.edits.insert(
                    row,
                    StagedRowEdit {
                        columns: names.clone(),
                        original,
                        updated,
                    },
                );
            }
        }
    }
    Ok(Pasted {
        drafts,
        count,
        first: first.context(tr("没有可粘贴的数据"))?,
        range: GridRange {
            first: selection.first,
            last: selection.first + height - 1,
            columns: target.to_vec(),
        },
    })
}

impl Workspace {
    pub(super) fn paste_grid(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.grid_query
            || self.grid_is_read_only()
            || self.has_overlay()
            || self.editing_cell.is_some()
        {
            return;
        }
        let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) else {
            *self.notice.lock() = tr("剪贴板中没有文本").into();
            cx.notify();
            return;
        };
        self.paste_grid_text(&text, w, cx);
    }
    pub(super) fn paste_grid_text(&mut self, text: &str, w: &mut Window, cx: &mut Context<Self>) {
        match self.prepare_paste(text) {
            Ok((pasted, order, columns)) if pasted.count > 0 => {
                let prior = self.grid_snapshot();
                self.query_tabs[self.active_tab_index]
                    .edit_history
                    .record(prior);
                self.staged_row_edits = pasted.drafts.edits;
                self.staged_row_inserts = pasted.drafts.inserts;
                self.staged_row_deletions = pasted.drafts.deletions;
                self.grid_sql_preview = None;
                self.pick_cell(
                    &GridPick {
                        row: pasted.range.first,
                        col: pasted.range.columns[0],
                        values: pasted.first,
                        columns: Arc::new(columns),
                        order: Arc::new(order),
                    },
                    false,
                    cx,
                );
                self.selected_grid_range = Some(pasted.range);
                self.focus_grid(w, cx);
                *self.notice.lock() = tf!(
                    "已粘贴 {} 个单元格 · 尚未提交",
                    "Cells pasted: {} · not committed yet",
                    pasted.count
                );
            }
            Ok(_) => *self.notice.lock() = tr("内容未改变").into(),
            Err(error) => {
                *self.notice.lock() = tf!(
                    "未粘贴 · {error}",
                    "Not pasted · {error}",
                    error = error_text(&error)
                )
            }
        }
        cx.notify();
    }
    fn prepare_paste(&self, text: &str) -> Result<(Pasted, Vec<usize>, Vec<String>)> {
        ensure!(
            self.grid_query && !self.grid_is_read_only(),
            tr("请打开可写数据表")
        );
        ensure!(
            !self.has_overlay()
                && self.editing_cell.is_none()
                && !self.is_importing
                && !self.session.is_running
                && self.session.export_cancel.is_none(),
            tr("请先完成当前操作")
        );
        let range = self
            .selected_grid_range
            .as_ref()
            .context(tr("请先选择粘贴位置"))?;
        let schema = self.schema.lock();
        let schema = schema.as_ref().context(tr("请先加载表结构"))?;
        let results = self.results.lock();
        let result = results
            .get(self.selected_result)
            .context(tr("请先加载表数据"))?;
        let order =
            results::column_order(&result.columns, &self.hidden_columns, &self.frozen_columns);
        let page = GridPage {
            result,
            schema,
            kind: &self
                .session
                .active
                .as_ref()
                .context(tr("请先连接数据库"))?
                .config
                .kind,
            order: &order,
            offset: self.page_offset as usize,
        };
        let paste = stage(text, range, &page, self.grid_snapshot())?;
        let names = result.columns.iter().map(|c| c.name.clone()).collect();
        Ok((paste, order, names))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Arc, DatabaseKind, DbValue, GridDraftSnapshot, GridPage, GridRange, QueryResultSet,
        TableSchema, spreadsheet, stage,
    };
    use crate::db::{Column, schema::TableColumn};
    #[test]
    fn spreadsheet_preserves_blank_rows_embedded_newlines_and_trailing_empty_cells() {
        assert_eq!(
            spreadsheet("first\r\n\r\nlast\r\n", 3, 1).unwrap(),
            [["first"], [""], ["last"]]
        );
        assert_eq!(
            spreadsheet("\"a\tb\"\t\"n\"\"m\"\r\n\"z\nw\"\t", 2, 2).unwrap(),
            [["a\tb", "n\"m"], ["z\nw", ""]]
        );
        assert!(spreadsheet("1\t2\n3", 2, 2).is_err());
        assert!(spreadsheet("\"a\nb", 2, 2).is_err());
        assert!(spreadsheet("1\t2\n3\t4", 1, 2).is_err());
    }
    #[test]
    fn paste_uses_visible_order_page_offset_and_validates_every_cell() {
        let names = ["id", "price", "label"];
        let result = QueryResultSet {
            columns: names.map(|name| Column { name: name.into() }).to_vec(),
            rows: Arc::new(vec![
                vec![DbValue::Int(1), DbValue::Int(10), DbValue::Null],
                vec![
                    DbValue::Int(2),
                    DbValue::Int(20),
                    DbValue::Text("old".into()),
                ],
            ]),
            affected_rows: 0,
        };
        let table = TableSchema {
            name: "items".into(),
            ddl: String::new(),
            indexes: vec![],
            foreign_keys: vec![],
            columns: names
                .map(|name| TableColumn {
                    name: name.into(),
                    data_type: if name == "label" { "text" } else { "integer" }.into(),
                    primary_key: name == "id",
                    nullable: name == "label",
                    extra: String::new(),
                    default_value: None,
                    comment: None,
                })
                .to_vec(),
        };
        let page = GridPage {
            result: &result,
            schema: &table,
            kind: &DatabaseKind::Sqlite,
            order: &[2, 1],
            offset: 200,
        };
        let begin = GridRange {
            first: 200,
            last: 200,
            columns: vec![2],
        };
        let paste = |s: &str| stage(s, &begin, &page, GridDraftSnapshot::default());
        let staged = paste("new\t35\r\nNULL\t45").unwrap();
        assert_eq!(staged.count, 4);
        assert_eq!(
            staged.drafts.edits[&200].updated[2],
            DbValue::Text("new".into())
        );
        assert_eq!(staged.drafts.edits[&201].updated[1], DbValue::Int(45));
        assert_eq!(staged.drafts.edits[&201].updated[2], DbValue::Null);
        assert!(paste("new\t20\nok\tbad").is_err());
        assert!(paste("a\t3\tb").is_err());
        assert!(paste("a\nb\nc").is_err());
        assert_eq!(result.rows[0][1], DbValue::Int(10));
        let fill = GridRange {
            first: 200,
            last: 201,
            columns: vec![2],
        };
        assert_eq!(
            stage("X", &fill, &page, Default::default()).unwrap().count,
            2
        );
        assert!(stage("X\tY", &fill, &page, Default::default()).is_err());
    }
}
