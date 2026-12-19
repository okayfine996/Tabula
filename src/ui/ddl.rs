//! Build, preview and execute schema changes.
use super::*;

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
            || self.is_running
            || self.is_importing
            || self.export_cancel.is_some()
        {
            *self.notice.lock() = "请先完成当前操作，或处理暂存的修改".into();
            cx.notify();
            return;
        }
        let Some(active) = self.active.as_ref() else {
            return;
        };
        if active.config.read_only {
            *self.notice.lock() = "当前连接为只读，无法写入".into();
            cx.notify();
            return;
        }
        if !matches!(
            active.config.kind,
            DatabaseKind::Sqlite
                | DatabaseKind::Postgres
                | DatabaseKind::Mysql
                | DatabaseKind::Clickhouse
                | DatabaseKind::SqlServer
        ) {
            *self.notice.lock() = "该数据源不支持删除或清空表".into();
            cx.notify();
            return;
        }
        let table_identifier = crate::db::table_identifier(&active.config.kind, &table);
        let sql = if drop_table {
            format!("DROP TABLE {table_identifier};")
        } else if active.config.kind == DatabaseKind::Sqlite {
            format!("DELETE FROM {table_identifier};")
        } else {
            format!("TRUNCATE TABLE {table_identifier};")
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
            || self.is_running
            || self.is_importing
            || self.active.as_ref().is_none_or(|a| a.config.read_only)
        {
            *self.notice.lock() = "请连接可写数据库并先处理当前修改".into();
            cx.notify();
            return;
        }
        self.ddl_section = 0;
        self.overlay_feedback = None;
        self.ddl_flags = [false; 3];
        self.ddl_field_edit = None;
        self.ddl_index_columns.clear();
        self.ddl_index_unique = false;
        self.fields.ddl_type.update(cx, |i, cx| {
            let ty = match self.active.as_ref().map(|a| &a.config.kind) {
                Some(DatabaseKind::Clickhouse) => "String",
                Some(DatabaseKind::SqlServer) => "NVARCHAR(255)",
                _ => "TEXT",
            };
            i.set_value(ty, window, cx)
        });
        self.fields
            .ddl_default
            .update(cx, |i, cx| i.set_value("", window, cx));
        *self.notice.lock() = "修改仅保存在草稿中，预览 SQL 后可执行。".into();
        self.ddl_new_table = new_table;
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
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock() = "请等待当前操作完成".into();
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
            .context("尚未加载目标表的结构，请先刷新")?;
        Ok(Some(schema))
    }

    pub(super) fn ddl_preview(&self, cx: &App) -> anyhow::Result<String> {
        let conn = &self.active.as_ref().context("请先连接数据库")?.config;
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
        let kind = &self.active.as_ref().context("请先连接数据库")?.config.kind;
        let name = self.fields.ddl_column.read(cx).value().trim().to_owned();
        if let Some((source, action)) = &self.ddl_field_edit {
            self.ddl_draft.stage_change(
                kind,
                schema.as_ref().context("请选择已有表")?,
                source,
                *action,
                &name,
            )?;
            Ok(format!("已暂存字段 {source} 的变更"))
        } else {
            let ty = self.fields.ddl_type.read(cx).value();
            let default = self.fields.ddl_default.read(cx).value();
            let [not_null, primary, unique] = self.ddl_flags;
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
                },
            )?;
            Ok(format!("已添加字段 {name}"))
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
}
