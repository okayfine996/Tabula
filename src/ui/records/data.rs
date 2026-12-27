use std::{borrow::Cow, mem::take, ops::Range};

use anyhow::{Result, ensure};
use regex::{Regex, RegexBuilder};

use super::*;
use crate::{
    db::schema::{ForeignKeySchema, TableColumn},
    i18n::{tf, tr},
};

pub(super) type Changes = BTreeMap<(usize, usize), String>;

pub(super) struct Page {
    pub set: QueryResultSet,
    pub schema: Option<TableSchema>,
    pub names: Arc<Vec<String>>,
    pub order: Arc<Vec<usize>>,
    pub offset: usize,
    pub drafts: GridDraftSnapshot,
    pub writable: bool,
    pub kind: DatabaseKind,
}

impl Page {
    pub fn clone_meta(&self, drafts: GridDraftSnapshot) -> Self {
        Self {
            set: self.set.clone(),
            schema: self.schema.clone(),
            names: self.names.clone(),
            order: self.order.clone(),
            offset: self.offset,
            drafts,
            writable: self.writable,
            kind: self.kind.clone(),
        }
    }
    pub fn len(&self) -> usize {
        self.set.rows.len() + self.drafts.inserts.len()
    }
    pub fn field(&self, col: usize) -> Option<&TableColumn> {
        self.schema
            .as_ref()?
            .columns
            .iter()
            .find(|c| self.names[col] == c.name)
    }
    pub fn fk(&self, col: usize) -> Option<&ForeignKeySchema> {
        let keys = &self.schema.as_ref()?.foreign_keys;
        let fk = keys.iter().find(|fk| fk.column == self.names[col])?;
        // Composite references must be changed together, never one component
        // at a time through a single-field picker.
        (keys.iter().filter(|k| k.name == fk.name).count() == 1).then_some(fk)
    }
    pub fn writable(&self, row: usize, col: usize) -> bool {
        self.writable
            && !self.drafts.deletions.contains_key(&(row + self.offset))
            && self
                .field(col)
                .is_some_and(|f| !import::is_non_importable_column(&self.kind, f))
    }
    pub fn values(&self, row: usize) -> &[DbValue] {
        if let Some(i) = row.checked_sub(self.set.rows.len()) {
            &self.drafts.inserts[i].values
        } else if let Some(edit) = self.drafts.edits.get(&(self.offset + row)) {
            &edit.updated
        } else {
            &self.set.rows[row]
        }
    }
    pub fn implicit(&self, row: usize, col: usize) -> bool {
        row.checked_sub(self.set.rows.len())
            .and_then(|i| self.drafts.inserts.get(i))
            .is_some_and(|insert| {
                !insert.explicit_values[col]
                    && self.field(col).is_some_and(|c| {
                        c.default_value.is_some()
                            || self
                                .schema
                                .as_ref()
                                .is_some_and(|schema| edits::automatic_value(&self.kind, schema, c))
                    })
            })
    }
    /// Whether an added record still needs a value here.
    pub fn missing(&self, row: usize, col: usize) -> bool {
        row.checked_sub(self.set.rows.len())
            .and_then(|i| self.drafts.inserts.get(i))
            .is_some_and(|insert| !insert.explicit_values[col])
            && self
                .schema
                .as_ref()
                .zip(self.field(col))
                .is_some_and(|(schema, field)| edits::needs_value(&self.kind, schema, field))
    }
    pub fn deleted(&self, row: usize) -> bool {
        self.drafts.deletions.contains_key(&(self.offset + row))
    }
    /// The cell of the table that holds this value.
    pub fn pick(&self, row: usize, col: usize) -> GridPick {
        let global = self.offset + row;
        let values = if let Some(insert) = row
            .checked_sub(self.set.rows.len())
            .and_then(|i| self.drafts.inserts.get(i))
        {
            GridRowSelection::Owned(insert.values.clone())
        } else if let Some(edit) = self.drafts.edits.get(&global) {
            GridRowSelection::Owned(edit.updated.clone())
        } else {
            GridRowSelection::Query {
                rows: self.set.rows.clone(),
                index: row,
            }
        };
        GridPick {
            order: self.order.clone(),
            columns: self.names.clone(),
            values,
            row: global,
            col,
        }
    }
    pub fn text(&self, row: usize, col: usize) -> String {
        if self.missing(row, col) {
            // A null would be refused.
            String::new()
        } else if self.implicit(row, col) {
            "DEFAULT".into()
        } else {
            grid_edit_text(&self.values(row)[col])
        }
    }
    pub fn stage(&self, changes: &Changes) -> Result<GridDraftSnapshot> {
        let mut staged = self.drafts.clone();
        let mut changes = changes.iter().peekable();
        while let Some(&(&(row, _), _)) = changes.peek() {
            ensure!(row < self.len(), tr("记录不在当前页"));
            let mut values = self.values(row).to_vec();
            let insert = row.checked_sub(self.set.rows.len());
            let global = self.offset + row;
            while let Some((&(_, col), text)) = changes.next_if(|item| item.0.0 == row) {
                ensure!(
                    col < values.len() && self.writable(row, col),
                    tf!(
                        "第 {} 行包含不可编辑的字段",
                        "Row {} has a column that cannot be edited",
                        global + 1
                    )
                );
                let field = self.field(col).context(tr("字段不存在"))?;
                let value = parse_grid_input(text, &values[col], &self.kind, Some(field))
                    .with_context(|| tf!("第 {} 行 · {}", "Row {} · {}", global + 1, field.name))?;
                ensure!(
                    field.nullable || !matches!(value, DbValue::Null),
                    tf!(
                        "第 {} 行 · {} 不能为空",
                        "Row {} · {} cannot be null",
                        global + 1,
                        field.name
                    )
                );
                values[col] = value;
                if let Some(index) = insert {
                    staged.inserts[index].explicit_values[col] = true;
                }
            }
            let updated = Arc::new(values);
            if let Some(i) = insert {
                staged.inserts[i].values = updated;
            } else {
                let original = GridRowSelection::Query {
                    rows: self.set.rows.clone(),
                    index: row,
                };
                if updated.as_ref() == original.values() {
                    staged.edits.remove(&global);
                } else {
                    let schema = self.schema.as_ref().context(tr("没有可用的表结构"))?;
                    import::build_update_row_statement(
                        &self.kind,
                        &schema.name,
                        &self.names,
                        original.values(),
                        &updated,
                        schema,
                    )?;
                    staged.edits.insert(
                        global,
                        StagedRowEdit {
                            original,
                            updated,
                            columns: self.names.clone(),
                        },
                    );
                }
            }
        }
        Ok(staged)
    }
}

/// Drops the unsaved changes of a record. The records after an added one move up when it is
/// removed.
pub(super) fn forget_record(changes: &mut Changes, record: usize, removed: bool) {
    *changes = take(changes)
        .into_iter()
        .filter(|((row, _), _)| *row != record)
        .map(|((row, col), text)| {
            let row = if removed && row > record {
                row - 1
            } else {
                row
            };
            ((row, col), text)
        })
        .collect();
}

pub(super) struct Match {
    pub row: usize,
    pub col: usize,
    pub label: String,
    pub replaceable: bool,
}
pub(super) struct Matches {
    pub hits: Vec<Match>,
    pub truncated: bool,
    regex: Regex,
}
fn searchable(value: &DbValue) -> Option<Cow<'_, str>> {
    match value {
        DbValue::Bytes(_) => None,
        DbValue::Text(s) | DbValue::Json(s) | DbValue::DateTime(s) => Some(Cow::Borrowed(s)),
        _ => Some(Cow::Owned(value.display())),
    }
}
impl Matches {
    /// Where the text that was looked for is in a label.
    pub fn marks(&self, label: &str) -> Vec<Range<usize>> {
        let found = self.regex.find_iter(label).map(|found| found.range());
        found.filter(|range| !range.is_empty()).collect()
    }

    #[cfg(test)]
    pub fn find(
        page: &Page,
        changes: &Changes,
        needle: &str,
        column: Option<usize>,
        exact: bool,
        case: bool,
    ) -> Result<Self> {
        Self::find_with_mode(page, changes, needle, column, exact, case, false)
    }

    pub fn find_with_mode(
        page: &Page,
        changes: &Changes,
        needle: &str,
        column: Option<usize>,
        exact: bool,
        case: bool,
        use_regex: bool,
    ) -> Result<Self> {
        ensure!(!needle.is_empty(), tr("请填写查找内容"));
        let mut pattern = if use_regex {
            needle.to_owned()
        } else {
            regex::escape(needle)
        };
        if exact {
            pattern = format!(r"\A(?:{pattern})\z");
        }
        let regex = RegexBuilder::new(&pattern)
            .case_insensitive(!case)
            .size_limit(1 << 20)
            .dfa_size_limit(1 << 20)
            .build()
            .map_err(|err| {
                anyhow::anyhow!(tf!(
                    "正则表达式无效 · {err}",
                    "Invalid regular expression · {err}"
                ))
            })?;
        let mut hits = vec![];
        for row in 0..page.len() {
            let values = page.values(row);
            if page.drafts.deletions.contains_key(&(page.offset + row)) {
                continue;
            }
            for &col in page
                .order
                .iter()
                .filter(|&&i| column.is_none_or(|j| j == i))
            {
                let Some(v) = values.get(col) else { continue };
                let pending = changes.get(&(row, col));
                if page.implicit(row, col) && pending.is_none() {
                    continue;
                }
                let text = match pending {
                    Some(text) => Cow::Borrowed(text.as_str()),
                    None => {
                        let Some(text) = searchable(v) else {
                            continue;
                        };
                        text
                    }
                };
                if regex.is_match(text.as_ref()) {
                    if hits.len() == 10_000 {
                        return Ok(Self {
                            hits,
                            truncated: true,
                            regex,
                        });
                    }
                    let scalar_replaceable = matches!(
                        v,
                        DbValue::Text(_)
                            | DbValue::Int(_)
                            | DbValue::Float(_)
                            | DbValue::Json(_)
                            | DbValue::DateTime(_)
                    );
                    hits.push(Match {
                        row,
                        col,
                        label: text.chars().take(180).collect(),
                        replaceable: scalar_replaceable
                            && page.writable(row, col)
                            && pending.is_none(),
                    });
                }
            }
        }
        Ok(Self {
            hits,
            truncated: false,
            regex,
        })
    }
    pub fn replace(
        &self,
        page: &Page,
        changes: &mut Changes,
        with: &str,
        one: Option<usize>,
    ) -> Result<usize> {
        ensure!(
            !self.truncated || one.is_some(),
            tr("匹配数量较多，请缩小范围")
        );
        let mut patch = Changes::new();
        let mut total = 0usize;
        for (i, hit) in self.hits.iter().enumerate() {
            if one.is_some_and(|j| i != j) || !hit.replaceable {
                continue;
            }
            let raw_val = &page.values(hit.row)[hit.col];
            let Some(text_cow) = searchable(raw_val) else {
                continue;
            };
            let text = text_cow.as_ref();
            for _ in self.regex.find_iter(text) {
                total = total.saturating_add(with.len());
                ensure!(
                    total <= 16 * 1024 * 1024,
                    tr("新增文本超过 16 MiB，请缩小范围")
                );
            }
            let new = self.regex.replace_all(text, regex::NoExpand(with));
            if &*new != text {
                let key = (hit.row, hit.col);
                ensure!(!changes.contains_key(&key), tr("字段已修改，请重新查找"));
                let replacement = if matches!(raw_val, DbValue::Text(_)) {
                    grid_edit_text(&DbValue::Text(new.into_owned()))
                } else {
                    let field = page.field(hit.col);
                    let _ =
                        parse_grid_input(&new, raw_val, &page.kind, field).with_context(|| {
                            tf!(
                                "第 {} 行 {} 的替换值无效",
                                "The replacement for {1} in row {0} is not valid",
                                page.offset + hit.row + 1,
                                page.names[hit.col]
                            )
                        })?;
                    new.into_owned()
                };
                patch.insert(key, replacement);
            }
        }
        let count = patch.len();
        changes.extend(patch);
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use std::prelude::v1::test;

    use super::*;
    async fn page() -> Result<Page> {
        let db = crate::db::demo::open().await?;
        let schema = db.describe_table("main", "customers").await?;
        let set = db
            .execute_sql("SELECT * FROM customers ORDER BY id LIMIT 5")
            .await?
            .remove(0);
        let names = Arc::new(set.columns.iter().map(|c| c.name.clone()).collect());
        let order = Arc::new((0..set.columns.len()).collect());
        Ok(Page {
            set,
            schema: Some(schema),
            names,
            order,
            offset: 10,
            drafts: GridDraftSnapshot::default(),
            writable: true,
            kind: DatabaseKind::Sqlite,
        })
    }
    #[tokio::test]
    async fn row_edits_validate_together_and_preserve_saved_rows() -> Result<()> {
        let page = page().await?;
        let mut edits = Changes::new();
        edits.insert((0, 1), "new".into());
        edits.insert((1, 1), "NULL".into());
        assert!(page.stage(&edits).is_err());
        edits.insert((1, 1), "changed".into());
        let staged = page.stage(&edits)?;
        assert_eq!(staged.edits.len(), 2);
        assert_eq!(staged.edits[&10].updated[1].display(), "new");
        assert_ne!(page.values(1)[1].display(), "changed");
        Ok(())
    }
    #[tokio::test]
    async fn replace_uses_literal_strings_and_excludes_existing_drafts() -> Result<()> {
        let mut page = page().await?;
        let rows = Arc::make_mut(&mut page.set.rows);
        for row in rows {
            row[1] = DbValue::Text("A.+".into());
        }
        let mut edits = Changes::from([((0, 1), "A.+".into())]);
        let hits = Matches::find(&page, &edits, "a.+", Some(1), true, false)?;
        assert_eq!(hits.hits.len(), 5);
        assert_eq!(hits.marks("a.+"), vec![0..3]);
        assert_eq!(hits.replace(&page, &mut edits, "NULL", None)?, 4);
        let staged = page.stage(&edits)?;
        assert_eq!(staged.edits.len(), 4);
        assert_eq!(staged.edits[&11].updated[1], DbValue::Text("NULL".into()));
        Ok(())
    }

    #[test]
    fn test_should_keep_changes_with_their_record_when_an_added_one_goes() {
        let changes = || {
            Changes::from([
                ((4, 1), "before".into()),
                ((5, 0), "gone".into()),
                ((6, 1), "after".into()),
            ])
        };
        let mut removed = changes();
        forget_record(&mut removed, 5, true);
        let texts = [((4, 1), "before".into()), ((5, 1), "after".into())];
        assert_eq!(removed, Changes::from(texts));
        let mut marked = changes();
        forget_record(&mut marked, 5, false);
        let texts = [((4, 1), "before".into()), ((6, 1), "after".into())];
        assert_eq!(marked, Changes::from(texts));
    }

    #[tokio::test]
    async fn regex_find_and_numeric_replace_validate_inputs() -> Result<()> {
        let mut page = page().await?;
        let rows = Arc::make_mut(&mut page.set.rows);
        rows[0][0] = DbValue::Int(100);
        rows[1][0] = DbValue::Int(200);
        rows[2][0] = DbValue::Int(305);

        let mut edits = Changes::new();
        assert!(
            Matches::find_with_mode(&page, &edits, "[unclosed", Some(0), false, false, true)
                .is_err()
        );

        let hits = Matches::find_with_mode(&page, &edits, r"^\d+0$", Some(0), false, false, true)?;
        assert_eq!(hits.hits.len(), 2);
        assert_eq!(hits.replace(&page, &mut edits, "999", None)?, 2);
        assert_eq!(edits[&(0, 0)], "999");
        assert_eq!(edits[&(1, 0)], "999");
        Ok(())
    }
}
