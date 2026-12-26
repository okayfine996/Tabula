//! Connect, disconnect and load database objects.
use super::*;
use crate::{
    engine,
    i18n::{tf, tr},
};

impl Workspace {
    fn reset_session(&mut self, cx: &mut Context<Self>) {
        self.release_tools(cx);
        self.structure_request_revision
            .fetch_add(1, Ordering::Relaxed);
        self.er_diagram_revision.fetch_add(1, Ordering::Relaxed);
        self.assistant = Default::default();
        *self.schema.lock() = None;
        *self.er_diagram.lock() = None;
        self.views_expanded = false;
        self.show_messages = false;
        self.ddl_draft_open = false;
        self.file_dialog = None;
        self.import_preview = None;
        self.import_proposal = None;
        self.selected_result = 0;
        self.hidden_columns.clear();
        self.frozen_columns.clear();
        self.column_widths.clear();
        self.invalidate_plugin_rows();
        self.schema_diff_revision.fetch_add(1, Ordering::Relaxed);
        *self.schema_diffs.lock() = None;
        self.active = None;
        self.collections.clear();
        self.session_password = None;
        self.resume_object = false;
        for tab in &mut self.query_tabs {
            if let Some(grid) = &mut tab.grid_context {
                grid.session.loaded = false;
            }
            tab.presentation.schema = None;
            tab.edit_history.clear();
            tab.state.update(cx, |editor, cx| {
                editor.set_highlighter("sql", cx);
            });
        }
        self.active_schema = None;
        self.schemas.clear();
        self.databases.clear();
        self.grid_request_revision.fetch_add(1, Ordering::Relaxed);
        self.grid_total_rows = None;
        self.page_offset = 0;
        self.order_by.clear();
        self.completed_table_change = None;
        self.danger_pending = false;
        self.pending_sql = None;
        self.pending_restore_path = None;
        self.query_started_at = None;
        self.objects.lock().clear();
        self.object_views.lock().clear();
        self.object_indexes.lock().clear();
        self.object_functions.lock().clear();
        self.object_catalog_loading = false;
        self.catalog_revision += 1;
        self.tables_loaded = false;
        self.indexes_loaded = false;
        self.functions_loaded = false;
        self.tables_expanded = false;
        self.indexes_expanded = false;
        self.functions_expanded = false;
        *self.selected_table.lock() = None;
        for tab in &mut self.query_tabs {
            *tab.results.lock() = Vec::new();
            *tab.output.lock() = String::new();
            *tab.execution_plan.lock() = None;
            tab.selected_result = 0;
            tab.presentation.messages = false;
            tab.presentation.batch = None;
            tab.presentation.pins.clear();
            tab.presentation.hidden.clear();
            tab.presentation.widths.clear();
            tab.presentation.frozen.clear();
            tab.presentation
                .horizontal
                .set_offset(point(px(0.), px(0.)));
            tab.presentation
                .vertical
                .scroll_to_item(0, ScrollStrategy::Top);
        }
        self.clear_cell_selection();
        self.grid_total_rows = None;
        self.selected_table_is_view = false;
        self.staged_row_edits.clear();
        self.staged_row_deletions.clear();
        self.staged_row_inserts.clear();
        self.grid_sql_preview = None;
        self.editing_cell = None;
        self.grid_query = false;
        self.connection_server_version = None;
        self.connection_latency_ms = None;
        self.completion_provider.clear_schemas();
    }

    pub(super) fn disconnect(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.permit_session_change(cx) {
            return false;
        }
        if let Some(active) = &self.active {
            crate::diagnostics::record_breadcrumb(
                crate::diagnostics::BreadcrumbKind::EngineAction(
                    crate::diagnostics::EngineSlug::from_engine_name(
                        active.config.kind.info().name,
                    ),
                    crate::diagnostics::EngineOp::Disconnect,
                ),
            );
        }
        self.close_connection(cx)
    }

    pub(super) fn close_connection(&mut self, cx: &mut Context<Self>) -> bool {
        if self.has_grid_drafts()
            || self.tools_in_use(cx)
            || self.editing_cell.is_some()
            || self.is_running
            || self.is_importing
            || self.export_cancel.is_some()
        {
            *self.notice.lock() = tr("请先完成当前操作，或处理暂存的修改").into();
            cx.notify();
            return false;
        }
        self.connection_revision.fetch_add(1, Ordering::Relaxed);
        self.reset_session(cx);
        *self.notice.lock() = tr("未连接").into();
        cx.notify();
        true
    }

    pub(super) fn connect(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(config) = self.configs.get(index).cloned() else {
            *self.notice.lock() = tr("该连接已被移除").into();
            cx.notify();
            return;
        };
        self.connect_config(config, cx);
    }

    pub(super) fn connect_config(&mut self, config: ConnectionConfig, cx: &mut Context<Self>) {
        self.connect_using(config, None, cx);
    }

    pub(super) fn connect_using(
        &mut self,
        config: ConnectionConfig,
        password: Option<zeroize::Zeroizing<String>>,
        cx: &mut Context<Self>,
    ) {
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock() = tr("请等待当前操作完成").into();
            cx.notify();
            return;
        }
        if self.has_grid_drafts() || self.editing_cell.is_some() {
            *self.notice.lock() = tr("请先提交或放弃表格修改").into();
            cx.notify();
            return;
        }
        if !self.permit_session_change(cx) {
            return;
        }
        crate::diagnostics::record_breadcrumb(crate::diagnostics::BreadcrumbKind::EngineAction(
            crate::diagnostics::EngineSlug::from_engine_name(config.kind.info().name),
            crate::diagnostics::EngineOp::Connect,
        ));
        if config.kind.info().has_login() && config.prompt_password && password.is_none() {
            self.prompt_login(config, false, false, cx);
            return;
        }
        let retry = config.clone();
        let temporary = password.is_some();
        let revision = self.connection_revision.fetch_add(1, Ordering::Relaxed) + 1;
        self.completion_provider.set_kind(config.kind.clone());
        let latest_revision = self.connection_revision.clone();
        self.reset_session(cx);
        *self.notice.lock() = tf!("正在连接 {}…", "Connecting to {}…", config.name);
        cx.notify();
        let notice = self.notice.clone();
        let runtime = self.runtime.clone();
        let query_logger = self.state.raw_query_logger(config.name.clone());
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    crate::sql_highlighting::register_dialect_languages();
                    let driver =
                        engine::open(&config, password.clone(), true, query_logger).await?;
                    let ping_started = std::time::Instant::now();
                    let server = driver.ping().await?;
                    let ping_latency_ms = ping_started.elapsed().as_millis() as u64;
                    let databases = driver.list_databases().await?;
                    let schemas = driver.list_schemas().await?;
                    let current_schema = driver.current_schema().await?;
                    if config.kind.info().switches_schema()
                        && let Some(expected) = &config.schema
                    {
                        anyhow::ensure!(
                            current_schema.as_ref() == Some(expected),
                            tf!(
                                "无法切换到 Schema {expected}，请检查名称和权限",
                                "Cannot switch to schema {expected}. Check the name and \
                                 permissions"
                            )
                        );
                    }
                    anyhow::Ok((
                        Active { config, driver },
                        password,
                        databases,
                        schemas,
                        current_schema,
                        server.version,
                        ping_latency_ms,
                    ))
                })
                .await
                .and_then(|result| result);
            if latest_revision.load(Ordering::Relaxed) != revision {
                return;
            }
            match result {
                Ok((
                    active,
                    password,
                    databases,
                    schemas,
                    current_schema,
                    server_version,
                    latency_ms,
                )) => {
                    *notice.lock() = tf!("已连接 · {}", "Connected · {}", active.config.name);
                    let _ = this.update(cx, |workspace, cx| {
                        let language = crate::sql_highlighting::language_for(&active.config.kind);
                        for tab in &workspace.query_tabs {
                            let language = language.to_owned();
                            tab.state.update(cx, |editor, cx| {
                                editor.set_highlighter(language, cx);
                            });
                        }
                        let mut active = active;
                        if active.config.kind.info().switches_schema()
                            && active.config.schema.is_none()
                        {
                            workspace.resolve_default_schema(
                                &active.config,
                                current_schema.as_deref(),
                                cx,
                            );
                            active.config.schema.clone_from(&current_schema);
                        }
                        workspace.active = Some(active);
                        workspace.session_password = password;
                        workspace.databases = databases;
                        workspace.schemas = schemas;
                        workspace.active_schema = current_schema;
                        workspace.connection_server_version = Some(server_version);
                        workspace.connection_latency_ms = Some(latency_ms);
                        workspace.resume_object = true;
                        workspace.tables_expanded = true;
                        workspace.load_groups(cx);
                        workspace.load_object_category(ObjectCatalogCategory::Tables, cx);
                        if workspace.active.as_ref().is_some_and(|a| a.config.is_demo)
                            && workspace.input.as_ref().is_some_and(|editor| {
                                crate::db::demo::is_starter_sql(&editor.read(cx).value())
                            })
                        {
                            workspace.run_query(
                                cx,
                                crate::db::demo::starter_sql().to_owned(),
                                QueryIntent::Editor,
                                false,
                            );
                        }
                        cx.notify();
                    });
                }
                Err(error) => {
                    *notice.lock() = tf!(
                        "连接失败 · {error}",
                        "Connection failed · {error}",
                        error = error_text(&error)
                    );
                    let _ = this.update(cx, |s, cx| {
                        if !temporary && error.is::<::keyring::Error>() && !s.has_overlay() {
                            s.prompt_login(retry, true, false, cx);
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    pub(super) fn invalidate_object_cache(&mut self, schema_changed: bool) {
        if schema_changed {
            self.er_diagram_revision.fetch_add(1, Ordering::Relaxed);
            *self.er_diagram.lock() = None;
            self.structure_request_revision
                .fetch_add(1, Ordering::Relaxed);
            *self.schema.lock() = None;
            self.schema_diff_revision.fetch_add(1, Ordering::Relaxed);
            *self.schema_diffs.lock() = None;
            self.completion_provider.clear_schemas();
        }
        for tab in &mut self.query_tabs {
            if schema_changed {
                tab.presentation.schema = None;
                tab.edit_history.clear();
            }
            if let Some(ctx) = &mut tab.grid_context {
                ctx.session.loaded = false;
            }
        }
    }

    pub(super) fn refresh_objects(&mut self, cx: &mut Context<Self>) {
        self.reload_catalog(true, cx);
    }

    /// A reload replaces one that is still running, whose result may already be out of date.
    pub(super) fn reload_catalog(&mut self, manual: bool, cx: &mut Context<Self>) {
        let Some(active) = self.active.clone() else {
            *self.notice.lock() = tr("请先连接数据库").into();
            return;
        };
        let database = active.config.catalog_namespace().to_owned();
        self.catalog_revision += 1;
        let revision = self.catalog_revision;
        let driver = active.driver;
        let runtime = self.runtime.clone();
        self.object_catalog_loading = true;
        if manual {
            self.load_groups(cx);
            *self.notice.lock() = tr("正在加载数据库对象…").into();
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move { load_object_catalog(driver.as_ref(), &database).await })
                .await;
            let _ = this.update(cx, |workspace, cx| {
                if workspace.catalog_revision != revision {
                    return;
                }
                workspace.object_catalog_loading = false;
                if workspace.notice.lock().as_str() == tr("正在加载数据库对象…") {
                    *workspace.notice.lock() = String::new();
                }
                match result {
                    Ok(Ok(ObjectCatalog {
                        tables,
                        views,
                        indexes,
                        functions,
                        databases,
                        schemas,
                    })) => {
                        workspace.databases = databases;
                        workspace.schemas = schemas;
                        *workspace.objects.lock() = tables;
                        *workspace.object_views.lock() = views;
                        *workspace.object_indexes.lock() = indexes;
                        *workspace.object_functions.lock() = functions;
                        workspace.tables_loaded = true;
                        workspace.indexes_loaded = true;
                        workspace.functions_loaded = true;
                    }
                    Ok(Err(error)) | Err(error) => {
                        *workspace.notice.lock() =
                            tf!("加载对象失败 · {error}", "Could not load objects · {error}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn toggle_object_category(
        &mut self,
        category: ObjectCatalogCategory,
        cx: &mut Context<Self>,
    ) {
        if self.object_catalog_loading {
            *self.notice.lock() = tr("请等待对象加载完成").into();
            cx.notify();
            return;
        }
        let (expanded, loaded) = match category {
            ObjectCatalogCategory::Tables => (&mut self.tables_expanded, self.tables_loaded),
            ObjectCatalogCategory::Indexes => (&mut self.indexes_expanded, self.indexes_loaded),
            ObjectCatalogCategory::Functions => {
                (&mut self.functions_expanded, self.functions_loaded)
            }
        };
        *expanded = !*expanded;
        let should_load = *expanded && !loaded;
        if should_load {
            self.load_object_category(category, cx);
        } else {
            cx.notify();
        }
    }

    pub(super) fn load_object_category(
        &mut self,
        category: ObjectCatalogCategory,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.active.clone() else {
            *self.notice.lock() = tr("请先连接数据库").into();
            cx.notify();
            return;
        };
        if self.object_catalog_loading {
            return;
        }
        let database = active.config.catalog_namespace().to_owned();
        self.catalog_revision += 1;
        let revision = self.catalog_revision;
        let driver = active.driver;
        let runtime = self.runtime.clone();
        self.object_catalog_loading = true;
        *self.notice.lock() = tr("正在加载数据库对象…").into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    match category {
                        ObjectCatalogCategory::Tables => {
                            let mut tables = driver.list_tables(&database).await?;
                            let views = driver.list_views(&database).await?;
                            let view_names = views.iter().cloned().collect();
                            tables.extend(views);
                            tables.sort_unstable();
                            tables.dedup();
                            Ok(LoadedObjectCategory::Tables(tables, view_names))
                        }
                        ObjectCatalogCategory::Indexes => Ok(LoadedObjectCategory::Indexes(
                            driver.list_indexes(&database).await?,
                        )),
                        ObjectCatalogCategory::Functions => Ok(LoadedObjectCategory::Functions(
                            driver.list_functions(&database).await?,
                        )),
                    }
                })
                .await;
            let _ = this.update(cx, |workspace, cx| {
                if workspace.catalog_revision != revision {
                    return;
                }
                workspace.object_catalog_loading = false;
                if workspace.notice.lock().as_str() == tr("正在加载数据库对象…") {
                    *workspace.notice.lock() = String::new();
                }
                match result {
                    Ok(Ok(LoadedObjectCategory::Tables(tables, views))) => {
                        *workspace.objects.lock() = tables;
                        *workspace.object_views.lock() = views;
                        workspace.tables_loaded = true;
                    }
                    Ok(Ok(LoadedObjectCategory::Indexes(indexes))) => {
                        *workspace.object_indexes.lock() = indexes;
                        workspace.indexes_loaded = true;
                    }
                    Ok(Ok(LoadedObjectCategory::Functions(functions))) => {
                        *workspace.object_functions.lock() = functions;
                        workspace.functions_loaded = true;
                    }
                    Ok(Err(error)) | Err(error) => {
                        *workspace.notice.lock() =
                            tf!("加载对象失败 · {error}", "Could not load objects · {error}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn select_database(&mut self, database: &str, cx: &mut Context<Self>) {
        let Some(active) = &self.active else {
            return;
        };
        if database_name(&active.config) == database {
            return;
        }
        if !self.databases.iter().any(|candidate| candidate == database) {
            *self.notice.lock() = tr("该连接中找不到所选数据库").into();
            cx.notify();
            return;
        }
        self.switch_catalog(Some(database.to_owned()), None, cx);
    }

    pub(super) fn select_schema(&mut self, schema: &str, cx: &mut Context<Self>) {
        let Some(active) = &self.active else {
            return;
        };
        if !active.config.kind.info().switches_schema()
            || self.active_schema.as_deref() == Some(schema)
        {
            return;
        }
        if !self.schemas.iter().any(|candidate| candidate == schema) {
            *self.notice.lock() = tr("当前数据库中找不到所选 Schema").into();
            cx.notify();
            return;
        }
        self.switch_catalog(active.config.database.clone(), Some(schema.to_owned()), cx);
    }

    pub(super) fn switch_catalog(
        &mut self,
        database: Option<String>,
        schema: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.grid_locked() {
            *self.notice.lock() = tr("切换前请完成当前操作并处理表格修改").into();
            cx.notify();
            return;
        }
        if !self.permit_session_change(cx) {
            return;
        }
        let Some(active) = &self.active else {
            return;
        };
        let Some(config) = self.configs.iter_mut().find(|c| c.id == active.config.id) else {
            return;
        };
        let Some(next) = session::catalog_config(&active.config, config, database, schema) else {
            *self.notice.lock() = tr("连接配置已更改，请先重新连接").into();
            cx.notify();
            return;
        };
        *config = next.clone();
        let saved = self
            .configs
            .iter()
            .filter(|c| !c.is_demo)
            .cloned()
            .collect();
        self.persist_connection_configs(
            saved,
            tr("数据库选择未能保存"),
            tr("已保存数据库选择"),
            cx,
        );
        let password = self.session_password.take();
        self.connect_using(next, password, cx);
    }
}
