//! Execute, cancel, explain and record SQL queries.
use super::*;
use crate::{
    i18n::{tf, tr},
    state::QueryOutcome,
    studio::assistant::inline::Scope,
};

impl Workspace {
    pub(super) fn run_query(
        &mut self,
        cx: &mut Context<Self>,
        sql: String,
        intent: QueryIntent,
        confirmed: bool,
    ) {
        if self.session.is_running || self.is_importing || self.session.export_cancel.is_some() {
            *self.notice.lock() = tr("请等待当前操作完成").into();
            cx.notify();
            return;
        }
        if confirmed && !self.danger_pending {
            *self.notice.lock() = tr("没有待确认的操作").into();
            cx.notify();
            return;
        }
        let Some(active) = self.session.active.clone() else {
            *self.notice.lock() = tr("请先连接数据库").into();
            cx.notify();
            return;
        };
        if !self.tab_is_on_session() {
            *self.notice.lock() = tr("此标签属于另一个连接，请先连接它").into();
            cx.notify();
            return;
        }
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
        let sql = if editor_query {
            let ns = active.config.catalog_namespace();
            match crate::db::console::translate_console_command(&sql, &active.config.kind, ns) {
                Some(Ok(translated)) => translated,
                Some(Err(err)) => {
                    *self.notice.lock() =
                        tf!("控制台命令无效 · {err}", "Invalid console command · {err}");
                    cx.notify();
                    return;
                }
                None => sql,
            }
        } else {
            sql
        };
        let script = match active.dialect().parse_script(&sql) {
            Ok(script) => script,
            Err(error) => {
                let name = active.config.kind.info().name;
                *self.notice.lock() = tf!(
                    "无效的 {name} 命令 · {error}",
                    "Invalid {name} command · {error}",
                    error = error_text(&error)
                );
                cx.notify();
                return;
            }
        };
        let has_write = script.iter().any(|statement| statement.writes);
        crate::diagnostics::record_breadcrumb(crate::diagnostics::BreadcrumbKind::EngineAction(
            crate::diagnostics::EngineSlug::from_engine_name(active.config.kind.info().name),
            crate::diagnostics::EngineOp::Query,
        ));
        let refresh_catalog = script.iter().any(|statement| statement.changes_catalog);
        let is_unsafe = script.iter().any(|statement| statement.needs_confirmation);
        let statements = script
            .into_iter()
            .map(|statement| statement.text)
            .collect::<Vec<_>>();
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
            *self.notice.lock() = tr("请先提交或放弃表格修改").into();
            cx.notify();
            return;
        }
        if active.config.read_only && has_write {
            if ddl_commit {
                self.ddl_draft_open = true;
            }
            *self.notice.lock() = tr("当前连接为只读，无法写入").into();
            cx.notify();
            return;
        }
        if active.config.safe_mode && !confirmed && is_unsafe {
            self.danger_pending = true;
            self.pending_sql = Some((sql, intent));
            *self.notice.lock() = tr("请核对操作内容及目标数据库").into();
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
        let target = driver.clone();
        let watched = driver.clone();
        let query_sql = sql.clone();
        let private_batch = plan_kind.has_credentials(&sql);
        let source = if let [statement] = statements.as_slice()
            && editor_query
            && !private_batch
            && explain_mode.is_none()
            && plan_kind.is_sql()
        {
            sql_completion::Source::read(
                statement,
                &self.session.completion_provider,
                active.config.catalog_namespace(),
            )
        } else {
            None
        };
        let sql = if private_batch {
            tr("# 包含认证或配置命令，未保留命令内容").to_string()
        } else {
            sql
        };
        self.remember_run(
            query_editor_id,
            (!private_batch).then_some(&sql),
            &plan_kind,
            cx,
        );
        let query_kind = plan_kind.clone();
        let cancel = tokio_util::sync::CancellationToken::new();
        self.session.query_cancel = Some(cancel.clone());
        self.session.is_running = true;
        self.session.running_editor = query_editor_id;
        if let Some(id) = query_editor_id
            && let Some(tab) = self
                .query_tabs
                .iter_mut()
                .find(|t| t.state.entity_id() == id)
        {
            tab.presentation.inspect_sql = false;
            tab.presentation.comparison = None;
            if tab.presentation.results_mode == ResultsMode::Collapsed {
                tab.presentation.results_mode = ResultsMode::Auto;
            }
        }
        self.session.query_started_at = Some(std::time::Instant::now());
        notice.lock().clear();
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
                        let running = state
                            .open_sessions()
                            .any(|session| session.uses(&watched) && session.is_running);
                        if running {
                            cx.notify();
                        }
                        running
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
                                Err(error) => Some(Err(error.context(tr("无法中断数据库查询")))),
                            }
                        }
                    }
                })
                .await
                .unwrap_or_else(|error| Some(Err(error)));
            let query_succeeded = matches!(&result, Some(Ok(_)));
            let mut completed_results = None;
            let mut failure = None;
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
                    *output.lock() = tr("已取消查询").into();
                    *notice.lock() = tr("已取消查询").into();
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
                    *output.lock() = tf!(
                        "{count} 行 · {}",
                        "Rows: {count} · {}",
                        duration_label(elapsed)
                    );
                    *notice.lock() = tr("查询完成").into();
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
                    // The notice can outlive the selected tab. Keep the report from
                    // this execution with its headline for the status detail dialog.
                    let report = error_report(&e);
                    *notice.lock() = format!("{}\n{report}", tr("查询失败"));
                    *output.lock() = report;
                    failure = Some(e);
                }
            }
            let _ = this.update(cx, |s, cx| {
                // The user may work on another connection by now.
                s.in_session(&target, |s| {
                    s.session.is_running = false;
                    s.session.query_cancel = None;
                    s.session.running_editor = None;
                    s.session.query_started_at = None;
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
                        let ai = &mut s.query_tabs[index].ai;
                        if ai.run.is_some() {
                            ai.repairs.ran(failure.as_ref().map(error_text).as_deref());
                        }
                        if let Some((run, error)) = ai.run.as_mut().zip(failure) {
                            run.failed(&error);
                        }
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
                        presentation.source = if batch.is_none() { source } else { None };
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
                    s.requested_history = None;
                    s.history_load_revision.fetch_add(1, Ordering::Relaxed);
                    let ends_transaction = (started_with_transaction
                        && !s.editor_transaction().is_open())
                        || matches!(
                            transaction,
                            Some(TransactionAction::Commit | TransactionAction::Rollback)
                        );
                    if (refresh_catalog || has_write || ends_transaction) && explain_mode.is_none()
                    {
                        // A script can partially succeed. Invalidate even when a
                        // later statement in the same script reports an error.
                        s.invalidate_object_cache(refresh_catalog || ends_transaction);
                        if refresh_catalog || ends_transaction {
                            s.reload_catalog(false, cx);
                        }
                        if ends_transaction && s.tab_is_on_session() && !s.has_grid_drafts() {
                            let outcome = s.notice.lock().clone();
                            s.refresh_after(outcome, cx);
                        }
                    }
                    if let QueryIntent::Table { name, change } = intent {
                        if query_succeeded {
                            s.completed_table_change = Some((name, change));
                        } else {
                            *s.notice.lock() = tf!(
                                "{name} · 执行失败 · {}",
                                "{name} · run failed · {}",
                                output.lock()
                            );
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
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Keeps where the SQL of a run is in its editor. SQL with a secret is not kept.
    fn remember_run(
        &mut self,
        editor: Option<EntityId>,
        sql: Option<&String>,
        kind: &DatabaseKind,
        cx: &App,
    ) {
        let mut tabs = self.query_tabs.iter_mut();
        let Some(tab) = tabs.find(|tab| Some(tab.state.entity_id()) == editor) else {
            return;
        };
        tab.ai.run = sql.map(|sql| {
            let state = tab.state.read(cx);
            let (selection, cursor) = (state.selected_range(), state.cursor());
            let text = state.value().to_string();
            inline::LastRun {
                scope: Scope::of_run(text, selection, cursor, sql, kind),
                failure: None,
            }
        });
    }

    pub(super) fn run_current_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.awaits_review(cx) {
            return;
        }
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
            self.session.active.as_ref().map(|active| active.dialect()),
        ) {
            statement
        } else {
            *self.notice.lock() = if self
                .session
                .active
                .as_ref()
                .is_some_and(|a| a.driver.mongo_database().is_some())
            {
                crate::engine::mongodb::driver::syntax_warning(&text).map_or_else(
                    || tr("请将光标放在 MongoDB 命令中").to_owned(),
                    |(_, message)| message,
                )
            } else {
                tr("光标处没有 SQL 语句").to_owned()
            };
            cx.notify();
            return;
        };
        self.run_editor(sql, QueryIntent::Editor, window, cx);
    }

    pub(super) fn run_all_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.awaits_review(cx) {
            return;
        }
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
            self.session.active.as_ref().map(|active| active.dialect()),
        )
        .is_empty()
        {
            *self.notice.lock() = tr("请先输入 SQL").into();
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
        if self.session.is_running || self.is_importing || self.session.export_cancel.is_some() {
            *self.notice.lock() = tr("请等待当前操作完成").into();
            cx.notify();
            return;
        }
        if self.awaits_review(cx) {
            return;
        }
        let Some(active) = self.session.active.as_ref() else {
            *self.notice.lock() = tr("请先连接数据库").into();
            cx.notify();
            return;
        };
        let Some(input) = self.input.as_ref() else {
            return;
        };
        let sql = chosen_statement(input, active.dialect(), cx);
        if let Err(error) = crate::db::explain::explain_sql(active.dialect(), &sql, analyze) {
            *self.notice.lock() = tf!(
                "无法生成执行计划 · {error}",
                "Cannot create the explain plan · {error}"
            );
            cx.notify();
            return;
        }
        self.run_editor(sql, QueryIntent::Explain(analyze), window, cx);
    }

    pub(super) fn run_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.awaits_review(cx) {
            return;
        }
        let (Some(active), Some(input)) = (self.session.active.as_ref(), self.input.as_ref())
        else {
            return;
        };
        let sql = chosen_statement(input, active.dialect(), cx);
        match crate::db::explain::profile_sql(active.dialect(), &sql) {
            Ok(sql) => self.run_editor(sql, QueryIntent::Editor, window, cx),
            Err(error) => {
                *self.notice.lock() = tf!("无法剖析 · {error}", "Cannot profile · {error}");
                cx.notify();
            }
        }
    }

    pub(super) fn cancel_query(&mut self) {
        if let Some(token) = &self.session.query_cancel {
            token.cancel();
            *self.notice.lock() = tr("正在取消查询…").into();
        } else if let Some(token) = &self.session.export_cancel {
            token.cancel();
            *self.notice.lock() = tr("正在取消导出…").into();
        } else if let Some(token) = &self.restore_cancel {
            token.cancel();
            *self.notice.lock() = tr("正在停止执行 SQL 文件…").into();
        }
    }
}

/// The selected text, or the statement at the cursor.
fn chosen_statement(input: &Entity<EditorState>, kind: &DatabaseKind, cx: &App) -> String {
    let editor = input.read(cx);
    let selection = editor.selected_text().to_string();
    if !selection.trim().is_empty() {
        return selection;
    }
    crate::db::sql_splitter::statement_at_cursor_with_kind(
        editor.value().as_ref(),
        editor.cursor(),
        Some(kind),
    )
    .unwrap_or_default()
}
