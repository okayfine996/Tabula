//! Build, preview and execute schema changes.
use super::*;
use crate::{
    db::ddl::{NewForeignKey, TableOptions},
    engine::TableOption,
    i18n::{tf, tr},
};

pub(super) const FK_ACTIONS: [&str; 5] = [
    "NO ACTION",
    "RESTRICT",
    "CASCADE",
    "SET NULL",
    "SET DEFAULT",
];

/// Additional inputs backing the 6-tab Table Designer without bloating `Fields`.
pub(super) struct DdlDesignerForm {
    pub auto_increment: bool,
    pub col_comment: Entity<InputState>,
    pub fk_name: Entity<InputState>,
    pub fk_col: Entity<InputState>,
    pub fk_ref_table: Entity<InputState>,
    pub fk_ref_col: Entity<InputState>,
    pub fk_on_update: usize,
    pub fk_on_delete: usize,
    pub check_name: Entity<InputState>,
    pub check_expr: Entity<InputState>,
    pub table_comment: Entity<InputState>,
    pub table_engine: Entity<InputState>,
    pub table_charset: Entity<InputState>,
    pub table_collation: Entity<InputState>,
    pub suggest: Suggest,
}

/// Progress of asking the model for column comments.
#[derive(Default)]
pub(super) enum Suggest {
    #[default]
    Idle,
    /// The next click sends the table structure.
    Confirm,
    /// Dropping the guard stops the request.
    Waiting {
        _cancel: tokio_util::sync::DropGuard,
    },
}

impl DdlDesignerForm {
    pub(super) fn new(w: &mut Window, cx: &mut App) -> Self {
        let mk = |hint: &'static str, w: &mut Window, cx: &mut App| {
            cx.new(|cx| InputState::new(w, cx).placeholder(hint))
        };
        Self {
            auto_increment: false,
            col_comment: mk(tr("字段注释（可选）"), w, cx),
            fk_name: mk("fk_orders_customer", w, cx),
            fk_col: mk("customer_id", w, cx),
            fk_ref_table: mk("customers", w, cx),
            fk_ref_col: mk("id", w, cx),
            fk_on_update: 0,
            fk_on_delete: 0,
            check_name: mk("chk_amount", w, cx),
            check_expr: mk("amount >= 0", w, cx),
            table_comment: mk(tr("表注释（可选）"), w, cx),
            table_engine: mk("", w, cx),
            table_charset: mk("", w, cx),
            table_collation: mk("", w, cx),
            suggest: Suggest::Idle,
        }
    }

    /// The fields that say what to add to the draft.
    pub(super) fn entries(&self) -> [&Entity<InputState>; 6] {
        [
            &self.fk_name,
            &self.fk_col,
            &self.fk_ref_table,
            &self.fk_ref_col,
            &self.check_name,
            &self.check_expr,
        ]
    }

    pub(super) fn reset(&mut self, w: &mut Window, cx: &mut Context<Workspace>) {
        self.auto_increment = false;
        self.suggest = Suggest::Idle;
        self.fk_on_update = 0;
        self.fk_on_delete = 0;
        for field in [
            &self.col_comment,
            &self.fk_name,
            &self.fk_col,
            &self.fk_ref_table,
            &self.fk_ref_col,
            &self.check_name,
            &self.check_expr,
            &self.table_comment,
            &self.table_engine,
            &self.table_charset,
            &self.table_collation,
        ] {
            field.update(cx, |i, cx| i.set_value(String::new(), w, cx));
        }
    }

    /// Shows the examples of the connected database in the fields of the table options.
    fn suggest_options(
        &self,
        options: &[TableOption],
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        for option in options {
            let (field, example) = match option {
                TableOption::Comment => continue,
                TableOption::Engine(example) => (&self.table_engine, *example),
                TableOption::Charset(example) => (&self.table_charset, *example),
                TableOption::Collation(example) => (&self.table_collation, *example),
            };
            field.update(cx, |input, cx| input.set_placeholder(example, w, cx));
        }
    }

    pub(super) fn options(&self, cx: &App) -> TableOptions {
        let opt = |f: &Entity<InputState>| {
            let s = f.read(cx).value().trim().to_owned();
            (!s.is_empty()).then_some(s)
        };
        TableOptions {
            comment: opt(&self.table_comment),
            engine: opt(&self.table_engine),
            charset: opt(&self.table_charset),
            collation: opt(&self.table_collation),
        }
    }
}

/// Generate a safe SQL draft to duplicate a table (structure only or with data).
pub(super) fn duplicate_table_sql(
    kind: &DatabaseKind,
    namespace: &str,
    source: &str,
    target: &str,
    with_data: bool,
) -> anyhow::Result<String> {
    anyhow::ensure!(
        !source.trim().is_empty() && !target.trim().is_empty(),
        tr("请提供源表名和目标表名")
    );
    let src = crate::studio::object_name(kind, namespace, source);
    let dst = crate::studio::object_name(kind, namespace, target);
    let design = kind.design()?;
    let sql = design.duplicate(&src, &dst, with_data);
    Ok(if design.copies_keys() {
        sql
    } else {
        format!(
            "-- {}\n{sql}",
            tr("副本只有字段和数据类型，不含主键、索引和默认值。")
        )
    })
}

/// What the footer of the table designer says while there is nothing else to report.
pub(super) fn draft_hint() -> &'static str {
    tr("修改仅保存在草稿中，预览 SQL 后可执行。")
}

/// Empties the fields and goes back to the first one, ready for the next entry.
pub(super) fn clear_fields(fields: &[Entity<InputState>], w: &mut Window, cx: &mut App) {
    for field in fields {
        field.update(cx, |field, cx| field.set_value("", w, cx));
    }
    if let Some(first) = fields.first() {
        let focus = first.read(cx).focus_handle(cx);
        w.focus(&focus, cx);
    }
}

impl Workspace {
    pub(super) fn execute_table_action(&mut self, drop_table: bool, cx: &mut Context<Self>) {
        let Some(table) = self.selected_table.lock().clone() else {
            return;
        };
        if self.selected_table_is_view {
            return;
        }
        self.confirm_table_action(table, drop_table, cx);
    }

    pub(super) fn confirm_table_action(
        &mut self,
        table: String,
        drop_table: bool,
        cx: &mut Context<Self>,
    ) {
        if self.editor_transaction().is_open() {
            self.warn_about_transaction(cx);
            return;
        }
        if self.has_grid_drafts()
            || self.editing_cell.is_some()
            || self.session.is_running
            || self.is_importing
            || self.session.export_cancel.is_some()
        {
            *self.notice.lock() = tr("请先完成当前操作，或处理暂存的修改").into();
            cx.notify();
            return;
        }
        let Some(active) = self.session.active.as_ref() else {
            return;
        };
        if active.config.read_only {
            *self.notice.lock() = tr("当前连接为只读，无法写入").into();
            cx.notify();
            return;
        }
        let Some(design) = active.config.kind.engine().design() else {
            *self.notice.lock() = tr("该数据源不支持删除或清空表").into();
            cx.notify();
            return;
        };
        let table_identifier = crate::db::table_identifier(&active.config.kind, &table);
        let sql = if drop_table {
            format!("DROP TABLE {table_identifier};")
        } else {
            format!("{} {table_identifier};", design.rules().clear_table)
        };
        // Object-menu destructive commands always need a dedicated confirmation.
        self.pending_sql = Some((
            sql,
            QueryIntent::Table {
                name: table,
                change: if drop_table {
                    TableChange::Drop
                } else {
                    TableChange::Truncate
                },
            },
        ));
        self.pending_restore_path = None;
        self.danger_pending = true;
        cx.notify();
    }

    pub(super) fn open_ddl_designer(
        &mut self,
        new_table: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editor_transaction().is_open() {
            self.warn_about_transaction(cx);
            return;
        }
        if self.has_grid_drafts()
            || self.editing_cell.is_some()
            || self.session.is_running
            || self.is_importing
            || self
                .session
                .active
                .as_ref()
                .is_none_or(|a| a.config.read_only)
        {
            *self.notice.lock() = tr("请连接可写数据库并先处理当前修改").into();
            cx.notify();
            return;
        }
        self.ddl_section = 0;
        self.overlay_feedback = None;
        self.ddl_flags = [false; 3];
        self.ddl_field_edit = None;
        self.ddl_index_columns.clear();
        self.ddl_index_unique = false;
        self.ddl_form.reset(window, cx);
        self.fields.ddl_type.update(cx, |i, cx| {
            let design = self
                .session
                .active
                .as_ref()
                .and_then(|a| a.config.kind.engine().design());
            let ty = design.map_or("TEXT", |design| design.rules().text_type);
            i.set_value(ty, window, cx)
        });
        self.fields
            .ddl_default
            .update(cx, |i, cx| i.set_value("", window, cx));
        *self.notice.lock() = draft_hint().into();
        self.ddl_new_table = new_table;
        self.ddl_form
            .suggest_options(self.table_options(), window, cx);
        self.ddl_draft_open = true;
        self.ddl_draft = TableDraft::default();
        {
            let table_input = &self.fields.ddl_table;
            let table = if new_table {
                String::new()
            } else {
                self.selected_table.lock().clone().unwrap_or_default()
            };
            table_input.update(cx, |input, cx| input.set_value(table, window, cx));
        }
        {
            let column_input = &self.fields.ddl_column;
            column_input.update(cx, |input, cx| input.set_value(String::new(), window, cx));
        }
        {
            let index_input = &self.fields.ddl_index;
            index_input.update(cx, |input, cx| input.set_value(String::new(), window, cx));
        }
        let input = if new_table {
            &self.fields.ddl_table
        } else {
            &self.fields.ddl_column
        };
        window.focus(input.read(cx).presentation().focus_handle(), cx);
        cx.notify();
        if !new_table && self.schema.lock().is_none() {
            self.load_structure(cx);
        }
    }

    pub(super) fn apply_ddl_draft(&mut self, cx: &mut Context<Self>) {
        if self.session.is_running || self.is_importing || self.session.export_cancel.is_some() {
            *self.notice.lock() = tr("请等待当前操作完成").into();
            cx.notify();
            return;
        }
        let sql = match self.ddl_preview(cx) {
            Ok(sql) => sql,
            Err(error) => {
                *self.notice.lock() = error.to_string();
                cx.notify();
                return;
            }
        };
        self.ddl_draft_open = false;
        self.ddl_form.suggest = Suggest::Idle;
        self.overlay_feedback = None;
        let name = self.fields.ddl_table.read(cx).value();
        let name = if self.ddl_new_table {
            name.trim().to_owned()
        } else {
            name.to_string()
        };
        let change = if self.ddl_new_table {
            TableChange::Create
        } else {
            TableChange::Alter
        };
        self.run_query(cx, sql, QueryIntent::Table { name, change }, false);
    }
}

impl Workspace {
    fn design_schema(&self, cx: &App) -> anyhow::Result<Option<TableSchema>> {
        if self.ddl_new_table {
            return Ok(None);
        }
        let table = self.fields.ddl_table.read(cx).value();
        let schema = self
            .schema
            .lock()
            .as_ref()
            .filter(|s| s.name == table.as_str())
            .cloned()
            .context(tr("尚未加载目标表的结构，请先刷新"))?;
        Ok(Some(schema))
    }

    pub(super) fn ddl_preview(&self, cx: &App) -> anyhow::Result<String> {
        let conn = &self
            .session
            .active
            .as_ref()
            .context(tr("请先连接数据库"))?
            .config;
        let table = self.fields.ddl_table.read(cx).value();
        let schema = self.design_schema(cx)?;
        self.ddl_draft.sql(
            &conn.kind,
            conn.schema.as_deref(),
            if self.ddl_new_table {
                table.trim()
            } else {
                table.as_str()
            },
            schema.as_ref(),
        )
    }

    pub(super) fn stage_field(&mut self, cx: &App) -> anyhow::Result<String> {
        let schema = self.design_schema(cx)?;
        let kind = &self
            .session
            .active
            .as_ref()
            .context(tr("请先连接数据库"))?
            .config
            .kind;
        let name = self.fields.ddl_column.read(cx).value().trim().to_owned();
        if let Some((source, action)) = &self.ddl_field_edit {
            self.ddl_draft.stage_change(
                kind,
                schema.as_ref().context(tr("请选择已有表"))?,
                source,
                *action,
                &name,
            )?;
            Ok(tf!(
                "已暂存字段 {source} 的变更",
                "Change to column {source} staged"
            ))
        } else {
            let ty = self.fields.ddl_type.read(cx).value();
            let default = self.fields.ddl_default.read(cx).value();
            let comment = self.ddl_form.col_comment.read(cx).value().trim().to_owned();
            let [not_null, primary, unique] = self.ddl_flags;
            let auto_increment = self.ddl_form.auto_increment;
            self.ddl_draft.add_column(
                kind,
                schema.as_ref(),
                NewColumn {
                    name: &name,
                    data_type: ty.trim(),
                    default: default.trim(),
                    not_null,
                    primary,
                    unique,
                    auto_increment,
                    comment: &comment,
                },
            )?;
            self.ddl_form.auto_increment = false;
            Ok(tf!(
                "已在草稿中添加字段 {name}",
                "Column {name} added to the draft"
            ))
        }
    }

    pub(super) fn add_ddl_index(&mut self, cx: &App) -> anyhow::Result<()> {
        let schema = self.design_schema(cx)?;
        let input = self.fields.ddl_index.read(cx).value();
        self.ddl_draft.add_index(
            schema.as_ref(),
            input.trim(),
            &self.ddl_index_columns,
            self.ddl_index_unique,
        )?;
        self.ddl_index_unique = false;
        self.ddl_index_columns.clear();
        self.overlay_feedback = None;
        Ok(())
    }

    pub(super) fn add_ddl_foreign_key(&mut self, cx: &App) -> anyhow::Result<()> {
        let schema = self.design_schema(cx)?;
        let split_cols = |f: &Entity<InputState>| {
            f.read(cx)
                .value()
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let fk = NewForeignKey {
            name: self.ddl_form.fk_name.read(cx).value().trim().to_owned(),
            columns: split_cols(&self.ddl_form.fk_col),
            referenced_table: self
                .ddl_form
                .fk_ref_table
                .read(cx)
                .value()
                .trim()
                .to_owned(),
            referenced_columns: split_cols(&self.ddl_form.fk_ref_col),
            on_update: FK_ACTIONS[self.ddl_form.fk_on_update % FK_ACTIONS.len()].to_owned(),
            on_delete: FK_ACTIONS[self.ddl_form.fk_on_delete % FK_ACTIONS.len()].to_owned(),
        };
        self.ddl_draft.add_foreign_key(schema.as_ref(), fk)?;
        self.overlay_feedback = None;
        Ok(())
    }

    pub(super) fn add_ddl_check(&mut self, cx: &App) -> anyhow::Result<()> {
        let name = self.ddl_form.check_name.read(cx).value();
        let expr = self.ddl_form.check_expr.read(cx).value();
        self.ddl_draft.add_check(&name, &expr)?;
        self.overlay_feedback = None;
        Ok(())
    }

    pub(super) fn sync_ddl_options(&mut self, cx: &App) {
        self.ddl_draft.options = self.ddl_form.options(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::duplicate_table_sql;
    use crate::{config::connection::DatabaseKind, i18n::tr};

    #[test]
    fn test_should_generate_dialect_duplicate_sql() -> anyhow::Result<()> {
        assert_eq!(
            duplicate_table_sql(&DatabaseKind::Mysql, "shop", "orders", "orders_copy", false)?,
            "CREATE TABLE `shop`.`orders_copy` LIKE `shop`.`orders`;"
        );
        assert!(
            duplicate_table_sql(
                &DatabaseKind::MariaDb,
                "shop",
                "orders",
                "orders_copy",
                true
            )?
            .contains("INSERT INTO `shop`.`orders_copy` SELECT * FROM `shop`.`orders`;")
        );
        assert_eq!(
            duplicate_table_sql(&DatabaseKind::Sqlite, "main", "orders", "orders_bak", false)?,
            format!(
                "-- {}\nCREATE TABLE main.\"orders_bak\" AS SELECT * FROM main.\"orders\" WHERE 1 \
                 = 0;",
                tr("副本只有字段和数据类型，不含主键、索引和默认值。")
            )
        );
        assert_eq!(
            duplicate_table_sql(&DatabaseKind::Postgres, "public", "a", "b", false)?,
            "CREATE TABLE \"public\".\"b\" (LIKE \"public\".\"a\" INCLUDING ALL);"
        );
        Ok(())
    }
}
