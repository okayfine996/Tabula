//! Execute, cancel, explain and record SQL queries.
use super::*;
use crate::state::QueryOutcome;

impl Workspace {
    pub(super) fn run_query(
        &mut self,
        cx: &mut Context<Self>,
        sql: String,
        intent: QueryIntent,
        confirmed: bool,
    ) {
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock() = "请等待当前操作完成".into();
            cx.notify();
            return;
        }
        if confirmed && !self.danger_pending {
            *self.notice.lock() = "没有待确认的操作".into();
            cx.notify();
            return;
        }
        let Some(active) = self.active.clone() else {
            *self.notice.lock() = "请先连接数据库".into();
            cx.notify();
            return;
        };
        let ddl_commit = intent.is_designer_action();
        let started_with_transaction = self.editor_transaction().is_open();
        let transaction = match intent {
            QueryIntent::Transaction(action) => Some(action),
            _ => None,
        };
        let editor_query = matches!(intent, QueryIntent::Editor | QueryIntent::Explain(_));
        if matches!(intent, QueryIntent::Table { .. }) && self.editor_transaction().is_open() {
            self.warn_about_transaction(cx);
            return;
        }
        let query_tab = if editor_query {
            let Some(tab) = self
                .query_tabs
                .get(self.active_tab_index)
                .filter(|t| t.is_sql())
            else {
                return;
            };
            Some((
                tab.state.entity_id(),
                tab.results.clone(),
                tab.output.clone(),
                tab.execution_plan.clone(),
            ))
        } else {
            None
        };
        let redis_commands = if active.config.kind == DatabaseKind::Redis {
            match crate::db::redis::parse_commands(&sql) {
                Ok(commands) => Some(commands),
                Err(error) => {
                    *self.notice.lock() = format!("无效的 Redis 命令 · {error}");
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };
        let mongo_commands = if active.config.kind == DatabaseKind::MongoDb {
            match crate::db::mongodb::parse_commands(&sql) {
                Ok(commands) => Some(commands),
                Err(error) => {
                    *self.notice.lock() = format!("无效的 MongoDB 命令 · {error}");
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };
        let statements = if let Some(commands) = &redis_commands {
            commands.iter().map(|parts| parts.join(" ")).collect()
        } else if let Some(commands) = &mongo_commands {
            commands
                .iter()
                .map(|command| serde_json::to_string(command).unwrap_or_default())
                .collect()
        } else {
            crate::db::sql_splitter::split_sql_with_kind(&sql, Some(active.dialect()))
        };
        let has_write = if let Some(commands) = &redis_commands {
            commands
                .iter()
                .any(|parts| crate::db::redis::is_write_command(parts))
        } else if let Some(commands) = &mongo_commands {
            commands.iter().any(crate::db::mongodb::is_write_command)
        } else {
            statements.iter().any(|statement| {
                crate::db::sql_splitter::is_write_statement_with_kind(
                    statement,
                    Some(active.dialect()),
                )
            })
        };
        let staged = self.has_grid_drafts() || self.editing_cell.is_some();
        let begins_transaction = staged
            && statements.iter().any(|statement| {
                matches!(
                    crate::db::sql_splitter::top_level_words(statement)
                        .first()
                        .map(String::as_str),
                    Some("BEGIN" | "START" | "SAVEPOINT")
                )
            });
        if staged && (has_write || begins_transaction) {
            *self.notice.lock() = "请先提交或放弃表格修改".into();
            cx.notify();
            return;
        }
        if active.config.read_only && has_write {
            if ddl_commit {
                self.ddl_draft_open = true;
            }
            *self.notice.lock() = "当前连接为只读，无法写入".into();
            cx.notify();
            return;
        }
        let is_unsafe = if let Some(commands) = &redis_commands {
            commands
                .iter()
                .any(|parts| crate::db::redis::is_unsafe_command(parts))
        } else if let Some(commands) = &mongo_commands {
            commands.iter().any(crate::db::mongodb::is_unsafe_command)
        } else {
            statements.iter().any(|statement| {
                crate::db::sql_splitter::is_unsafe_statement_with_kind(
                    statement,
                    Some(active.dialect()),
                )
            })
        };
        if active.config.safe_mode && !confirmed && is_unsafe {
            self.danger_pending = true;
            self.pending_sql = Some((sql, intent));
            *self.notice.lock() = "请核对操作内容及目标数据库".into();
            cx.notify();
            return;
        }
        // A table command must never overwrite any SQL tab's output or grid rows.
        let (query_editor_id, results, output, execution_plan) = match query_tab {
            Some((id, r, o, p)) => (Some(id), r, o, p),
            None => (
                None,
                Default::default(),
                Default::default(),
                Default::default(),
            ),
        };
        let explain_mode = match intent {
            QueryIntent::Explain(analyze) => Some(analyze),
            _ => None,
        };
        let plan_kind = active.dialect().clone();
        *execution_plan.lock() = None;
        if explain_mode.is_some() {
            results.lock().clear();
        }
        self.danger_pending = false;
        self.pending_sql = None;
        let notice = self.notice.clone();
        let state = self.state.clone();
        let connection = active.config.name.clone();
        let history_database = history_database_name(&active.config);
        let runtime = self.runtime.clone();
        let driver = active.driver.clone();
        let refresh_catalog = if let Some(commands) = &redis_commands {
            commands
                .iter()
                .any(|parts| crate::db::redis::is_write_command(parts))
        } else if let Some(commands) = &mongo_commands {
            commands.iter().any(crate::db::mongodb::is_write_command)
        } else {
            statements.iter().any(|statement| {
                matches!(
                    crate::db::sql_splitter::words(statement)
                        .first()
                        .map(String::as_str),
                    Some("CREATE" | "ALTER" | "DROP" | "RENAME")
                )
            })
        };
        let query_sql = sql.clone();
        let private_batch =
            plan_kind == DatabaseKind::Redis && crate::db::redis::contains_credentials(&sql);
        let sql = if private_batch {
            "# 包含认证或配置命令，未保留命令内容".to_string()
        } else {
            sql
        };
        let query_kind = plan_kind.clone();
        let cancel = tokio_util::sync::CancellationToken::new();
        self.query_cancel = Some(cancel.clone());
        self.is_running = true;
        self.running_editor = query_editor_id;
        self.query_started_at = Some(std::time::Instant::now());
        if editor_query {
            self.show_messages = false;
            self.grid_query = false;
            self.clear_grid_inspector_selection();
        }
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
                let keep_running = this
                    .update(cx, |state, cx| {
                        if state.is_running {
                            cx.notify();
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if !keep_running {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let started = std::time::Instant::now();
            let result = runtime
                .run(async move {
                    let execute = async {
                        if let Some(analyze) = explain_mode {
                            driver.explain_query(&query_kind, &query_sql, analyze).await
                        } else if ddl_commit {
                            crate::db::ddl::execute_design(driver.as_ref(), &query_kind, &query_sql)
                                .await
                        } else if !editor_query && transaction.is_none() {
                            driver.execute_object_sql(&query_sql).await
                        } else {
                            driver.execute_sql(&query_sql).await
                        }
                    };
                    tokio::select! {
                        result = execute => Some(result),
                        _ = cancel.cancelled() => {
                            match driver.cancel_running_query().await {
                                Ok(()) => None,
                                Err(error) => Some(Err(error.context("无法中断数据库查询"))),
                            }
                        }
                    }
                })
                .await
                .unwrap_or_else(|error| Some(Err(error)));
            let query_succeeded = matches!(&result, Some(Ok(_)));
            let mut completed_results = None;
            match result {
                None => {
                    let _ = state
                        .record_query(
                            &runtime,
                            &connection,
                            &history_database,
                            &sql,
                            started.elapsed().as_millis() as u64,
                            QueryOutcome::Cancelled,
                        )
                        .await;
                    if plan_kind == DatabaseKind::SqlServer {
                        *output.lock() = "已取消查询，正在重新连接 SQL Server".into();
                        *notice.lock() =
                            "已取消查询，当前事务已回滚。正在重新连接 SQL Server".into();
                    } else {
                        *output.lock() = "已取消查询".into();
                        *notice.lock() = "已取消查询".into();
                    }
                }
                Some(Ok(r)) => {
                    if explain_mode.is_some() {
                        *execution_plan.lock() =
                            crate::db::explain::render_plan(&plan_kind, &r).map(plan::View::new);
                    }
                    let count = r.iter().map(QueryResultSet::reported_rows).sum::<u64>();
                    let elapsed = started.elapsed().as_millis() as u64;
                    let _ = state
                        .record_query(
                            &runtime,
                            &connection,
                            &history_database,
                            &sql,
                            elapsed,
                            QueryOutcome::Success(count),
                        )
                        .await;
                    completed_results = Some(r);
                    *output.lock() = format!("{count} 行 · {}", duration_label(elapsed));
                    *notice.lock() = "查询完成".into();
                }
                Some(Err(e)) => {
                    *execution_plan.lock() = None;
                    let _ = state
                        .record_query(
                            &runtime,
                            &connection,
                            &history_database,
                            &sql,
                            started.elapsed().as_millis() as u64,
                            QueryOutcome::Failed,
                        )
                        .await;
                    *output.lock() = format!("{e:#}");
                    *notice.lock() = "查询失败".into();
                }
            }
            let _ = this.update(cx, |s, cx| {
                s.is_running = false;
                s.query_cancel = None;
                s.running_editor = None;
                s.query_started_at = None;
                if let Some(action) = transaction {
                    *s.notice.lock() = if query_succeeded {
                        action.completed().to_owned()
                    } else {
                        output.lock().clone()
                    };
                }
                if let Some(index) = query_editor_id.and_then(|editor_id| {
                    s.query_tabs
                        .iter()
                        .position(|tab| tab.state.entity_id() == editor_id)
                }) {
                    let results = completed_results.take().unwrap_or_default();
                    let batch = batch::BatchReport::new(&statements, &results).map(Rc::new);
                    let first = batch.as_ref().and_then(|b| b.first_table());
                    let selected = first.unwrap_or_default();
                    let messages = !query_succeeded || (batch.is_some() && first.is_none());
                    let results = s.query_tabs[index].presentation.with_pins(results);
                    *s.query_tabs[index].results.lock() = results;
                    let result_tab_is_active = index == s.active_tab_index;
                    if result_tab_is_active {
                        s.clear_grid_inspector_selection();
                        s.hidden_columns.clear();
                        s.show_messages = messages;
                        s.results = s.query_tabs[index].results.clone();
                    }
                    s.invalidate_plugin_rows();
                    s.query_tabs[index].selected_result = selected;
                    let presentation = &mut s.query_tabs[index].presentation;
                    presentation.messages = messages;
                    presentation.batch = batch;
                    presentation.frozen.clear();
                    presentation.hidden.clear();
                    presentation.horizontal.set_offset(point(px(0.), px(0.)));
                    presentation.vertical.scroll_to_item(0, ScrollStrategy::Top);
                    if result_tab_is_active {
                        s.selected_result = selected;
                        s.frozen_columns.clear();
                        s.grid_query = false;
                    }
                    let panel = s.query_tabs[index].panel.clone();
                    panel.update(cx, |_, cx| cx.notify());
                }
                s.requested_history_filter = None;
                s.history_load_revision.fetch_add(1, Ordering::Relaxed);
                let ends_transaction = (started_with_transaction
                    && !s.editor_transaction().is_open())
                    || matches!(
                        transaction,
                        Some(TransactionAction::Commit | TransactionAction::Rollback)
                    );
                if (refresh_catalog || has_write || ends_transaction) && explain_mode.is_none() {
                    // A script can partially succeed. Invalidate even when a
                    // later statement in the same script reports an error.
                    s.invalidate_object_cache(refresh_catalog || ends_transaction);
                    if refresh_catalog || ends_transaction {
                        s.reload_catalog(false, cx);
                    }
                    if ends_transaction && !s.has_grid_drafts() {
                        if s.is_grid_tab() {
                            s.apply_filter(cx);
                        } else if s
                            .query_tabs
                            .get(s.active_tab_index)
                            .is_some_and(|t| t.structure_context.is_some())
                        {
                            s.load_structure(cx);
                        }
                    }
                }
                if let QueryIntent::Table { name, change } = intent {
                    if query_succeeded {
                        s.completed_table_change = Some((name, change));
                    } else {
                        *s.notice.lock() = format!("{} · {}", name, output.lock());
                        if ddl_commit && s.import_proposal.is_none() {
                            s.overlay_feedback = Some(output.lock().clone());
                            if change == TableChange::Alter
                                && s.selected_table.lock().as_ref() == Some(&name)
                            {
                                s.load_structure(cx);
                            }
                        }
                    }
                }
                if ddl_commit {
                    if query_succeeded {
                        s.ddl_draft = TableDraft::default();
                        s.ddl_draft_open = false;
                    } else if s.import_proposal.is_none() {
                        s.ddl_draft_open = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn run_current_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self
            .query_tabs
            .get(self.active_tab_index)
            .is_some_and(QueryTab::is_sql)
        {
            return;
        }
        let Some(input) = self.input.as_ref().cloned() else {
            return;
        };
        let text_state = input.read(cx);
        let selection = text_state.selected_text().to_string();
        let text = text_state.value().to_string();
        let cursor = text_state.cursor();
        let sql = if !selection.trim().is_empty() {
            selection
        } else if let Some(statement) = crate::db::sql_splitter::statement_at_cursor_with_kind(
            &text,
            cursor,
            self.active.as_ref().map(|active| active.dialect()),
        ) {
            statement
        } else {
            *self.notice.lock() = "光标处没有 SQL 语句".into();
            cx.notify();
            return;
        };
        self.run_editor(sql, QueryIntent::Editor, window, cx);
    }

    pub(super) fn run_all_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self
            .query_tabs
            .get(self.active_tab_index)
            .is_some_and(QueryTab::is_sql)
        {
            return;
        }
        let Some(input) = self.input.as_ref() else {
            return;
        };
        let sql = input.read(cx).value().to_string();
        if crate::db::sql_splitter::split_sql_with_kind(
            &sql,
            self.active.as_ref().map(|active| active.dialect()),
        )
        .is_empty()
        {
            *self.notice.lock() = "请先输入 SQL".into();
            cx.notify();
            return;
        }
        self.run_editor(sql, QueryIntent::Editor, window, cx);
    }

    pub(super) fn run_explain(
        &mut self,
        analyze: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock() = "请等待当前操作完成".into();
            cx.notify();
            return;
        }
        let Some(active) = self.active.as_ref() else {
            *self.notice.lock() = "请先连接数据库".into();
            cx.notify();
            return;
        };
        let Some(input) = self.input.as_ref() else {
            return;
        };
        let editor = input.read(cx);
        let selection = editor.selected_text().to_string();
        let sql = if !selection.trim().is_empty() {
            selection
        } else {
            let text = editor.value().to_string();
            crate::db::sql_splitter::statement_at_cursor_with_kind(
                &text,
                editor.cursor(),
                Some(active.dialect()),
            )
            .unwrap_or_default()
        };
        if let Err(error) = crate::db::explain::explain_sql(active.dialect(), &sql, analyze) {
            *self.notice.lock() = format!("无法生成执行计划 · {error}");
            cx.notify();
            return;
        }
        self.run_editor(sql, QueryIntent::Explain(analyze), window, cx);
    }

    pub(super) fn cancel_query(&mut self) {
        if let Some(token) = &self.query_cancel {
            token.cancel();
            *self.notice.lock() = "正在取消查询…".into();
        } else if let Some(token) = &self.export_cancel {
            token.cancel();
            *self.notice.lock() = "正在取消导出…".into();
        } else if let Some(token) = &self.restore_cancel {
            token.cancel();
            *self.notice.lock() = "正在停止执行 SQL 文件…".into();
        }
    }
}
