//! Open database connections. Several stay open at once, and each keeps its own objects,
//! transaction and running query. The connection of the selected tab is in front: toolbars,
//! the sidebar and every command act on it. The others are parked and keep working.
use std::{iter, mem, time::Instant};

use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use super::*;
use crate::{
    db::{
        Transaction,
        demo::{is_starter_sql, starter_sql},
    },
    engine,
    i18n::{tf, tr},
};

/// What belongs to one connection. Without an `active` connection it is an empty place, shown
/// while the selected tab waits for its connection.
pub(super) struct Session {
    pub(super) active: Option<Active>,
    pub(super) session_password: Option<Zeroizing<String>>,
    pub(super) databases: Vec<String>,
    pub(super) schemas: Vec<String>,
    pub(super) active_schema: Option<String>,
    pub(super) connection_server_version: Option<String>,
    pub(super) connection_latency_ms: Option<u64>,
    pub(super) objects: Arc<Mutex<Vec<String>>>,
    /// Views of every kind, also those in `materialized_views`.
    pub(super) object_views: Arc<Mutex<BTreeSet<String>>>,
    pub(super) materialized_views: BTreeSet<String>,
    pub(super) object_indexes: Arc<Mutex<Vec<String>>>,
    pub(super) object_functions: Arc<Mutex<Vec<String>>>,
    pub(super) object_catalog_loading: bool,
    /// Unique across sessions, so that a cached tree is never shown for another connection.
    pub(super) catalog_revision: u64,
    pub(super) collections: collections::Collections,
    pub(super) tables_loaded: bool,
    pub(super) indexes_loaded: bool,
    pub(super) functions_loaded: bool,
    pub(super) tables_expanded: bool,
    pub(super) views_expanded: bool,
    pub(super) indexes_expanded: bool,
    pub(super) functions_expanded: bool,
    pub(super) queries_expanded: bool,
    pub(super) completion_provider: Rc<SqlCompletionProvider>,
    pub(super) is_running: bool,
    pub(super) query_cancel: Option<CancellationToken>,
    pub(super) running_editor: Option<EntityId>,
    pub(super) query_started_at: Option<Instant>,
    pub(super) export_cancel: Option<CancellationToken>,
    pub(super) export_progress: Arc<AtomicU64>,
    /// Set until the connection is shown for the first time.
    is_new: bool,
}

impl Default for Session {
    fn default() -> Self {
        let objects = Arc::new(Mutex::new(Vec::new()));
        Self {
            active: None,
            session_password: None,
            databases: Vec::new(),
            schemas: Vec::new(),
            active_schema: None,
            connection_server_version: None,
            connection_latency_ms: None,
            completion_provider: Rc::new(SqlCompletionProvider::new(objects.clone())),
            objects,
            object_views: Arc::default(),
            materialized_views: BTreeSet::new(),
            object_indexes: Arc::default(),
            object_functions: Arc::default(),
            object_catalog_loading: false,
            catalog_revision: 0,
            collections: Default::default(),
            tables_loaded: false,
            indexes_loaded: false,
            functions_loaded: false,
            tables_expanded: false,
            views_expanded: false,
            indexes_expanded: false,
            functions_expanded: false,
            queries_expanded: true,
            is_running: false,
            query_cancel: None,
            running_editor: None,
            query_started_at: None,
            export_cancel: None,
            export_progress: Arc::default(),
            is_new: false,
        }
    }
}

impl Session {
    /// Replaces the tables and views in the sidebar.
    pub(super) fn show_tables(&mut self, tables: TableNames) {
        // An external ALTER TABLE can leave the list of names unchanged.
        // Refresh hover, completion and key suggestions along with the tree.
        if self.tables_loaded {
            self.completion_provider.clear_schemas();
        }
        *self.objects.lock() = tables.all;
        *self.object_views.lock() = tables.views;
        self.materialized_views = tables.materialized;
        self.tables_loaded = true;
    }

    /// The ID of the connection, if it is open.
    pub(super) fn id(&self) -> Option<&str> {
        self.active.as_ref().map(|active| active.config.id.as_str())
    }

    pub(super) fn uses(&self, driver: &Arc<dyn DatabaseDriver>) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(&active.driver, driver))
    }

    pub(super) fn editor_transaction(&self) -> Transaction {
        self.active.as_ref().map_or(Transaction::Idle, |active| {
            active.driver.editor_transaction()
        })
    }

    pub(super) fn has_transaction_controls(&self) -> bool {
        self.active.as_ref().is_some_and(|active| {
            active.config.kind.info().editor_transactions && active.driver.supports_transactions()
        })
    }

    pub(super) fn is_busy(&self) -> bool {
        self.is_running || self.export_cancel.is_some()
    }

    /// The language for the editors of this connection.
    pub(super) fn language(&self) -> &'static str {
        self.active.as_ref().map_or("sql", |active| {
            crate::sql_highlighting::language_for(active.dialect())
        })
    }
}

/// A connection attempt. A newer attempt for the same connection replaces it.
pub(super) struct Opening {
    revision: u64,
    /// Remember the database and schema when they turn out to work.
    saves_catalog: bool,
}

/// What a new connection reports about itself.
struct Opened {
    active: Active,
    password: Option<Zeroizing<String>>,
    databases: Vec<String>,
    schemas: Vec<String>,
    current_schema: Option<String>,
    server_version: String,
    latency_ms: u64,
}

async fn open(
    config: ConnectionConfig,
    password: Option<Zeroizing<String>>,
    logger: crate::state::RawQueryLogger,
) -> anyhow::Result<Opened> {
    crate::sql_highlighting::register_dialect_languages();
    let driver = engine::open(&config, password.clone(), true, logger).await?;
    let ping_started = Instant::now();
    let server = driver.ping().await?;
    let latency_ms = ping_started.elapsed().as_millis() as u64;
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
                "Cannot switch to schema {expected}. Check the name and permissions"
            )
        );
    }
    Ok(Opened {
        active: Active { config, driver },
        password,
        databases,
        schemas,
        current_schema,
        server_version: server.version,
        latency_ms,
    })
}

/// Find and switch sessions.
impl Workspace {
    /// The open connections, the one in front first.
    pub(super) fn open_sessions(&self) -> impl Iterator<Item = &Session> {
        iter::once(&self.session)
            .chain(self.parked.values())
            .filter(|session| session.active.is_some())
    }

    pub(super) fn open_sessions_mut(&mut self) -> impl Iterator<Item = &mut Session> {
        iter::once(&mut self.session)
            .chain(self.parked.values_mut())
            .filter(|session| session.active.is_some())
    }

    pub(super) fn session_for(&self, id: &str) -> Option<&Session> {
        self.open_sessions()
            .find(|session| session.id() == Some(id))
    }

    pub(super) fn is_opening(&self, id: &str) -> bool {
        self.opening.contains_key(id)
    }

    /// Runs `act` with the session of this connection in front, and then restores the front. Work
    /// that ends in the background uses this to reach its own connection and no other.
    pub(super) fn in_connection<R>(
        &mut self,
        id: &str,
        act: impl FnOnce(&mut Self) -> R,
    ) -> Option<R> {
        if self.session.id() == Some(id) {
            return Some(act(self));
        }
        let session = self.parked.remove(id)?;
        let front = mem::replace(&mut self.session, session);
        let result = act(self);
        let session = mem::replace(&mut self.session, front);
        self.parked.insert(id.to_owned(), session);
        Some(result)
    }

    /// Like [`Self::in_connection`], but only while this very driver is still open.
    pub(super) fn in_session<R>(
        &mut self,
        driver: &Arc<dyn DatabaseDriver>,
        act: impl FnOnce(&mut Self) -> R,
    ) -> Option<R> {
        let id = self
            .open_sessions()
            .find(|session| session.uses(driver))?
            .id()?
            .to_owned();
        self.in_connection(&id, act)
    }

    /// The configuration of the connection that the selected tab belongs to, open or not.
    pub(super) fn shown_connection(&self) -> Option<&ConnectionConfig> {
        self.session
            .active
            .as_ref()
            .map(|active| &active.config)
            .or_else(|| {
                let id = self.query_tabs.get(self.active_tab_index)?.connection()?;
                self.configs.iter().find(|config| config.id == id)
            })
    }

    /// Whether commands for the selected tab reach the connection of that tab.
    pub(super) fn tab_is_on_session(&self) -> bool {
        self.query_tabs
            .get(self.active_tab_index)
            .and_then(QueryTab::connection)
            .is_none_or(|id| self.session.id() == Some(id))
    }

    /// Why another connection cannot come to the front now. These operations end in the selected
    /// tab or in a dialog, and both act on the connection in front.
    pub(super) fn switch_blocker(&self) -> Option<&'static str> {
        if self.has_grid_drafts() || self.editing_cell.is_some() {
            Some(tr("请先提交或放弃表格修改"))
        } else if self.is_importing
            || (self.session.is_running && self.session.running_editor.is_none())
        {
            Some(tr("请等待当前操作完成"))
        } else {
            None
        }
    }

    /// Brings a connection to the front and parks the previous one. The front is empty while the
    /// connection is not open, so that nothing runs on a connection that the tab does not show.
    pub(super) fn bring_to_front(&mut self, id: &str) {
        if self.session.id() == Some(id) {
            return;
        }
        let next = self.parked.remove(id).unwrap_or_default();
        let previous = mem::replace(&mut self.session, next);
        if let Some(id) = previous.id().map(str::to_owned) {
            self.parked.insert(id, previous);
        }
        self.object_cursor = None;
    }

    /// Brings a connection to the front for another tab. The table selected on the previous one
    /// means nothing here, even when this database has a table with the same name.
    pub(super) fn switch_connection(&mut self, id: &str) {
        if self.session.id() == Some(id) {
            return;
        }
        self.bring_to_front(id);
        for revision in [&self.structure_request_revision, &self.er_diagram_revision] {
            revision.fetch_add(1, Ordering::Relaxed);
        }
        *self.schema.lock() = None;
        *self.er_diagram.lock() = None;
        *self.selected_table.lock() = None;
        self.selected_table_is_view = false;
    }

    /// Returns to the connection of the selected tab after a tool brought its own to the front.
    pub(super) fn follow_selected_tab(&mut self) {
        if let Some(id) = self
            .query_tabs
            .get(self.active_tab_index)
            .and_then(QueryTab::connection)
            .map(str::to_owned)
        {
            self.bring_to_front(&id);
        }
    }

    /// Gives an SQL tab a connection. Results of another connection leave the tab.
    pub(super) fn bind_tab(&mut self, index: usize, id: &str, cx: &mut Context<Self>) {
        let Some(tab) = self.query_tabs.get_mut(index).filter(|tab| tab.is_sql()) else {
            return;
        };
        if tab.connection.as_deref() != Some(id) {
            tab.detach_catalog(cx);
            if tab.connection.is_some() {
                *tab.results.lock() = tab.presentation.with_pins(Vec::new());
                tab.output.lock().clear();
                *tab.execution_plan.lock() = None;
                tab.presentation.batch = None;
                tab.presentation.comparison = None;
                tab.presentation.source = None;
                tab.presentation.selection = None;
                tab.selected_result = 0;
                if index == self.active_tab_index {
                    self.selected_result = 0;
                }
            }
            // An open assistant belongs to the old connection.
            tab.ai = Default::default();
            tab.connection = Some(id.to_owned());
            tab.panel.update(cx, |panel, cx| {
                panel.connection = Some(id.to_owned());
                cx.emit(PanelEvent::LayoutChanged);
                cx.notify();
            });
        }
        self.attach_editor(index, cx);
        if index == self.active_tab_index {
            self.analyze_editor(cx);
        }
    }

    /// Moves the selected SQL tab to another connection and opens that one if needed.
    pub(super) fn move_tab_to_connection(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = self.active_tab_index;
        let Some(tab) = self.query_tabs.get(index).filter(|tab| tab.is_sql()) else {
            return;
        };
        let editor = tab.state.entity_id();
        let running = self
            .open_sessions()
            .any(|session| session.running_editor == Some(editor));
        let blocker = if running {
            Some(tr("请等待当前操作完成"))
        } else {
            self.switch_blocker()
        };
        if let Some(reason) = blocker {
            *self.notice.lock() = reason.into();
            cx.notify();
            return;
        }
        self.bind_tab(index, id, cx);
        self.bring_to_front(id);
        if self.session.active.is_none()
            && let Some(position) = self.configs.iter().position(|config| config.id == id)
        {
            self.connect(position, cx);
        }
        self.focus_editor(window, cx);
        cx.notify();
    }

    fn focus_editor(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = &self.input {
            window.focus(input.read(cx).presentation().focus_handle(), cx);
        }
    }

    /// Connects the completion and the syntax colors of an editor to the session of its tab.
    fn attach_editor(&self, index: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.query_tabs.get(index) else {
            return;
        };
        let Some(session) = tab.connection().and_then(|id| self.session_for(id)) else {
            return;
        };
        let provider = session.completion_provider.clone();
        let language = session.language();
        tab.state.update(cx, |editor, cx| {
            provider.attach(editor);
            editor.set_highlighter(language, cx);
        });
    }

    /// Shows the wanted connection once it is open: the selected tab if it fits, else the last
    /// tab of that connection, else a new query.
    pub(super) fn show_wanted_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_overlay()
            || self
                .wanted_connection
                .as_ref()
                .is_none_or(|id| self.is_opening(id))
        {
            return;
        }
        let Some(id) = self.wanted_connection.take() else {
            return;
        };
        let Some(config) = self
            .session_for(&id)
            .and_then(|session| session.active.as_ref())
            .map(|active| active.config.clone())
        else {
            return;
        };
        if self.session.id() != Some(id.as_str())
            && let Some(reason) = self.switch_blocker()
        {
            *self.notice.lock() = reason.into();
            cx.notify();
            return;
        }
        let belongs = |tab: &QueryTab| match tab.object() {
            Some((source, _)) => source.matches(&config),
            None => tab.connection() == Some(id.as_str()),
        };
        // Never put the sample query in front of a live database.
        let is_free = |tab: &QueryTab, cx: &App| {
            tab.is_sql()
                && tab.connection.is_none()
                && (config.is_demo || !is_starter_sql(&tab.state.read(cx).value()))
        };
        let index = self
            .query_tabs
            .get(self.active_tab_index)
            .is_some_and(|tab| tab.is_welcome || belongs(tab) || is_free(tab, cx))
            .then_some(self.active_tab_index)
            .or_else(|| self.query_tabs.iter().rposition(belongs))
            .or_else(|| {
                self.query_tabs.iter().rposition(|tab| {
                    is_free(tab, cx) && tab.state.read(cx).value().trim().is_empty()
                })
            });
        match index {
            Some(index) => {
                if self.query_tabs[index].is_sql() {
                    self.bind_tab(index, &id, cx);
                }
                self.select_tab(index, window, cx);
                self.bring_to_front(&id);
            }
            None => {
                self.capture_active_grid_session(cx);
                self.switch_connection(&id);
                self.new_query_tab(window, cx);
            }
        }
        if mem::take(&mut self.session.is_new)
            && config.is_demo
            && self
                .input
                .as_ref()
                .is_some_and(|editor| is_starter_sql(&editor.read(cx).value()))
        {
            self.run_query(cx, starter_sql().to_owned(), QueryIntent::Editor, false);
        }
        cx.notify();
    }
}

/// Connect and disconnect.
impl Workspace {
    /// Shows an open connection, or opens it.
    pub(super) fn connect(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(config) = self.configs.get(index).cloned() else {
            *self.notice.lock() = tr("该连接已被移除").into();
            cx.notify();
            return;
        };
        if self.session_for(&config.id).is_some() || self.is_opening(&config.id) {
            if self.session.id() != Some(config.id.as_str())
                && let Some(reason) = self.switch_blocker()
            {
                *self.notice.lock() = reason.into();
            } else {
                self.wanted_connection = Some(config.id);
            }
            cx.notify();
            return;
        }
        self.connect_config(config, cx);
    }

    pub(super) fn connect_config(&mut self, config: ConnectionConfig, cx: &mut Context<Self>) {
        self.connect_using(config, None, cx);
    }

    /// Opens a connection, or opens it again with other settings. The connections that are already
    /// open stay as they are, also when this one fails.
    pub(super) fn connect_using(
        &mut self,
        config: ConnectionConfig,
        password: Option<Zeroizing<String>>,
        cx: &mut Context<Self>,
    ) {
        self.start_opening(config, password, false, cx);
    }

    fn start_opening(
        &mut self,
        config: ConnectionConfig,
        password: Option<Zeroizing<String>>,
        saves_catalog: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(reason) = self.switch_blocker() {
            *self.notice.lock() = reason.into();
            cx.notify();
            return;
        }
        if !self.may_close(&config.id, cx) {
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
        let id = config.id.clone();
        let retry = config.clone();
        let temporary = password.is_some();
        self.connection_revision += 1;
        let revision = self.connection_revision;
        self.opening.insert(
            id.clone(),
            Opening {
                revision,
                saves_catalog,
            },
        );
        self.connection_errors.remove(&id);
        self.wanted_connection = Some(id.clone());
        *self.notice.lock() = tf!("正在连接 {}…", "Connecting to {}…", config.name);
        cx.notify();
        let runtime = self.runtime.clone();
        let logger = self.state.raw_query_logger(config.name.clone());
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(open(config, password, logger))
                .await
                .and_then(|result| result);
            let _ = this.update(cx, |workspace, cx| {
                let Some(opening) =
                    workspace
                        .opening
                        .remove_entry(&id)
                        .and_then(|(id, opening)| {
                            if opening.revision == revision {
                                return Some(opening);
                            }
                            workspace.opening.insert(id, opening);
                            None
                        })
                else {
                    return;
                };
                match result {
                    Ok(opened) => workspace.admit(opened, opening.saves_catalog, cx),
                    Err(error) => {
                        let ask = !temporary && error.is::<::keyring::Error>();
                        workspace.report_failed_connection(&retry, &error);
                        if ask {
                            workspace.prompt_login(retry, true, false, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn report_failed_connection(&mut self, config: &ConnectionConfig, error: &anyhow::Error) {
        let message = error_text(error);
        *self.notice.lock() = tf!(
            "连接失败 · {} · {message}",
            "Connection failed · {} · {message}",
            config.name
        );
        self.connection_errors.insert(config.id.clone(), message);
        if self.wanted_connection.as_deref() == Some(config.id.as_str()) {
            // Return to the selected tab, whose connection may have reopened meanwhile.
            self.wanted_connection = self
                .query_tabs
                .get(self.active_tab_index)
                .and_then(QueryTab::connection)
                .map(str::to_owned);
        }
    }

    /// Adds a connection that has just opened. It replaces an older session of the same connection.
    fn admit(&mut self, opened: Opened, saves_catalog: bool, cx: &mut Context<Self>) {
        let Opened {
            mut active,
            password,
            databases,
            schemas,
            current_schema,
            server_version,
            latency_ms,
        } = opened;
        let id = active.config.id.clone();
        // The older session may have become busy in the meantime. Its work is worth more.
        if !self.may_close(&id, cx) {
            return;
        }
        self.retire(&id, cx);
        if saves_catalog {
            self.save_catalog_choice(&active.config, cx);
        }
        *self.notice.lock() = tf!("已连接 · {}", "Connected · {}", active.config.name);
        if active.config.kind.info().switches_schema() && active.config.schema.is_none() {
            self.resolve_default_schema(&active.config, current_schema.as_deref(), cx);
            active.config.schema.clone_from(&current_schema);
        }
        let session = Session {
            session_password: password,
            databases,
            schemas,
            active_schema: current_schema,
            connection_server_version: Some(server_version),
            connection_latency_ms: Some(latency_ms),
            tables_expanded: true,
            is_new: true,
            active: Some(active),
            ..Session::default()
        };
        if let Some(active) = &session.active {
            session
                .completion_provider
                .set_kind(active.dialect().clone());
        }
        self.parked.insert(id.clone(), session);
        for index in 0..self.query_tabs.len() {
            if self.query_tabs[index].connection() == Some(id.as_str()) {
                self.attach_editor(index, cx);
            }
        }
        self.in_connection(&id, |workspace| {
            workspace.load_groups(cx);
            workspace.load_object_category(ObjectCatalogCategory::Tables, cx);
        });
        if self
            .query_tabs
            .get(self.active_tab_index)
            .and_then(QueryTab::connection)
            == Some(id.as_str())
        {
            self.bring_to_front(&id);
            self.wanted_connection.get_or_insert(id);
        }
    }

    /// Keeps the database and schema for the next launch, now that they are known to work.
    fn save_catalog_choice(&mut self, opened: &ConnectionConfig, cx: &mut Context<Self>) {
        let Some(config) = self.configs.iter_mut().find(|c| c.id == opened.id) else {
            return;
        };
        config.database.clone_from(&opened.database);
        config.schema.clone_from(&opened.schema);
        let saved = self
            .configs
            .iter()
            .filter(|config| !config.is_demo)
            .cloned()
            .collect();
        self.persist_connection_configs(
            saved,
            tr("数据库选择未能保存"),
            tr("已保存数据库选择"),
            cx,
        );
    }

    pub(super) fn switch_catalog(
        &mut self,
        database: Option<String>,
        schema: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = &self.session.active else {
            return;
        };
        let Some(config) = self.configs.iter().find(|c| c.id == active.config.id) else {
            return;
        };
        let Some(next) = session::catalog_config(&active.config, config, database, schema) else {
            *self.notice.lock() = tr("连接配置已更改，请先重新连接").into();
            cx.notify();
            return;
        };
        let password = self.session.session_password.clone();
        self.start_opening(next, password, true, cx);
    }

    /// Whether the session of this connection can end now. The notice says why it cannot.
    fn may_close(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        self.in_connection(id, |workspace| {
            workspace.permit_session_change(cx) && workspace.may_drop_session(cx)
        })
        .unwrap_or(true)
    }

    /// Whether nothing is running or waiting to be saved on the session in front.
    fn may_drop_session(&self, cx: &mut Context<Self>) -> bool {
        // Drafts and imports always belong to the selected tab.
        let unsaved = self.tab_is_on_session()
            && (self.has_grid_drafts() || self.editing_cell.is_some() || self.is_importing);
        if unsaved || self.session.is_busy() || self.tools_in_use(cx) {
            *self.notice.lock() = tr("请先完成当前操作，或处理暂存的修改").into();
            cx.notify();
            return false;
        }
        true
    }

    /// Disconnects, unless work would be lost.
    pub(super) fn disconnect(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        if !self.may_close(id, cx) {
            return false;
        }
        if let Some(engine_name) = self
            .in_connection(id, |s| {
                s.session.active.as_ref().map(|a| a.config.kind.info().name)
            })
            .flatten()
        {
            crate::diagnostics::record_breadcrumb(
                crate::diagnostics::BreadcrumbKind::EngineAction(
                    crate::diagnostics::EngineSlug::from_engine_name(engine_name),
                    crate::diagnostics::EngineOp::Disconnect,
                ),
            );
        }
        self.end_connection(id, cx);
        true
    }

    /// Disconnects the connection in front although a transaction is open. The user confirmed it.
    pub(super) fn abandon_connection(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.session.id().map(str::to_owned) else {
            return;
        };
        if self.may_drop_session(cx) {
            self.end_connection(&id, cx);
        }
    }

    fn end_connection(&mut self, id: &str, cx: &mut Context<Self>) {
        self.opening.remove(id);
        self.connection_errors.remove(id);
        if self.wanted_connection.as_deref() == Some(id) {
            self.wanted_connection = None;
        }
        self.retire(id, cx);
        if self
            .query_tabs
            .get(self.active_tab_index)
            .and_then(QueryTab::connection)
            == Some(id)
        {
            self.analyze_editor(cx);
        }
        *self.notice.lock() = tr("已断开连接").into();
        cx.notify();
    }

    /// Lets go of a connection that was removed from the list. Its queries can join another one.
    pub(super) fn forget_connection(&mut self, id: &str, cx: &mut Context<Self>) {
        self.opening.remove(id);
        self.connection_errors.remove(id);
        for tab in &mut self.query_tabs {
            if tab.connection.as_deref() == Some(id) {
                tab.detach_catalog(cx);
                tab.connection = None;
                tab.panel.update(cx, |panel, cx| {
                    panel.connection = None;
                    cx.emit(PanelEvent::LayoutChanged);
                    cx.notify();
                });
            }
        }
    }

    /// Drops the session of a connection and what its tabs show. The tabs stay open.
    fn retire(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.in_connection(id, |s| s.release_tools(cx)).is_none() {
            return;
        }
        let selected = self
            .query_tabs
            .get(self.active_tab_index)
            .is_some_and(|tab| tab.connection() == Some(id));
        for tab in &mut self.query_tabs {
            if tab.connection() == Some(id) {
                tab.detach_catalog(cx);
                tab.forget_results();
            }
        }
        if self.session.id() == Some(id) {
            self.session = Session::default();
            self.object_cursor = None;
        } else {
            self.parked.remove(id);
        }
        if selected {
            self.forget_selected_object();
        }
    }

    /// Clears what the workspace keeps for the object in the selected tab.
    fn forget_selected_object(&mut self) {
        for revision in [
            &self.structure_request_revision,
            &self.er_diagram_revision,
            &self.schema_diff_revision,
            &self.grid_request_revision,
        ] {
            revision.fetch_add(1, Ordering::Relaxed);
        }
        *self.schema.lock() = None;
        *self.er_diagram.lock() = None;
        *self.schema_diffs.lock() = None;
        *self.selected_table.lock() = None;
        self.selected_table_is_view = false;
        self.show_messages = false;
        self.selected_result = 0;
        self.hidden_columns.clear();
        self.frozen_columns.clear();
        self.column_widths.clear();
        self.invalidate_plugin_rows();
        self.grid_total_rows = None;
        self.page_offset = 0;
        self.order_by.clear();
        self.grid_query = false;
        self.grid_sql_preview = None;
        self.completed_table_change = None;
        self.clear_cell_selection();
    }
}

impl QueryTab {
    /// Drops what came from a connection that has closed.
    fn forget_results(&mut self) {
        if let Some(grid) = &mut self.grid_context {
            grid.session.loaded = false;
        }
        self.ai = Default::default();
        self.edit_history.clear();
        self.results.lock().clear();
        self.output.lock().clear();
        *self.execution_plan.lock() = None;
        self.selected_result = 0;
        let view = &mut self.presentation;
        view.schema = None;
        view.selection = None;
        view.messages = false;
        view.batch = None;
        view.pins.clear();
        view.comparison = None;
        view.source = None;
        view.hidden.clear();
        view.widths.clear();
        view.frozen.clear();
        view.horizontal.set_offset(point(px(0.), px(0.)));
        view.vertical.scroll_to_item(0, ScrollStrategy::Top);
    }
}
