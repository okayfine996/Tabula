//! Dock activation, tab lifetimes and per-editor session state.
use gpui_kit::{base::Placement, component::dock::PaneRef};

use super::{studio::host::dock, *};
use crate::i18n::{tf, tr};

/// How many closed queries can be opened again, enough for closing many tabs at once.
const CLOSED_QUERIES: usize = 50;

/// A closed query that can be opened again.
pub(super) struct ClosedQuery {
    sql: String,
    path: Option<std::path::PathBuf>,
    connection: Option<String>,
}

impl Workspace {
    pub(super) fn activate_query_tab(&mut self, index: usize) {
        if index >= self.query_tabs.len() {
            return;
        }
        let changed = self.active_tab_index != index;
        if changed {
            let selection = self.take_grid_selection();
            if let Some(current) = self.query_tabs.get_mut(self.active_tab_index) {
                current.selected_result = self.selected_result;
                current.presentation.selection = selection;
            }
            self.clear_grid_inspector_selection();
        }
        self.active_tab_index = index;
        if let Some(tab) = self.query_tabs.get(index).filter(|tab| !tab.is_welcome) {
            self.visits.record(tab.state.entity_id());
        }
        let (state, results, output, execution_plan, selected_result) = {
            let tab = &self.query_tabs[index];
            (
                tab.state.clone(),
                tab.results.clone(),
                tab.output.clone(),
                tab.execution_plan.clone(),
                tab.selected_result,
            )
        };
        let view = &self.query_tabs[index].presentation;
        self.grid_horizontal_scroll = view.horizontal.clone();
        self.grid_vertical_scroll = view.vertical.clone();
        self.input = Some(state);
        self.results = results;
        self.output = output;
        self.execution_plan = execution_plan;
        if changed {
            self.show_messages = view.messages;
            self.selected_result = selected_result;
            self.grid_query = false;
        } else if let Some(current) = self.query_tabs.get_mut(index) {
            current.selected_result = self.selected_result;
        }
    }

    pub(super) fn clear_grid_inspector_selection(&mut self) {
        self.clear_cell_selection();
        self.frozen_columns.clear();
    }

    pub(super) fn clear_cell_selection(&mut self) {
        self.selected_cell = None;
        self.selected_grid_anchor = None;
        self.grid_drag = None;
        self.selected_grid_range = None;
        self.editing_cell = None;
    }

    pub(super) fn create_query_panel(
        &self,
        title: String,
        editor: Entity<EditorState>,
        grid_context: Option<GridTabContext>,
        structure_context: Option<ObjectTabContext>,
        cx: &mut Context<Self>,
    ) -> Entity<SqlEditorDockPanel> {
        let source = cx.entity();
        let workspace = source.downgrade();
        let is_query = grid_context.is_none() && structure_context.is_none() && title != "Welcome";
        // An editor can change while another document has focus, for example
        // when an edit is applied from the other side of a split.
        let draft_changes = is_query.then(|| {
            cx.subscribe(&editor, |s, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    s.draft_changed(input.entity_id(), cx);
                }
            })
        });
        cx.new(|cx| {
            // Dock panels have their own render cache. Invalidate on changes from
            // asynchronous database work as well as local pointer events.
            cx.observe(&source, |_, _, cx| cx.notify()).detach();
            let cursor_status = is_query
                .then(|| cx.new(|cx| workbench::CursorStatus::new(workspace.clone(), &editor, cx)));
            SqlEditorDockPanel {
                cursor_status,
                panel_size: None,
                group_tab_count: 1,
                visible_peer: None,
                _group_changes: None,
                _draft_changes: draft_changes,
                saved_query: None,
                script_path: None,
                connection: None,
                title,
                grid_context,
                structure_context,
                editor,
                workspace,
                focus_handle: cx.focus_handle(),
            }
        })
    }

    fn new_grid_tab_context(
        &self,
        config: &ConnectionConfig,
        table: String,
        is_view: bool,
    ) -> GridTabContext {
        GridTabContext {
            source: TabSource::new(config),
            table,
            is_view,
            session: GridTabSession {
                page_size: self.page_size,
                estimated_count: self.estimated_count,
                ..Default::default()
            },
        }
    }

    pub(super) fn capture_active_grid_session(&mut self, cx: &Context<Self>) {
        if self
            .query_tabs
            .get(self.active_tab_index)
            .zip(self.input.as_ref())
            .is_none_or(|(tab, input)| tab.state.entity_id() != input.entity_id())
        {
            return;
        }
        let Some(tab) = self.query_tabs.get_mut(self.active_tab_index) else {
            return;
        };
        tab.presentation.hidden = self.hidden_columns.clone();
        tab.presentation.frozen = self.frozen_columns.clone();
        tab.presentation.widths = self.column_widths.clone();
        tab.presentation.messages = self.show_messages;
        if tab.structure_context.is_some() {
            tab.presentation.schema = self.schema.lock().clone();
        }
        let Some(context) = &mut tab.grid_context else {
            return;
        };
        if self
            .session
            .active
            .as_ref()
            .is_none_or(|a| !context.source.matches(&a.config))
        {
            return;
        }
        context.session = GridTabSession {
            awaiting_refresh: context.session.awaiting_refresh,
            page_size: self.page_size,
            loaded: self.grid_query,
            page_offset: self.page_offset,
            grid_total_rows: self.grid_total_rows,
            grid_has_more: self.grid_has_more,
            estimated_count: self.estimated_count,
            order_by: self.order_by.clone(),
            hidden_columns: self.hidden_columns.clone(),
            column_widths: self.column_widths.clone(),
            frozen_columns: self.frozen_columns.clone(),
            filter: self.fields.filter.read(cx).value().to_string(),
            visual_conditions: self.visual_conditions.clone(),
            condition_column: self.condition_column.clone(),
            condition_operator: self.condition_operator,
        };
    }

    fn capture_active_structure_tab(&mut self) {
        let Some(tab) = self.query_tabs.get_mut(self.active_tab_index) else {
            return;
        };
        if let Some(context) = &mut tab.structure_context {
            context.structure_tab = self.structure_tab;
        }
    }

    fn activation_blocker(&self, tab: &QueryTab) -> Option<&'static str> {
        let leaves_drafts = self.editing_cell.is_some()
            || (self.has_grid_drafts()
                && tab.object().is_some_and(|(source, table)| {
                    self.selected_table.lock().as_deref() != Some(table)
                        || self
                            .session
                            .active
                            .as_ref()
                            .is_none_or(|a| !source.matches(&a.config))
                }));
        if leaves_drafts {
            Some(tr("请先处理当前表格的修改，再切换到其他表"))
        } else if tab
            .connection()
            .is_some_and(|id| self.session.id() != Some(id))
        {
            self.switch_blocker()
        } else {
            None
        }
    }

    pub(super) fn activate_dock_tab(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.query_tabs.get(index) else {
            return;
        };
        let grid_context = tab.grid_context.clone();
        let structure_context = tab.structure_context.clone();
        let selected_result = tab.selected_result;
        let same_editor_active = self
            .input
            .as_ref()
            .is_some_and(|input| input.entity_id() == tab.state.entity_id());
        let connection = tab.connection().map(str::to_owned);
        let changes_connection = connection
            .as_deref()
            .is_some_and(|id| self.session.id() != Some(id));
        let already_active = same_editor_active
            && !(changes_connection
                && (self.session.active.is_some()
                    || connection
                        .as_deref()
                        .is_some_and(|id| self.session_for(id).is_some())))
            && grid_context.as_ref().is_none_or(|context| {
                self.session
                    .active
                    .as_ref()
                    .is_some_and(|active| context.source.matches(&active.config))
                    && self.selected_table.lock().as_deref() == Some(context.table.as_str())
            })
            && structure_context.as_ref().is_none_or(|context| {
                self.session
                    .active
                    .as_ref()
                    .is_some_and(|active| context.source.matches(&active.config))
                    && self.selected_table.lock().as_deref() == Some(context.table.as_str())
            });
        if already_active {
            return;
        }

        if let Some(reason) = self.activation_blocker(tab) {
            *self.notice.lock() = reason.into();
            if let (Some(area), Some(current)) = (
                self.dock_area.clone(),
                self.query_tabs.get(self.active_tab_index),
            ) {
                let panel_id = PanelId::from(current.panel.entity_id());
                window.defer(cx, move |window, app| {
                    area.update(app, |area, cx| area.select_panel(panel_id, window, cx));
                });
            }
            cx.notify();
            return;
        }

        self.remember_location(cx);
        self.capture_active_grid_session(cx);
        self.capture_active_structure_tab();
        match &connection {
            Some(id) => self.switch_connection(id),
            // An unbound query joins the connection in front, except for the sample query, which
            // only runs on the sample store.
            None => {
                if let Some(active) = &self.session.active
                    && (active.config.is_demo
                        || !crate::db::demo::is_starter_sql(
                            &self.query_tabs[index].state.read(cx).value(),
                        ))
                {
                    let id = active.config.id.clone();
                    self.bind_tab(index, &id, cx);
                }
            }
        }
        self.activate_query_tab(index);
        self.selected_result = selected_result;
        if let Some(tab) = self.query_tabs.get_mut(index) {
            tab.selected_result = selected_result;
        }
        self.grid_request_revision.fetch_add(1, Ordering::Relaxed);
        self.structure_request_revision
            .fetch_add(1, Ordering::Relaxed);
        self.schema_diff_revision.fetch_add(1, Ordering::Relaxed);
        self.clear_grid_inspector_selection();
        self.grid_conditions_open = false;
        self.condition_incomplete = false;
        let view = &self.query_tabs[index].presentation;
        self.hidden_columns = view.hidden.clone();
        self.column_widths = view.widths.clone();
        self.frozen_columns = view.frozen.clone();
        if let Some(handle) = &self.workspace_focus {
            window.focus(handle, cx);
        }
        if self.query_tabs[index].is_sql() {
            self.restore_grid_selection();
            self.analyze_editor(cx);
            window.focus(
                self.query_tabs[index]
                    .state
                    .read(cx)
                    .presentation()
                    .focus_handle(),
                cx,
            );
        }
        let Some(context) = grid_context else {
            self.grid_query = false;
            if let Some(context) = structure_context {
                let connection_matches = self
                    .session
                    .active
                    .as_ref()
                    .is_some_and(|active| context.source.matches(&active.config));
                if !connection_matches {
                    *self.selected_table.lock() = None;
                    *self.notice.lock() = tr("重新连接后即可查看表结构").into();
                    cx.notify();
                    return;
                }
                let changed_table =
                    self.selected_table.lock().as_deref() != Some(context.table.as_str());
                *self.selected_table.lock() = Some(context.table.clone());
                self.selected_table_is_view = context.is_view;
                if changed_table {
                    *self.schema.lock() = None;
                }
                self.load_structure(cx);
                self.structure_tab = context.structure_tab;
                self.diagram_focus = Some(context.table.clone());
                if self.structure_tab == 4 && self.er_diagram.lock().is_none() {
                    self.generate_er_diagram(cx);
                }
            }
            cx.notify();
            return;
        };

        let connection_matches = self
            .session
            .active
            .as_ref()
            .is_some_and(|active| context.source.matches(&active.config));
        if !connection_matches {
            *self.selected_table.lock() = None;
            self.grid_query = false;
            *self.notice.lock() = tr("重新连接后即可浏览表数据").into();
            cx.notify();
            return;
        }

        *self.selected_table.lock() = Some(context.table.clone());
        self.selected_table_is_view = context.is_view;
        let session = context.session;
        self.page_offset = session.page_offset;
        self.page_size = session.page_size;
        self.grid_total_rows = session.grid_total_rows;
        self.grid_has_more = session.grid_has_more;
        self.estimated_count = session.estimated_count;
        self.order_by = session.order_by;
        self.hidden_columns = session.hidden_columns;
        self.column_widths = session.column_widths;
        self.frozen_columns = session.frozen_columns;
        self.visual_conditions = session.visual_conditions;
        self.condition_column = session.condition_column;
        self.condition_operator = session.condition_operator;
        {
            let input = &self.fields.filter;
            input.update(cx, |state, cx| state.set_value(session.filter, window, cx));
        }
        if self
            .schema
            .lock()
            .as_ref()
            .is_none_or(|schema| schema.name != context.table)
        {
            *self.schema.lock() = None;
        }
        self.grid_query = session.loaded && self.results.lock().get(self.selected_result).is_some();
        if self.grid_query {
            self.restore_grid_selection();
            if self.selected_grid_range.is_some() {
                window.focus(&self.query_tabs[index].presentation.focus, cx);
            }
            if self.schema.lock().is_none() {
                self.load_structure(cx);
            }
        } else if !session.awaiting_refresh {
            self.apply_filter(cx);
        }
        cx.notify();
    }

    pub(super) fn render_grid_tab(
        &self,
        context: &GridTabContext,
        viewport_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let connection_matches = self
            .session
            .active
            .as_ref()
            .is_some_and(|active| context.source.matches(&active.config));
        let selected_table_matches =
            self.selected_table.lock().as_deref() == Some(context.table.as_str());
        if !connection_matches || !selected_table_matches {
            return self.reconnect_object(&context.source, &context.table, cx);
        }
        self.render_data_grid_dock(viewport_width, window, cx)
    }

    pub(super) fn render_structure_tab(
        &mut self,
        context: &ObjectTabContext,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let connection_matches = self
            .session
            .active
            .as_ref()
            .is_some_and(|active| context.source.matches(&active.config));
        let selected_table_matches =
            self.selected_table.lock().as_deref() == Some(context.table.as_str());
        if !connection_matches || !selected_table_matches {
            return self.reconnect_object(&context.source, &context.table, cx);
        }
        self.render_structure_dock(width, window, cx)
    }

    /// Open beside the current document before retiring the previous preview.
    /// A refused switch, or following a link to an existing tab, leaves it intact.
    pub(super) fn browse_table(
        &mut self,
        table: &str,
        keep: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if keep
            && self
                .query_tabs
                .get(self.active_tab_index)
                .is_some_and(|tab| {
                    tab.grid_context.as_ref().is_some_and(|grid| {
                        grid.table == table
                            && self
                                .session
                                .active
                                .as_ref()
                                .is_some_and(|a| grid.source.matches(&a.config))
                    })
                })
        {
            self.keep_current_table();
            cx.notify();
            return;
        }
        let previous = self.preview_in_group(cx);
        let last = self.query_tabs.last().map(|tab| tab.state.entity_id());
        self.open_sidebar_table(table, window, cx);
        let last_active = self.active_tab_index.saturating_add(1) == self.query_tabs.len();
        let Some(tab) = self.query_tabs.get_mut(self.active_tab_index) else {
            return;
        };
        if tab
            .grid_context
            .as_ref()
            .is_none_or(|grid| grid.table != table)
            || self.input.as_ref() != Some(&tab.state)
        {
            return;
        }
        if keep {
            tab.presentation.preview = false;
        } else if Some(tab.state.entity_id()) != last && last_active {
            tab.presentation.preview = true;
            if let Some(index) = previous.and_then(|id| self.tab_index(id)) {
                self.close_query_tab(index, window, cx);
            }
        }
        cx.notify();
    }

    fn preview_in_group(&self, cx: &App) -> Option<EntityId> {
        let tree = self
            .dock_area
            .as_ref()?
            .read(cx)
            .layout(DockPlacement::Center)?;
        let active = self.query_tabs.get(self.active_tab_index)?;
        let group = tree.find_panel_node(PanelId::from(active.panel.entity_id()))?;
        self.query_tabs
            .iter()
            .find(|tab| {
                tab.presentation.preview
                    && tab.grid_context.is_some()
                    && tree.find_panel_node(PanelId::from(tab.panel.entity_id())) == Some(group)
                    && !self
                        .open_sessions()
                        .any(|session| session.running_editor == Some(tab.state.entity_id()))
            })
            .map(|tab| tab.state.entity_id())
    }

    pub(super) fn keep_current_table(&mut self) {
        if let Some(tab) = self.query_tabs.get_mut(self.active_tab_index) {
            tab.presentation.preview = false;
        }
    }

    pub(super) fn open_sidebar_table(
        &mut self,
        table: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.is_running || self.is_importing || self.session.export_cancel.is_some() {
            *self.notice.lock() = tr("请等待当前操作完成").into();
            cx.notify();
            return;
        }
        if self.has_grid_drafts() || self.editing_cell.is_some() {
            *self.notice.lock() = tr("请先提交或放弃表格修改").into();
            cx.notify();
            return;
        }
        let Some(active) = self.session.active.as_ref() else {
            *self.notice.lock() = tr("查看表数据前请先连接数据库").into();
            cx.notify();
            return;
        };
        let table = table.to_owned();
        let kind = active.dialect();
        let mut sql = kind.page_statement(&crate::db::PageQueryRequest {
            table: table.clone(),
            schema: None,
            limit: self.page_size,
            offset: 0,
            order_by: Vec::new(),
            where_clause: None,
        });
        if kind.is_sql() {
            sql.push(';');
        }
        self.open_data_grid_tab(&table, sql, window, cx);
    }

    pub(super) fn open_data_grid_tab(
        &mut self,
        table: &str,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = &self.session.active else {
            *self.notice.lock() = tr("查看表数据前请先连接数据库").into();
            cx.notify();
            return;
        };
        let is_view = self.session.object_views.lock().contains(table);
        let context = self.new_grid_tab_context(&active.config, table.to_owned(), is_view);
        if let Some(index) = self.query_tabs.iter().position(|tab| {
            tab.grid_context.as_ref().is_some_and(|existing| {
                existing.source == context.source && existing.table == table
            })
        }) {
            self.select_tab(index, window, cx);
            return;
        }

        if let Some(index) = self.query_tabs.iter().position(|tab| tab.is_welcome) {
            if let (Some(tab), Some(area)) = (self.query_tabs.get(index), self.dock_area.as_ref()) {
                let panel = tab.panel.clone();
                area.update(cx, |area, cx| area.remove_panel(panel, window, cx));
            }
            self.query_tabs.remove(index);
            self.active_tab_index = self.active_tab_index.min(self.query_tabs.len());
            self.input = None;
        }

        let provider = self.session.completion_provider.clone();
        let language = self.session.language();
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language(language)
                .searchable(true)
                .default_value(sql);
            provider.attach(&mut state);
            state
        });
        let title = self.object_title("Data", table);
        let panel = self.create_query_panel(
            title.clone(),
            state.clone(),
            Some(context.clone()),
            None,
            cx,
        );
        let results = Arc::new(Mutex::new(Vec::new()));
        let output = Arc::new(Mutex::new(String::new()));
        let execution_plan = Arc::new(Mutex::new(None));
        self.add_document(
            QueryTab {
                presentation: TabPresentation::new(cx),
                edit_history: Default::default(),
                title,
                is_welcome: false,
                connection: None,
                grid_context: Some(context.clone()),
                structure_context: None,
                state,
                panel,
                results,
                output,
                execution_plan,
                selected_result: 0,
                ai: Default::default(),
            },
            None,
            window,
            cx,
        );
    }

    pub(super) fn open_structure_tab(
        &mut self,
        table: &str,
        is_view: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.is_running || self.is_importing || self.session.export_cancel.is_some() {
            *self.notice.lock() = tr("请等待当前操作完成").into();
            cx.notify();
            return;
        }
        let Some(source) = self
            .session
            .active
            .as_ref()
            .map(|a| TabSource::new(&a.config))
        else {
            *self.notice.lock() = tr("查看表结构前请先连接数据库").into();
            cx.notify();
            return;
        };
        let context = ObjectTabContext {
            source,
            table: table.to_owned(),
            is_view,
            structure_tab: 0,
        };
        if let Some(index) = self.query_tabs.iter().position(|tab| {
            tab.structure_context.as_ref().is_some_and(|existing| {
                existing.source == context.source && existing.table == table
            })
        }) {
            self.select_tab(index, window, cx);
            return;
        }
        if self.has_grid_drafts() || self.editing_cell.is_some() {
            *self.notice.lock() = tr("请先提交或放弃表格修改").into();
            cx.notify();
            return;
        }
        if let Some(index) = self.query_tabs.iter().position(|tab| tab.is_welcome) {
            if let (Some(tab), Some(area)) = (self.query_tabs.get(index), self.dock_area.as_ref()) {
                let panel = tab.panel.clone();
                area.update(cx, |area, cx| area.remove_panel(panel, window, cx));
            }
            self.query_tabs.remove(index);
            self.active_tab_index = self.active_tab_index.min(self.query_tabs.len());
            self.input = None;
        }
        let provider = self.session.completion_provider.clone();
        let language = self.session.language();
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language(language)
                .searchable(true)
                .default_value("");
            provider.attach(&mut state);
            state
        });
        let title = self.object_title("Structure", table);
        let panel = self.create_query_panel(
            title.clone(),
            state.clone(),
            None,
            Some(context.clone()),
            cx,
        );
        self.add_document(
            QueryTab {
                presentation: TabPresentation::new(cx),
                edit_history: Default::default(),
                title,
                is_welcome: false,
                connection: None,
                grid_context: None,
                structure_context: Some(context),
                state,
                panel,
                results: Arc::new(Mutex::new(Vec::new())),
                output: Arc::new(Mutex::new(String::new())),
                execution_plan: Arc::new(Mutex::new(None)),
                selected_result: 0,
                ai: Default::default(),
            },
            None,
            window,
            cx,
        );
    }

    /// Keep tables, structure views and queries in the group that opened them.
    fn add_document(
        &mut self,
        tab: QueryTab,
        placement: Option<Placement>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = placement.map_or(dock::Position::Tab, dock::Position::Split);
        if let Err(error) = dock::place(self, &tab.panel, position, w, cx) {
            *self.notice.lock() = error_text(&error);
            cx.notify();
            return;
        }
        let index = self.query_tabs.len();
        self.query_tabs.push(tab);
        self.select_tab(index, w, cx);
        self.persist_query_drafts(cx);
        cx.notify();
    }

    pub(super) fn new_query_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_query_in(None, window, cx);
    }

    pub(super) fn new_query_in(
        &mut self,
        placement: Option<Placement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editing_cell.is_some() {
            *self.notice.lock() = tr("请先完成单元格编辑").into();
            cx.notify();
            return;
        }
        self.capture_active_grid_session(cx);
        self.capture_active_structure_tab();
        let connection = self.shown_connection().map(|config| config.id.clone());
        if let Some(index) = self.query_tabs.iter().position(|tab| tab.is_welcome) {
            if let (Some(tab), Some(dock_area)) =
                (self.query_tabs.get(index), self.dock_area.as_ref())
            {
                let panel = tab.panel.clone();
                dock_area.update(cx, |area, cx| area.remove_panel(panel, window, cx));
            }
            self.query_tabs.remove(index);
            self.input = None;
        }
        self.next_tab_number += 1;
        let language = self.session.language();
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language(language)
                .searchable(true)
                .default_value("");
            if self.session.active.is_some() {
                self.session.completion_provider.attach(&mut state);
            }
            state
        });
        let title = format!("Query {}", self.next_tab_number);
        let panel = self.create_query_panel(title.clone(), state.clone(), None, None, cx);
        panel.update(cx, |panel, _| panel.connection.clone_from(&connection));
        let results = Arc::new(Mutex::new(Vec::new()));
        let output = Arc::new(Mutex::new(String::new()));
        let execution_plan = Arc::new(Mutex::new(None));
        self.add_document(
            QueryTab {
                presentation: TabPresentation::new(cx),
                edit_history: Default::default(),
                title,
                is_welcome: false,
                connection: connection.clone(),
                grid_context: None,
                structure_context: None,
                state: state.clone(),
                panel,
                results: results.clone(),
                output: output.clone(),
                execution_plan: execution_plan.clone(),
                selected_result: 0,
                ai: Default::default(),
            },
            placement,
            window,
            cx,
        );
        self.palette_open = false;
        self.danger_pending = false;
        self.pending_sql = None;
        self.pending_restore_path = None;
        cx.notify();
    }

    pub(super) fn reopen_query(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.editing_cell.is_some() {
            return;
        }
        let Some(closed) = self.closed_queries.pop() else {
            *self.notice.lock() = tr("没有可以重新打开的查询").into();
            cx.notify();
            return;
        };
        self.open_sql_copy(&closed.sql, w, cx);
        if let Some(id) = closed.connection
            && self.configs.iter().any(|config| config.id == id)
            && self.switch_blocker().is_none()
        {
            self.bind_tab(self.active_tab_index, &id, cx);
            self.bring_to_front(&id);
        }
        if let Some(tab) = self
            .query_tabs
            .get(self.active_tab_index)
            .filter(|t| t.is_sql())
        {
            tab.panel.update(cx, |p, cx| {
                p.script_path = closed.path;
                cx.notify();
            });
        }
        *self.notice.lock() = tr("已恢复关闭的查询").into();
        cx.notify();
    }

    /// Closes every tab but `keep`. A tab with changes to its table stays open and says so.
    pub(super) fn close_tabs_except(
        &mut self,
        keep: Option<EntityId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = keep.and_then(|id| self.tab_index(id)) {
            self.select_tab(index, window, cx);
        }
        // The active tab goes last, so that the others close without being shown first.
        let active = self
            .query_tabs
            .get(self.active_tab_index)
            .map(|tab| tab.state.entity_id());
        let closing = self
            .query_tabs
            .iter()
            .map(|tab| tab.state.entity_id())
            .filter(|id| Some(*id) != keep && Some(*id) != active)
            .chain(active.filter(|id| Some(*id) != keep))
            .collect::<Vec<_>>();
        for id in closing {
            if let Some(index) = self.tab_index(id) {
                self.close_query_tab(index, window, cx);
            }
        }
    }

    /// The place of the tab with the editor `id`.
    pub(super) fn tab_index(&self, id: EntityId) -> Option<usize> {
        self.query_tabs
            .iter()
            .position(|tab| tab.state.entity_id() == id)
    }

    /// Follow the dock's own selection after a close. Creation order is unrelated
    /// to display order after a split or drag. Simulate the edit on the layout
    /// alone so a blocked connection switch can still leave the editor in place.
    fn next_document(&self, closing: &QueryTab, cx: &App) -> Option<&QueryTab> {
        let mut tree = self
            .dock_area
            .as_ref()?
            .read(cx)
            .layout(DockPlacement::Center)?
            .clone();
        let panel = PanelId::from(closing.panel.entity_id());
        let group = tree.find_panel_node(panel)?;
        let groups = tree.node_ids();
        let origin = groups.iter().position(|id| *id == group)?;
        let _ = tree.remove_panel(panel);
        let (earlier, current_and_later) = groups.split_at(origin);
        current_and_later
            .iter()
            .chain(earlier.iter().rev())
            .find_map(|id| {
                let PaneRef::Tabs { panels, active_ix } = tree.find_node(*id)?.kind() else {
                    return None;
                };
                let selected = *panels.get(active_ix)?;
                self.query_tabs
                    .iter()
                    .find(|tab| PanelId::from(tab.panel.entity_id()) == selected)
            })
    }

    pub(super) fn close_query_tab(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(closing) = self.query_tabs.get(index) else {
            return;
        };
        if closing.is_welcome {
            return;
        }
        if (self.has_grid_drafts() || self.editing_cell.is_some())
            && self
                .query_tabs
                .get(index)
                .and_then(QueryTab::object)
                .is_some_and(|(source, table)| {
                    self.selected_table.lock().as_deref() == Some(table)
                        && self
                            .session
                            .active
                            .as_ref()
                            .is_some_and(|a| source.matches(&a.config))
                })
        {
            *self.notice.lock() = tr("请先提交或放弃表格修改").into();
            cx.notify();
            return;
        }
        let next = if index == self.active_tab_index && self.query_tabs.len() > 1 {
            let candidate = self.next_document(closing, cx).or_else(|| {
                self.query_tabs
                    .get(index.saturating_add(1))
                    .or_else(|| self.query_tabs.get(index.saturating_sub(1)))
            });
            let Some(candidate) = candidate else {
                return;
            };
            if let Some(reason) = self.activation_blocker(candidate) {
                *self.notice.lock() = reason.into();
                cx.notify();
                return;
            }
            Some(candidate.state.entity_id())
        } else {
            None
        };
        let editor = closing.state.entity_id();
        self.visits.forget(editor);
        if self.find_editor == Some(editor) {
            self.find_editor = None;
            self.clear_found(cx);
        }
        if let Some(cancel) = self
            .open_sessions()
            .find(|session| session.running_editor == Some(editor))
            .and_then(|session| session.query_cancel.as_ref())
        {
            cancel.cancel();
            *self.notice.lock() = tr("正在取消查询…").into();
        }
        if let Some(tab) = self.query_tabs.get(index).filter(|t| t.is_sql()) {
            let sql = tab.state.read(cx).value().to_string();
            if !sql.trim().is_empty() {
                self.closed_queries.push(ClosedQuery {
                    sql,
                    path: tab.panel.read(cx).script_path.clone(),
                    connection: tab.connection.clone(),
                });
                if self.closed_queries.len() > CLOSED_QUERIES {
                    self.closed_queries.remove(0);
                }
            }
        }
        if index == self.active_tab_index {
            self.clear_grid_inspector_selection();
        }
        if self.query_tabs.len() <= 1 {
            let Some(tab) = self.query_tabs.get_mut(index) else {
                return;
            };
            let editor = tab.state.clone();
            editor.update(cx, |state, cx| state.set_value("", window, cx));
            if let (Some(dock_area), Some(old_tab)) =
                (self.dock_area.as_ref(), self.query_tabs.get(index))
            {
                let panel = old_tab.panel.clone();
                dock_area.update(cx, |area, cx| area.remove_panel(panel, window, cx));
            }
            let panel = self.create_query_panel("Welcome".into(), editor.clone(), None, None, cx);
            if let Some(dock_area) = self.dock_area.as_ref() {
                dock_area.update(cx, |area, cx| {
                    area.add_panel_view(
                        panel_handle(panel.clone()),
                        DockPlacement::Center,
                        None,
                        window,
                        cx,
                    );
                });
            }
            let mut cleared_cells = 0;
            if let Some(tab) = self.query_tabs.get_mut(index) {
                tab.title = "Welcome".into();
                tab.is_welcome = true;
                tab.connection = None;
                tab.edit_history.clear();
                tab.grid_context = None;
                tab.structure_context = None;
                tab.state = editor.clone();
                tab.panel = panel;
                cleared_cells = clear_query_result_sets(&tab.results);
                *tab.output.lock() = String::new();
                *tab.execution_plan.lock() = None;
                tab.selected_result = 0;
                tab.presentation = TabPresentation::new(cx);
            }
            if cleared_cells >= 200_000 {
                self.schedule_heap_reclamation();
            }
            self.selected_result = 0;
            self.grid_query = false;
            self.input = Some(editor);
            self.persist_query_drafts(cx);
            cx.notify();
            return;
        }
        if let (Some(tab), Some(dock_area)) = (self.query_tabs.get(index), self.dock_area.as_ref())
        {
            let panel = tab.panel.clone();
            dock_area.update(cx, |area, cx| area.remove_panel(panel, window, cx));
        }
        let cleared_cells = if let Some(tab) = self.query_tabs.get(index) {
            clear_query_result_sets(&tab.results)
        } else {
            0
        };
        if cleared_cells >= 200_000 {
            self.schedule_heap_reclamation();
        }
        self.query_tabs.remove(index);
        if index == self.active_tab_index {
            // Neither the removed tab's selection nor its grid session belongs
            // to the tab that just shifted into the same slot.
            self.active_tab_index = self.query_tabs.len();
            if let Some(target) = next.and_then(|id| self.tab_index(id)) {
                self.select_tab(target, window, cx);
            }
        } else if index < self.active_tab_index {
            self.active_tab_index -= 1;
        }
        self.persist_query_drafts(cx);
        cx.notify();
    }

    fn schedule_heap_reclamation(&self) {
        #[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
        // Detached best-effort allocator hints only. No tab state is accessed by this task.
        self.runtime.spawn(async {
            for delay_ms in [100, 300, 600] {
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                if tokio::task::spawn_blocking(heap_release::release_free_memory)
                    .await
                    .is_err()
                {
                    tracing::warn!("释放空闲内存的后台任务中断");
                    break;
                }
            }
        });
    }

    pub(super) fn persist_query_drafts(&self, cx: &mut Context<Self>) {
        if self.perf_scroll_config.is_some() {
            return;
        }
        let drafts = self.sql_drafts(cx);
        let revision = self.draft_revision.fetch_add(1, Ordering::Relaxed) + 1;
        let latest_revision = self.draft_revision.clone();
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || {
                    crate::config::settings::save_drafts_if_current(
                        &drafts,
                        revision,
                        &latest_revision,
                    )
                })
                .await;
            if let Err(error) = result {
                let _ = this.update(cx, |workspace, cx| {
                    *workspace.notice.lock() = tf!(
                        "保存 SQL 草稿失败 · {error}",
                        "Could not save the SQL draft · {error}"
                    );
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn save_named_snippet(
        &mut self,
        name: String,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = name.trim().to_owned();
        if name.is_empty() || sql.trim().is_empty() {
            *self.notice.lock() = tr("请填写片段名称和 SQL 内容").into();
            cx.notify();
            return;
        }
        let state = self.state.clone();
        let runtime = self.runtime.clone();
        let revision = self.history_load_revision.clone();
        let notice = self.notice.clone();
        let save_name = name.clone();
        let save_sql = sql;
        cx.spawn_in(window, async move |this, cx| {
            let result = runtime
                .run_blocking(move || state.save_snippet(&save_name, &save_sql))
                .await;
            let _ = this.update_in(cx, |workspace, window, cx| {
                match result {
                    Ok(()) => {
                        workspace.fields.snippet_name.update(cx, |field, cx| {
                            // The field may hold the name of the next snippet by now.
                            if field.value().trim() == name {
                                field.set_value("", window, cx);
                            }
                        });
                        *notice.lock() =
                            tf!("已保存 SQL 片段 · {name}", "SQL snippet saved · {name}");
                        workspace.requested_history = None;
                        revision.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(error) => {
                        *notice.lock() = tf!(
                            "保存 SQL 片段失败 · {error}",
                            "Could not save the SQL snippet · {error}"
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
