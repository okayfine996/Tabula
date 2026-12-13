use crate::{
    config::{
        connection::{self, ConnectionConfig, DatabaseKind},
        keyring,
    },
    db::{
        DatabaseDriver, QueryResultSet, network::NetworkDriver, schema::TableSchema,
        sqlite::SqliteDriver, value::DbValue,
    },
    export, import,
    runtime::AppRuntime,
    sql_completion::SqlCompletionProvider,
    state::{AppState, HistoryEntry, SqlSnippet},
};
use anyhow::Context as _;
use gpui_kit::StatefulInteractiveElement as _;
use gpui_kit::base::StyledExt;
use gpui_kit::component::dock::{
    BasePanel as DockBasePanel, DockArea, DockAreaState, DockEvent, DockLayout, DockPlacement,
    DockSkin, Panel as DockPanel, PanelEvent, PanelId, PanelInfo, PanelState, TabGroup,
    panel_handle, register_panel,
};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::rc::Rc;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap},
};

gpui_kit::actions!([
    ToggleCommandPalette,
    NewQuery,
    CloseQueryTab,
    ToggleSidebar,
    ToggleInspector,
    ExecuteQuery,
    ExecuteAllQuery,
    CommitGridChanges,
    RefreshObjects,
    StopQuery
]);
struct QueryTab {
    title: String,
    is_welcome: bool,
    grid_context: Option<GridTabContext>,
    structure_context: Option<ObjectTabContext>,
    state: Entity<EditorState>,
    panel: Entity<SqlEditorDockPanel>,
    results: Arc<Mutex<Vec<QueryResultSet>>>,
    output: Arc<Mutex<String>>,
    plan_text: Arc<Mutex<Option<String>>>,
    selected_result: usize,
}

fn clear_query_result_sets(results: &Arc<Mutex<Vec<QueryResultSet>>>) -> usize {
    let mut results = results.lock().unwrap();
    let cell_count = results.iter().fold(0usize, |count, result| {
        count.saturating_add(result.rows.len().saturating_mul(result.columns.len()))
    });
    results.clear();
    cell_count
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct ObjectTabContext {
    connection_id: String,
    table: String,
    is_view: bool,
    structure_tab: usize,
}
#[derive(Clone)]
struct GridTabContext {
    connection_id: String,
    table: String,
    is_view: bool,
    session: GridTabSession,
}
#[derive(Clone)]
struct GridTabSession {
    loaded: bool,
    page_offset: u64,
    grid_total_rows: Option<u64>,
    grid_has_more: bool,
    estimated_count: bool,
    order_by: Vec<(String, bool)>,
    hidden_columns: BTreeSet<String>,
    column_widths: BTreeMap<String, f32>,
    frozen_columns: BTreeSet<String>,
    filter: String,
    visual_conditions: Vec<String>,
    condition_column: Option<String>,
    condition_operator: usize,
}
#[derive(Clone)]
struct PluginCatalogItem {
    id: String,
    name: String,
    version: String,
    manifest: String,
    error: Option<String>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct PluginRowsCacheKey {
    result_sets: usize,
    selected_result: usize,
    columns: usize,
    column_count: usize,
    rows: usize,
    row_count: usize,
}
fn invalidate_plugin_rows_cache(
    cache_key: &mut Option<PluginRowsCacheKey>,
    rows: &crate::plugin_api::SharedRows,
) {
    *cache_key = None;
    rows.lock().unwrap().clear();
}
const CUSTOMIZABLE_SHORTCUTS: &[&str] = &[
    "command_palette",
    "new_query",
    "close_tab",
    "toggle_sidebar",
    "toggle_inspector",
    "execute_query",
    "execute_all",
    "commit_grid",
    "refresh_objects",
    "stop_query",
];

struct SqlEditorDockPanel {
    title: String,
    grid_context: Option<GridTabContext>,
    structure_context: Option<ObjectTabContext>,
    editor: Entity<EditorState>,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
}
#[derive(Clone, Copy)]
enum WorkspaceDockView {
    DataGrid,
    Structure,
}
#[derive(Clone, Copy)]
enum ObjectCatalogCategory {
    Tables,
    Indexes,
    Functions,
}
enum LoadedObjectCategory {
    Tables(Vec<String>, std::collections::BTreeSet<String>),
    Indexes(Vec<String>),
    Functions(Vec<String>),
}
struct WorkspaceViewDockPanel {
    view: WorkspaceDockView,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
}
fn restore_dock_center_layout(state: &PanelState, tabs: &[QueryTab]) -> Option<DockLayout> {
    let panels = tabs
        .iter()
        .map(|tab| (tab.title.clone(), tab.panel.clone()))
        .collect::<HashMap<_, _>>();
    let mut remaining = tabs
        .iter()
        .map(|tab| tab.title.clone())
        .collect::<BTreeSet<_>>();

    fn build(
        state: &PanelState,
        panels: &HashMap<String, Entity<SqlEditorDockPanel>>,
        remaining: &mut BTreeSet<String>,
    ) -> Option<DockLayout> {
        match &state.info {
            PanelInfo::Stack { sizes, axis } => {
                let mut layout = if *axis == 0 {
                    DockLayout::h_split()
                } else {
                    DockLayout::v_split()
                };
                if state.children.is_empty() {
                    return None;
                }
                for (index, child) in state.children.iter().enumerate() {
                    let child_layout = build(child, panels, remaining)?;
                    let size = sizes.get(index).copied().filter(|size| *size > px(0.));
                    layout = layout.child(child_layout, size);
                }
                Some(layout)
            }
            PanelInfo::Tabs { active_index } => {
                let mut layout = DockLayout::tabs();
                if state.children.is_empty() {
                    return None;
                }
                for child in &state.children {
                    let title = match &child.info {
                        PanelInfo::Panel(value) => value.get("title")?.as_str()?.to_owned(),
                        _ => return None,
                    };
                    let panel = panels.get(&title)?;
                    if !remaining.remove(&title) {
                        return None;
                    }
                    layout = layout.panel(panel.clone());
                }
                Some(layout.active_index(*active_index))
            }
            PanelInfo::Panel(value) => {
                let title = value.get("title")?.as_str()?.to_owned();
                let panel = panels.get(&title)?;
                if !remaining.remove(&title) {
                    return None;
                }
                Some(DockLayout::tabs().panel(panel.clone()))
            }
        }
    }

    let layout = build(state, &panels, &mut remaining)?;
    remaining.is_empty().then_some(layout)
}

fn dock_state_has_duplicate_sql_editor_titles(state: &DockAreaState) -> bool {
    fn collect(state: &PanelState, titles: &mut BTreeSet<String>) -> bool {
        if state.panel_name == "sql_editor"
            && let PanelInfo::Panel(info) = &state.info
            && let Some(title) = info.get("title").and_then(serde_json::Value::as_str)
            && !titles.insert(title.to_owned())
        {
            return true;
        }
        state.children.iter().any(|child| collect(child, titles))
    }

    let mut titles = BTreeSet::new();
    collect(&state.center, &mut titles)
        || state
            .left_dock
            .as_ref()
            .is_some_and(|dock| collect(dock.panel(), &mut titles))
        || state
            .right_dock
            .as_ref()
            .is_some_and(|dock| collect(dock.panel(), &mut titles))
        || state
            .bottom_dock
            .as_ref()
            .is_some_and(|dock| collect(dock.panel(), &mut titles))
}

fn collect_saved_object_tabs(
    state: &PanelState,
    tabs: &mut Vec<(String, Option<GridTabContext>, Option<ObjectTabContext>)>,
) {
    if let PanelInfo::Panel(info) = &state.info {
        let title = info.get("title").and_then(serde_json::Value::as_str);
        match info.get("tab_type").and_then(serde_json::Value::as_str) {
            Some("data_grid") => {
                if let (Some(title), Some(context)) = (title, info.get("grid_context")) {
                    if let (Some(connection_id), Some(table)) = (
                        context
                            .get("connection_id")
                            .and_then(serde_json::Value::as_str),
                        context.get("table").and_then(serde_json::Value::as_str),
                    ) {
                        let is_view = context
                            .get("is_view")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false);
                        tabs.push((
                            title.to_owned(),
                            Some(GridTabContext {
                                connection_id: connection_id.to_owned(),
                                table: table.to_owned(),
                                is_view,
                                session: GridTabSession {
                                    loaded: false,
                                    page_offset: 0,
                                    grid_total_rows: None,
                                    grid_has_more: false,
                                    estimated_count: true,
                                    order_by: Vec::new(),
                                    hidden_columns: BTreeSet::new(),
                                    column_widths: BTreeMap::new(),
                                    frozen_columns: BTreeSet::new(),
                                    filter: String::new(),
                                    visual_conditions: Vec::new(),
                                    condition_column: None,
                                    condition_operator: 0,
                                },
                            }),
                            None,
                        ));
                    }
                }
            }
            Some("structure") => {
                if let (Some(title), Some(context)) = (title, info.get("structure_context")) {
                    if let Ok(context) = serde_json::from_value::<ObjectTabContext>(context.clone())
                    {
                        tabs.push((title.to_owned(), None, Some(context)));
                    }
                }
            }
            _ => {}
        }
    }
    for child in &state.children {
        collect_saved_object_tabs(child, tabs);
    }
}

fn saved_object_tabs(
    state: &DockAreaState,
) -> Vec<(String, Option<GridTabContext>, Option<ObjectTabContext>)> {
    let mut tabs = Vec::new();
    collect_saved_object_tabs(&state.center, &mut tabs);
    if let Some(dock) = &state.left_dock {
        collect_saved_object_tabs(dock.panel(), &mut tabs);
    }
    if let Some(dock) = &state.right_dock {
        collect_saved_object_tabs(dock.panel(), &mut tabs);
    }
    if let Some(dock) = &state.bottom_dock {
        collect_saved_object_tabs(dock.panel(), &mut tabs);
    }
    let mut seen = BTreeSet::new();
    tabs.retain(|(title, _, _)| seen.insert(title.clone()));
    tabs
}

fn panel_tree_contains(state: &PanelState, panel_name: &str) -> bool {
    state.panel_name == panel_name
        || state
            .children
            .iter()
            .any(|child| panel_tree_contains(child, panel_name))
}
fn dock_state_contains_panel(state: &DockAreaState, panel_name: &str) -> bool {
    panel_tree_contains(&state.center, panel_name)
        || state
            .left_dock
            .as_ref()
            .is_some_and(|dock| panel_tree_contains(dock.panel(), panel_name))
        || state
            .right_dock
            .as_ref()
            .is_some_and(|dock| panel_tree_contains(dock.panel(), panel_name))
        || state
            .bottom_dock
            .as_ref()
            .is_some_and(|dock| panel_tree_contains(dock.panel(), panel_name))
}
impl DockBasePanel for SqlEditorDockPanel {
    fn panel_name(&self) -> &'static str {
        "sql_editor"
    }
    fn closable(&self, _: &App) -> bool {
        false
    }
    fn dump(&self, _: &App) -> PanelState {
        let mut state = PanelState::new("sql_editor");
        let mut info = serde_json::json!({ "title": self.title });
        if let Some(context) = &self.grid_context {
            info["tab_type"] = "data_grid".into();
            info["grid_context"] = serde_json::json!({
                "connection_id": context.connection_id,
                "table": context.table,
                "is_view": context.is_view,
            });
        }
        if let Some(context) = &self.structure_context {
            info["tab_type"] = "structure".into();
            info["structure_context"] = serde_json::to_value(context).unwrap_or_default();
        }
        state.info = PanelInfo::panel(info);
        state
    }
    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !active {
            return;
        }
        let editor_id = self.editor.entity_id();
        let _ = self.workspace.update(cx, |workspace, cx| {
            if let Some(index) = workspace
                .query_tabs
                .iter()
                .position(|tab| tab.state.entity_id() == editor_id)
            {
                workspace.activate_dock_tab(index, window, cx);
                cx.notify();
            }
        });
    }
}
impl DockPanel for SqlEditorDockPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some(self.title.clone().into())
    }
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().px_2().text_xs().child(self.title.clone())
    }
    fn title_bar(&self, _: &App) -> bool {
        true
    }
    fn zoom_control(&self, _: &App) -> Option<gpui_kit::component::dock::PanelControl> {
        None
    }
}
impl EventEmitter<PanelEvent> for SqlEditorDockPanel {}
impl Focusable for SqlEditorDockPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl Render for SqlEditorDockPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.title == "Welcome" {
            return self
                .workspace
                .update(cx, |workspace, cx| workspace.render_welcome(cx))
                .unwrap_or_else(|_| div().size_full());
        }
        if let Some(grid_context) = self.grid_context.clone() {
            let viewport_width = f32::from(window.viewport_size().width);
            return self
                .workspace
                .update(cx, |workspace, cx| {
                    workspace.render_grid_tab(&grid_context, viewport_width, cx)
                })
                .unwrap_or_else(|_| div().size_full());
        }
        if let Some(structure_context) = self.structure_context.clone() {
            return self
                .workspace
                .update(cx, |workspace, cx| {
                    workspace.render_structure_tab(&structure_context, cx)
                })
                .unwrap_or_else(|_| div().size_full());
        }
        let (font_family, font_size) = self
            .workspace
            .read_with(cx, |workspace, _| {
                (
                    workspace.editor_font_family.clone(),
                    workspace.editor_font_size,
                )
            })
            .unwrap_or_else(|_| ("monospace".into(), 12));
        let editor = self.editor.clone();
        let viewport_width = f32::from(window.viewport_size().width);
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.render_sql_console(editor, font_family, font_size, viewport_width, cx)
            })
            .unwrap_or_else(|_| div().size_full())
    }
}
impl DockBasePanel for WorkspaceViewDockPanel {
    fn panel_name(&self) -> &'static str {
        match self.view {
            WorkspaceDockView::DataGrid => "workspace_data_grid",
            WorkspaceDockView::Structure => "workspace_structure",
        }
    }
    fn closable(&self, _: &App) -> bool {
        false
    }
    fn dump(&self, _: &App) -> PanelState {
        let title = match self.view {
            WorkspaceDockView::DataGrid => "Data Grid",
            WorkspaceDockView::Structure => "Structure",
        };
        let mut state = PanelState::new(self.panel_name());
        state.info = PanelInfo::panel(serde_json::json!({ "title": title }));
        state
    }
    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if !active {
            return;
        }
        let view = self.view;
        let _ = self.workspace.update(cx, |workspace, cx| {
            workspace.center_view = 0;
            match view {
                WorkspaceDockView::DataGrid => workspace.apply_filter(cx),
                WorkspaceDockView::Structure => workspace.load_structure(cx),
            }
            cx.notify();
        });
    }
}
impl DockPanel for WorkspaceViewDockPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some(
            match self.view {
                WorkspaceDockView::DataGrid => "Data Grid",
                WorkspaceDockView::Structure => "Structure",
            }
            .into(),
        )
    }
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().px_2().text_xs().child(match self.view {
            WorkspaceDockView::DataGrid => "Data Grid",
            WorkspaceDockView::Structure => "Structure",
        })
    }
    fn title_bar(&self, _: &App) -> bool {
        true
    }
    fn zoom_control(&self, _: &App) -> Option<gpui_kit::component::dock::PanelControl> {
        None
    }
}
impl EventEmitter<PanelEvent> for WorkspaceViewDockPanel {}
impl Focusable for WorkspaceViewDockPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl Render for WorkspaceViewDockPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = self.view;
        let viewport_width = f32::from(window.viewport_size().width);
        self.workspace
            .update(cx, |workspace, cx| match view {
                WorkspaceDockView::DataGrid => workspace.render_data_grid_dock(viewport_width, cx),
                WorkspaceDockView::Structure => workspace.render_structure_dock(cx),
            })
            .unwrap_or_else(|_| div().size_full())
    }
}
struct RawLogDockPanel {
    state: AppState,
    focus_handle: FocusHandle,
    watch_started: bool,
}
struct CellInspectorDockPanel {
    inspector: Arc<
        Mutex<
            Option<(
                String,
                String,
                String,
                String,
                Option<(ImageFormat, Vec<u8>)>,
            )>,
        >,
    >,
    workspace: WeakEntity<Workspace>,
    edit_input: Entity<InputState>,
    focus_handle: FocusHandle,
    last_seen: Option<(
        String,
        String,
        String,
        String,
        Option<(ImageFormat, Vec<u8>)>,
    )>,
    last_edit_source: Option<(
        String,
        String,
        String,
        String,
        Option<(ImageFormat, Vec<u8>)>,
    )>,
    watch_started: bool,
    show_raw: bool,
    collapsed_json: BTreeSet<String>,
}
struct SidebarDockPanel {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    object_scroll: UniformListScrollHandle,
}
impl DockBasePanel for SidebarDockPanel {
    fn panel_name(&self) -> &'static str {
        "workspace_sidebar"
    }
    fn closable(&self, _: &App) -> bool {
        false
    }
    fn dump(&self, _: &App) -> PanelState {
        PanelState::new("workspace_sidebar")
    }
}
impl DockPanel for SidebarDockPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Workspace".into())
    }
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().px_2().text_xs().child("Connections & History")
    }
    fn title_bar(&self, _: &App) -> bool {
        true
    }
    fn zoom_control(&self, _: &App) -> Option<gpui_kit::component::dock::PanelControl> {
        None
    }
}
impl EventEmitter<PanelEvent> for SidebarDockPanel {}
impl Focusable for SidebarDockPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl Render for SidebarDockPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Ok((
            configs,
            history_tab,
            tables,
            views,
            databases,
            current_database,
            schemas,
            current_schema,
            indexes,
            functions,
            tables_expanded,
            indexes_expanded,
            functions_expanded,
            history,
            favorites,
            snippets,
            snippet_name_input,
            object_filter_input,
            history_filter_input,
            uri_input,
            connection_form_open,
            connection_form_kind,
            connection_ssl_mode,
            connection_form_read_only,
            editing_connection_id,
            connection_name_input,
            connection_host_input,
            connection_port_input,
            connection_user_input,
            connection_password_input,
            connection_database_input,
            connection_path_input,
            connection_ssl_ca_input,
            connection_ssl_cert_input,
            connection_ssl_key_input,
            folder_input,
            sync_passphrase_input,
            sync_folder_input,
            ai_endpoint_input,
            ai_model_input,
            ai_key_input,
            ai_settings_open,
            editor_input,
            runtime,
            app_state,
            notice,
        )) = self.workspace.read_with(cx, |workspace, _app| {
            (
                workspace.configs.clone(),
                workspace.sidebar_history_tab,
                workspace.objects.lock().unwrap().clone(),
                workspace.object_views.lock().unwrap().clone(),
                workspace.databases.clone(),
                workspace.active.as_ref().map(|active| {
                    active
                        .config
                        .database
                        .as_deref()
                        .unwrap_or(match active.config.kind {
                            DatabaseKind::Clickhouse => "default",
                            DatabaseKind::Redis => "0",
                            DatabaseKind::SqlServer => "master",
                            DatabaseKind::MongoDb => "test",
                            _ => "main",
                        })
                        .to_owned()
                }),
                workspace.schemas.clone(),
                workspace.active_schema.clone(),
                workspace.object_indexes.lock().unwrap().clone(),
                workspace.object_functions.lock().unwrap().clone(),
                workspace.tables_expanded,
                workspace.indexes_expanded,
                workspace.functions_expanded,
                workspace.history_entries.clone(),
                workspace.favorite_entries.clone(),
                workspace.snippet_entries.clone(),
                workspace.snippet_name_input.clone(),
                workspace.object_filter_input.clone(),
                workspace.history_filter_input.clone(),
                workspace.uri_input.clone(),
                workspace.connection_form_open,
                workspace.connection_form_kind,
                workspace.connection_ssl_mode,
                workspace.connection_form_read_only,
                workspace.editing_connection_id.clone(),
                workspace.connection_name_input.clone(),
                workspace.connection_host_input.clone(),
                workspace.connection_port_input.clone(),
                workspace.connection_user_input.clone(),
                workspace.connection_password_input.clone(),
                workspace.connection_database_input.clone(),
                workspace.connection_path_input.clone(),
                workspace.connection_ssl_ca_input.clone(),
                workspace.connection_ssl_cert_input.clone(),
                workspace.connection_ssl_key_input.clone(),
                workspace.folder_input.clone(),
                workspace.connection_sync_passphrase_input.clone(),
                workspace.connection_sync_folder_input.clone(),
                workspace.ai_endpoint_input.clone(),
                workspace.ai_model_input.clone(),
                workspace.ai_api_key_input.clone(),
                workspace.ai_settings_open,
                workspace.input.clone(),
                workspace.runtime.clone(),
                workspace.state.clone(),
                workspace.notice.clone(),
            )
        })
        else {
            return div().size_full();
        };
        let entity = self.workspace.clone();
        let objects_owner = entity.clone();
        let history_owner = entity.clone();
        let tabs = div()
            .flex()
            .gap_1()
            .mb_2()
            .child(
                div()
                    .id("dock-sidebar-objects")
                    .flex_1()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(if history_tab {
                        theme_rgb(0x252a33)
                    } else {
                        theme_rgb(0x315cba)
                    })
                    .text_xs()
                    .text_center()
                    .cursor_pointer()
                    .child("Objects")
                    .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                        let _ = objects_owner.update(app, |workspace, cx| {
                            workspace.sidebar_history_tab = false;
                            cx.notify();
                        });
                    }),
            )
            .child(
                div()
                    .id("dock-sidebar-history")
                    .flex_1()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(if history_tab {
                        theme_rgb(0x315cba)
                    } else {
                        theme_rgb(0x252a33)
                    })
                    .text_xs()
                    .text_center()
                    .cursor_pointer()
                    .child("History")
                    .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                        let _ = history_owner.update(app, |workspace, cx| {
                            workspace.sidebar_history_tab = true;
                            cx.notify();
                        });
                    }),
            );

        let content = if history_tab {
            let history_filter = history_filter_input
                .map(|input| Input::new(&input).into_any_element())
                .unwrap_or_else(|| div().into_any_element());
            let snippet_name_editor = snippet_name_input
                .clone()
                .map(|input| Input::new(&input).into_any_element())
                .unwrap_or_else(|| div().into_any_element());
            let save_snippet_owner = self.workspace.clone();
            let save_snippet_input = snippet_name_input.clone();
            let save_snippet_editor = editor_input.clone();
            let save_snippet_button = div()
                .id("dock-save-named-snippet")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x315cba))
                .text_xs()
                .cursor_pointer()
                .child("Save current SQL as snippet")
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    let name = save_snippet_input
                        .as_ref()
                        .map(|input| input.read(app).value().to_string())
                        .unwrap_or_default();
                    let sql = save_snippet_editor
                        .as_ref()
                        .map(|input| input.read(app).value().to_string())
                        .unwrap_or_default();
                    let _ = save_snippet_owner.update(app, |workspace, cx| {
                        workspace.save_named_snippet(name, sql, cx);
                    });
                });
            let snippets = snippets.into_iter().map(|snippet| {
                let name = snippet.name.clone();
                let sql = snippet.sql.clone();
                let input = editor_input.clone();
                let owner = self.workspace.clone();
                let runtime = runtime.clone();
                let app_state = app_state.clone();
                let delete_name = name.clone();
                div()
                    .id(format!("dock-snippet-{name}"))
                    .flex()
                    .items_center()
                    .gap_1()
                    .py_1()
                    .child(
                        div()
                            .id(format!("dock-snippet-open-{name}"))
                            .flex_1()
                            .text_xs()
                            .text_color(theme_rgb(0xb6c0d1))
                            .cursor_pointer()
                            .child(format!("{} · {}", name, snippet.updated_at))
                            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                                if let Some(input) = &input {
                                    input.update(app, |editor, cx| {
                                        editor.set_value(sql.clone(), window, cx)
                                    });
                                }
                            }),
                    )
                    .child(
                        div()
                            .id(format!("dock-snippet-delete-{name}"))
                            .px_1()
                            .text_color(theme_rgb(0xe58c7f))
                            .cursor_pointer()
                            .child("×")
                            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                                let delete_name = delete_name.clone();
                                let _ = owner.update(app, |_, cx| {
                                    let state = app_state.clone();
                                    let runtime = runtime.clone();
                                    cx.spawn(async move |this, cx| {
                                        let result = runtime
                                            .run_blocking(move || {
                                                state.delete_snippet(&delete_name)
                                            })
                                            .await;
                                        let _ = this.update(cx, |workspace, cx| {
                                            if let Err(error) = result {
                                                *workspace.notice.lock().unwrap() = format!(
                                                    "Could not delete SQL snippet: {error}"
                                                );
                                            }
                                            workspace.requested_history_filter = None;
                                            cx.notify();
                                        });
                                    })
                                    .detach();
                                });
                            }),
                    )
            });
            let rows = history.into_iter().map(|entry| {
                let sql = entry.sql.clone();
                let input = editor_input.clone();
                let id = entry.id;
                let favorite = entry.favorite;
                let owner = self.workspace.clone();
                let runtime = runtime.clone();
                let app_state = app_state.clone();
                div()
                    .id(format!("dock-history-{id}"))
                    .flex()
                    .items_center()
                    .gap_1()
                    .py_1()
                    .child(
                        div()
                            .id(format!("dock-history-open-{id}"))
                            .flex_1()
                            .text_xs()
                            .text_color(theme_rgb(0xb6c0d1))
                            .cursor_pointer()
                            .child(format!(
                                "{} · {} · {} · {} · {} ms · {} rows · {}",
                                entry.connection,
                                entry.database,
                                entry.status,
                                entry.created_at,
                                entry.elapsed_ms,
                                entry.rows,
                                entry.sql.chars().take(56).collect::<String>()
                            ))
                            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                                if let Some(input) = &input {
                                    input.update(app, |editor, cx| {
                                        editor.set_value(sql.clone(), window, cx)
                                    });
                                }
                            }),
                    )
                    .child(
                        div()
                            .id(format!("dock-favorite-{id}"))
                            .px_1()
                            .cursor_pointer()
                            .child(if favorite { "★" } else { "☆" })
                            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                                let _ = owner.update(app, |_, cx| {
                                    let state = app_state.clone();
                                    let runtime = runtime.clone();
                                    cx.spawn(async move |this, cx| {
                                        let result = runtime
                                            .run_blocking(move || state.set_favorite(id, !favorite))
                                            .await;
                                        let _ = this.update(cx, |workspace, cx| {
                                            if let Err(error) = result {
                                                *workspace.notice.lock().unwrap() =
                                                    format!("Could not update favorite: {error}");
                                            }
                                            workspace.requested_history_filter = None;
                                            workspace
                                                .history_load_revision
                                                .fetch_add(1, Ordering::Relaxed);
                                            cx.notify();
                                        });
                                    })
                                    .detach();
                                });
                            }),
                    )
            });
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_xs().font_semibold().child("Recent Queries"))
                .child(div().h(px(28.)).child(history_filter))
                .children(rows)
                .child(
                    div()
                        .mt_3()
                        .text_xs()
                        .font_semibold()
                        .child("Named SQL snippets"),
                )
                .child(div().h(px(28.)).child(snippet_name_editor))
                .child(save_snippet_button)
                .children(snippets)
                .child(div().mt_3().text_xs().font_semibold().child("Favorites"))
                .children(favorites.into_iter().map(|entry| {
                    let sql = entry.sql.clone();
                    let input = editor_input.clone();
                    div()
                        .id(format!("dock-favorite-query-{}", entry.id))
                        .py_1()
                        .text_xs()
                        .text_color(theme_rgb(0xb6c0d1))
                        .cursor_pointer()
                        .child(format!(
                            "★ {}",
                            entry.sql.chars().take(64).collect::<String>()
                        ))
                        .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                            if let Some(input) = &input {
                                input.update(app, |editor, cx| {
                                    editor.set_value(sql.clone(), window, cx)
                                });
                            }
                        })
                }))
        } else {
            let uri_editor = uri_input
                .map(|input| Input::new(&input).into_any_element())
                .unwrap_or_else(|| div().into_any_element());
            let fill_uri_owner = self.workspace.clone();
            let fill_uri_button = div()
                .id("dock-sidebar-fill-connection-form")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x252a33))
                .text_xs()
                .cursor_pointer()
                .child("Fill connection form")
                .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                    let _ = fill_uri_owner.update(app, |workspace, cx| {
                        workspace.fill_connection_form_from_uri(window, cx)
                    });
                });
            let form_input = |input: Option<Entity<InputState>>, label: &'static str| {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().text_color(theme_rgb(0x9ca3af)).child(label))
                    .child(
                        input
                            .map(|input| Input::new(&input).into_any_element())
                            .unwrap_or_else(|| div().into_any_element()),
                    )
            };
            let kind_label = match connection_form_kind {
                0 => "SQLite",
                1 => "PostgreSQL",
                2 => "MySQL / MariaDB",
                3 => "ClickHouse",
                4 => "Redis",
                5 => "SQL Server",
                _ => "MongoDB",
            };
            let ssl_modes = [
                "prefer",
                "require",
                "verify-ca",
                "verify-full",
                "disable",
                "no-verify",
            ];
            let ssl_mode = ssl_modes[(connection_ssl_mode as usize).min(ssl_modes.len() - 1)];
            let ssl_mode_owner = self.workspace.clone();
            let ssl_mode_button = div()
                .id("connection-form-ssl-mode")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x252a33))
                .text_xs()
                .cursor_pointer()
                .child(format!("TLS mode: {ssl_mode} · change"))
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    let _ = ssl_mode_owner.update(app, |workspace, cx| {
                        workspace.connection_ssl_mode = (workspace.connection_ssl_mode + 1) % 6;
                        cx.notify();
                    });
                });
            let read_only_owner = self.workspace.clone();
            let read_only_button = div()
                .id("connection-form-read-only")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(if connection_form_read_only {
                    0x315cba
                } else {
                    0x252a33
                }))
                .text_xs()
                .cursor_pointer()
                .child(if connection_form_read_only {
                    "✓ Read-only mode"
                } else {
                    "Enable read-only mode"
                })
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    let _ = read_only_owner.update(app, |workspace, cx| {
                        workspace.connection_form_read_only = !workspace.connection_form_read_only;
                        cx.notify();
                    });
                });
            let form_kind_owner = self.workspace.clone();
            let form_kind_button = div()
                .id("connection-form-kind")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x252a33))
                .text_xs()
                .cursor_pointer()
                .child(format!("Database type: {kind_label} · change"))
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    let _ = form_kind_owner.update(app, |workspace, cx| {
                        workspace.connection_form_kind = (workspace.connection_form_kind + 1) % 7;
                        cx.notify();
                    });
                });
            let form_save_owner = self.workspace.clone();
            let form_save_button = div()
                .id("connection-form-save")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x315cba))
                .text_xs()
                .cursor_pointer()
                .child(if editing_connection_id.is_some() {
                    "Save changes"
                } else {
                    "Save connection"
                })
                .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                    let _ = form_save_owner.update(app, |workspace, cx| {
                        workspace.add_connection_from_form(window, cx)
                    });
                });
            let connection_form = if connection_form_open {
                div()
                    .mt_2()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(form_kind_button)
                    .child(read_only_button)
                    .child(form_input(connection_name_input, "Connection name"))
                    .when(connection_form_kind == 0, |form| {
                        form.child(form_input(
                            connection_path_input,
                            "SQLite file path (or :memory:)",
                        ))
                    })
                    .when(connection_form_kind != 0, |form| {
                        form.child(form_input(connection_host_input, "Host"))
                            .child(form_input(connection_port_input, "Port (optional)"))
                            .child(form_input(connection_user_input, "Username"))
                            .child(form_input(
                                connection_password_input,
                                "Password (Keychain; blank keeps existing on edit)",
                            ))
                            .child(form_input(connection_database_input, "Database"))
                            .child(ssl_mode_button)
                            .child(form_input(
                                connection_ssl_ca_input,
                                "TLS CA certificate path (optional)",
                            ))
                            .child(form_input(
                                connection_ssl_cert_input,
                                "TLS client certificate path (optional)",
                            ))
                            .child(form_input(
                                connection_ssl_key_input,
                                "TLS client key path (optional)",
                            ))
                    })
                    .child(form_save_button)
            } else {
                div().h(px(0.))
            };
            let toggle_form_owner = self.workspace.clone();
            let toggle_form = div()
                .id("connection-form-toggle")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x252a33))
                .text_xs()
                .cursor_pointer()
                .child(if connection_form_open {
                    "Hide connection form"
                } else {
                    "＋ New connection"
                })
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    let _ = toggle_form_owner.update(app, |workspace, cx| {
                        workspace.connection_form_open = !workspace.connection_form_open;
                        cx.notify();
                    });
                });
            let folder_editor = folder_input
                .clone()
                .map(|input| Input::new(&input).into_any_element())
                .unwrap_or_else(|| div().into_any_element());
            let sync_passphrase_editor = sync_passphrase_input
                .as_ref()
                .map(|input| Input::new(input).into_any_element())
                .unwrap_or_else(|| div().into_any_element());
            let sync_folder_editor = sync_folder_input
                .as_ref()
                .map(|input| Input::new(input).into_any_element())
                .unwrap_or_else(|| div().into_any_element());
            let object_filter = object_filter_input
                .as_ref()
                .map(|input| input.read(cx).value().to_string())
                .unwrap_or_default();
            let add_owner = self.workspace.clone();
            let add_button = div()
                .id("dock-sidebar-add-connection")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x315cba))
                .text_xs()
                .cursor_pointer()
                .child("＋ Add from URI")
                .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                    let _ =
                        add_owner.update(app, |workspace, cx| workspace.add_connection(window, cx));
                });
            let connection_rows = configs.iter().enumerate().map(|(index, config)| {
                let connect_owner = self.workspace.clone();
                let test_owner = self.workspace.clone();
                let edit_owner = self.workspace.clone();
                let clone_owner = self.workspace.clone();
                let env_owner = self.workspace.clone();
                let custom_env_owner = self.workspace.clone();
                let folder_owner = self.workspace.clone();
                let folder_input = folder_input.clone();
                let custom_env_input = folder_input.clone();
                let reorder_owner = self.workspace.clone();
                let config_id = config.id.clone();
                let edit_config = config.clone();
                let target_id = config.id.clone();
                let label = format!(
                    "{} · {}{}",
                    config.name,
                    config.environment,
                    config
                        .folder
                        .as_ref()
                        .map(|folder| format!(" · {folder}"))
                        .unwrap_or_default()
                );
                let actions =
                    div()
                        .flex()
                        .gap_1()
                        .when(!config.is_demo, |actions| {
                            actions.child(
                        div()
                            .id(format!("dock-connection-edit-{index}"))
                            .text_xs()
                            .cursor_pointer()
                            .child("Edit")
                            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                                let _ = edit_owner.update(app, |workspace, cx| {
                                    workspace.edit_connection(&edit_config, window, cx)
                                });
                            }),
                    )
                        })
                        .child(
                            div()
                                .id(format!("dock-connection-test-{index}"))
                                .text_xs()
                                .cursor_pointer()
                                .child("Test")
                                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                                    let _ = test_owner.update(app, |workspace, cx| {
                                        workspace.test_connection(index, cx)
                                    });
                                }),
                        )
                        .child(
                            div()
                                .id(format!("dock-connection-clone-{index}"))
                                .text_xs()
                                .cursor_pointer()
                                .child("Clone")
                                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                                    let _ = clone_owner.update(app, |workspace, cx| {
                                        workspace.duplicate_connection(index, cx)
                                    });
                                }),
                        )
                        .child(
                            div()
                                .id(format!("dock-connection-env-{index}"))
                                .text_xs()
                                .cursor_pointer()
                                .child("Env")
                                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                                    let _ = env_owner.update(app, |workspace, cx| {
                                        workspace.cycle_environment(index, cx)
                                    });
                                }),
                        )
                        .child(
                            div()
                                .id(format!("dock-connection-custom-env-{index}"))
                                .text_xs()
                                .cursor_pointer()
                                .child("Set env")
                                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                                    let value = custom_env_input
                                        .as_ref()
                                        .map(|input| input.read(app).value().to_string())
                                        .unwrap_or_default();
                                    let _ = custom_env_owner.update(app, |workspace, cx| {
                                        workspace.set_custom_environment(index, value, cx)
                                    });
                                }),
                        )
                        .child(
                            div()
                                .id(format!("dock-connection-move-{index}"))
                                .text_xs()
                                .cursor_pointer()
                                .child("Move")
                                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                                    let folder = folder_input
                                        .as_ref()
                                        .map(|input| input.read(app).value().to_string())
                                        .unwrap_or_default();
                                    let _ = folder_owner.update(app, |workspace, cx| {
                                        workspace.set_connection_folder(index, folder, cx)
                                    });
                                }),
                        );
                div()
                    .id(format!("dock-connection-{index}"))
                    .flex()
                    .items_center()
                    .justify_between()
                    .py_1()
                    .on_drag(config_id, |_, _, _, cx| cx.new(|_| Empty))
                    .drag_over::<String>(|this, _, _, _| this.bg(theme_rgb(0x354b68)))
                    .on_drop(move |source_id: &String, _, app| {
                        let _ = reorder_owner.update(app, |workspace, cx| {
                            workspace.reorder_connection_before(source_id, &target_id, cx)
                        });
                    })
                    .child(
                        div()
                            .id(format!("dock-connect-{index}"))
                            .flex_1()
                            .text_xs()
                            .text_color(environment_color(&config.environment))
                            .cursor_pointer()
                            .child(label)
                            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                                let _ = connect_owner
                                    .update(app, |workspace, cx| workspace.connect(index, cx));
                            }),
                    )
                    .child(actions)
            });
            let table_names = tables
                .iter()
                .filter(|table| fuzzy_match(&object_filter, table))
                .cloned()
                .collect::<Vec<_>>();
            let table_row_owner = self.workspace.clone();
            let table_rows = uniform_list(
                "dock-object-table-list",
                table_names.len(),
                move |visible_range, _, _| {
                    visible_range
                        .map(|row_index| {
                    let table = table_names[row_index].clone();
                    let owner = table_row_owner.clone();
                    let is_view = views.contains(&table);
                    let context_owner = owner.clone();
                    let context_table = table.clone();
                    div()
                        .id(format!("dock-object-{table}"))
                        .pl_2()
                        .py_1()
                        .text_xs()
                        .text_color(theme_rgb(0xb6c0d1))
                        .cursor_pointer()
                        .child(format!("{} {table}", if is_view { "◈" } else { "▦" }))
                        .on_click(
                            move |event: &ClickEvent, window: &mut Window, app: &mut App| {
                                let open_data = event.click_count() >= 2;
                                let _ = owner.update(app, |workspace, cx| {
                                    workspace.open_sidebar_table(&table, open_data, window, cx)
                                });
                            },
                        )
                        .context_menu(move |menu, _, _| {
                            let open_owner = context_owner.clone();
                            let open_table = context_table.clone();
                            let structure_owner = context_owner.clone();
                            let structure_table = context_table.clone();
                            let ddl_owner = context_owner.clone();
                            let ddl_table = context_table.clone();
                            let copy_owner = context_owner.clone();
                            let copy_table = context_table.clone();
                            let csv_owner = context_owner.clone();
                            let csv_table = context_table.clone();
                            let json_owner = context_owner.clone();
                            let json_table = context_table.clone();
                            let sql_owner = context_owner.clone();
                            let sql_table = context_table.clone();
                            let truncate_owner = context_owner.clone();
                            let truncate_table = context_table.clone();
                            let drop_owner = context_owner.clone();
                            let drop_table = context_table.clone();
                            menu.item(PopupMenuItem::new("Open Data").on_click(
                                move |_, window, app| {
                                    let _ = open_owner.update(app, |workspace, cx| {
                                        workspace.open_sidebar_table(&open_table, true, window, cx);
                                    });
                                },
                            ))
                            .item(PopupMenuItem::new("View Structure / DDL").on_click(
                                move |_, window, app| {
                                    let _ = structure_owner.update(app, |workspace, cx| {
                                        workspace.open_structure_tab(
                                            &structure_table,
                                            is_view,
                                            window,
                                            cx,
                                        );
                                    });
                                },
                            ))
                            .when(!is_view, |menu| {
                                menu.item(PopupMenuItem::new("Copy CREATE TABLE DDL").on_click(
                                    move |_, window, app| {
                                        let ddl = ddl_owner.update(app, |workspace, cx| {
                                            if workspace.selected_table.lock().unwrap().as_deref()
                                                != Some(ddl_table.as_str())
                                            {
                                                workspace.open_sidebar_table(
                                                    &ddl_table,
                                                    false,
                                                    window,
                                                    cx,
                                                );
                                            }
                                            let cached_ddl = {
                                                workspace
                                                    .schema
                                                    .lock()
                                                    .unwrap()
                                                    .as_ref()
                                                    .filter(|schema| schema.name == ddl_table)
                                                    .map(|schema| schema.ddl.clone())
                                            };
                                            match cached_ddl {
                                                Some(ddl) => Some(ddl),
                                                None => {
                                                    workspace.load_structure(cx);
                                                    None
                                                }
                                            }
                                        });
                                        match ddl {
                                            Ok(Some(ddl)) => {
                                                app.write_to_clipboard(ddl.into());
                                            }
                                            Ok(None) => {
                                                let _ = ddl_owner.update(app, |workspace, cx| {
                                                    *workspace.notice.lock().unwrap() =
                                                        "Structure is loading; reopen the menu to copy DDL".into();
                                                    cx.notify();
                                                });
                                            }
                                            Err(_) => {}
                                        }
                                    },
                                ))
                            })
                            .item(PopupMenuItem::new("Copy table name").on_click(
                                move |_, _, app| {
                                    app.write_to_clipboard(copy_table.clone().into());
                                    let _ = copy_owner.update(app, |workspace, cx| {
                                        *workspace.notice.lock().unwrap() =
                                            "Table name copied".into();
                                        cx.notify();
                                    });
                                },
                            ))
                            .item(PopupMenuItem::new("Export table as CSV").on_click(
                                move |_, _, app| {
                                    let _ = csv_owner.update(app, |workspace, cx| {
                                        *workspace.selected_table.lock().unwrap() =
                                            Some(csv_table.clone());
                                        workspace.selected_table_is_view = is_view;
                                        workspace.export_table(export::StreamFormat::Csv, cx);
                                    });
                                },
                            ))
                            .item(PopupMenuItem::new("Export table as JSON").on_click(
                                move |_, _, app| {
                                    let _ = json_owner.update(app, |workspace, cx| {
                                        *workspace.selected_table.lock().unwrap() =
                                            Some(json_table.clone());
                                        workspace.selected_table_is_view = is_view;
                                        workspace.export_table(export::StreamFormat::Json, cx);
                                    });
                                },
                            ))
                            .item(PopupMenuItem::new("Export table as SQL").on_click(
                                move |_, _, app| {
                                    let _ = sql_owner.update(app, |workspace, cx| {
                                        *workspace.selected_table.lock().unwrap() =
                                            Some(sql_table.clone());
                                        workspace.selected_table_is_view = is_view;
                                        let previous_dump_mode = workspace.sql_dump_mode;
                                        if is_view {
                                            workspace.sql_dump_mode = export::SqlDumpMode::DataOnly;
                                        }
                                        workspace.export_table(export::StreamFormat::Sql, cx);
                                        workspace.sql_dump_mode = previous_dump_mode;
                                    });
                                },
                            ))
                            .when(!is_view, |menu| {
                                menu.item(PopupMenuItem::new("Truncate table").danger().on_click(
                                    move |_, window, app| {
                                        let _ = truncate_owner.update(app, |workspace, cx| {
                                            workspace.open_sidebar_table(
                                                &truncate_table,
                                                false,
                                                window,
                                                cx,
                                            );
                                            workspace.execute_table_action(false, cx);
                                        });
                                    },
                                ))
                                .item(
                                    PopupMenuItem::new("Drop table").danger().on_click(
                                        move |_, window, app| {
                                            let _ = drop_owner.update(app, |workspace, cx| {
                                                workspace.open_sidebar_table(
                                                    &drop_table,
                                                    false,
                                                    window,
                                                    cx,
                                                );
                                                workspace.execute_table_action(true, cx);
                                            });
                                        },
                                    ),
                                )
                            })
                        })
                        })
                        .collect::<Vec<_>>()
                },
            )
            .with_sizing_behavior(ListSizingBehavior::Infer)
            .track_scroll(&self.object_scroll);
            let database_rows = databases.iter().map(|database| {
                let database = database.clone();
                let owner = self.workspace.clone();
                div()
                    .id(format!("dock-database-{database}"))
                    .pl_2()
                    .py_1()
                    .text_xs()
                    .text_color(if current_database.as_deref() == Some(database.as_str()) {
                        theme_rgb(0x7fc89b)
                    } else {
                        theme_rgb(0xb6c0d1)
                    })
                    .cursor_pointer()
                    .child(format!("▸ {database}"))
                    .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                        let _ = owner.update(app, |workspace, cx| {
                            workspace.select_database(&database, cx)
                        });
                    })
            });
            let schema_rows = schemas.iter().map(|schema| {
                let schema = schema.clone();
                let owner = self.workspace.clone();
                let is_current = current_schema.as_deref() == Some(schema.as_str());
                div()
                    .id(format!("dock-schema-{schema}"))
                    .pl_2()
                    .py_1()
                    .text_xs()
                    .text_color(if is_current {
                        theme_rgb(0x7fc89b)
                    } else {
                        theme_rgb(0xb6c0d1)
                    })
                    .cursor_pointer()
                    .child(format!("▸ {schema}"))
                    .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                        let _ =
                            owner.update(app, |workspace, cx| workspace.select_schema(&schema, cx));
                    })
            });
            let filter_editor = object_filter_input
                .map(|input| Input::new(&input).into_any_element())
                .unwrap_or_else(|| div().into_any_element());
            let ai_endpoint_editor = ai_endpoint_input
                .map(|input| Input::new(&input).into_any_element())
                .unwrap_or_else(|| div().into_any_element());
            let ai_model_editor = ai_model_input
                .map(|input| Input::new(&input).into_any_element())
                .unwrap_or_else(|| div().into_any_element());
            let ai_key_editor = ai_key_input
                .map(|input| Input::new(&input).into_any_element())
                .unwrap_or_else(|| div().into_any_element());
            let ai_settings_owner = self.workspace.clone();
            let ai_settings_toggle = div()
                .id("dock-ai-settings-toggle")
                .mt_3()
                .text_xs()
                .font_semibold()
                .cursor_pointer()
                .child(if ai_settings_open {
                    "AI SQL assistance ▾"
                } else {
                    "AI SQL assistance ▸"
                })
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    let _ = ai_settings_owner.update(app, |workspace, cx| {
                        workspace.ai_settings_open = !workspace.ai_settings_open;
                        cx.notify();
                    });
                });
            let ai_settings_content = if ai_settings_open {
                let save_owner = self.workspace.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme_rgb(0x9ca3af))
                            .child("OpenAI-compatible, Ollama, or Claude API endpoint and model"),
                    )
                    .child(div().h(px(28.)).child(ai_endpoint_editor))
                    .child(div().h(px(28.)).child(ai_model_editor))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme_rgb(0x9ca3af))
                            .child("API key · blank keeps the saved key"),
                    )
                    .child(div().h(px(28.)).child(ai_key_editor))
                    .child(div().text_xs().text_color(theme_rgb(0x9ca3af)).child(
                        "Selected SQL is sent only when you explicitly request an AI review.",
                    ))
                    .child(
                        div()
                            .id("dock-ai-settings-save")
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(theme_rgb(0x252a33))
                            .text_xs()
                            .cursor_pointer()
                            .child("Save AI settings")
                            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                                let _ = save_owner.update(app, |workspace, cx| {
                                    workspace.save_ai_settings(window, cx)
                                });
                            }),
                    )
            } else {
                div()
            };
            let export_owner = self.workspace.clone();
            let import_owner = self.workspace.clone();
            let encrypted_export_owner = self.workspace.clone();
            let encrypted_import_owner = self.workspace.clone();
            let sync_enable_owner = self.workspace.clone();
            let sync_disable_owner = self.workspace.clone();
            let sync_enable = div()
                .id("dock-sync-enable")
                .text_xs()
                .cursor_pointer()
                .child("Enable auto sync")
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    let _ = sync_enable_owner
                        .update(app, |workspace, cx| workspace.enable_auto_sync(cx));
                });
            let sync_disable = div()
                .id("dock-sync-disable")
                .text_xs()
                .cursor_pointer()
                .child("Disable")
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    let _ = sync_disable_owner
                        .update(app, |workspace, cx| workspace.disable_auto_sync(cx));
                });
            let sync_file_export = div()
                .id("dock-sync-export")
                .text_xs()
                .cursor_pointer()
                .child("Save encrypted sync bundle…")
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    let directory = connection::config_path()
                        .ok()
                        .and_then(|path| path.parent().map(std::path::Path::to_path_buf))
                        .unwrap_or_else(std::env::temp_dir);
                    let receiver = app.prompt_for_new_path(&directory, Some("tabula-sync.json"));
                    let _ = encrypted_export_owner.update(app, |_, cx| {
                        cx.spawn(async move |this, cx| match receiver.await {
                            Ok(Ok(Some(path))) => {
                                let _ = this.update(cx, |workspace, cx| {
                                    workspace.export_encrypted_connections_to(path, cx)
                                });
                            }
                            Ok(Err(error)) => {
                                let _ = this.update(cx, |workspace, cx| {
                                    *workspace.notice.lock().unwrap() =
                                        format!("Could not open sync save dialog: {error}");
                                    cx.notify();
                                });
                            }
                            Err(error) => {
                                let _ = this.update(cx, |workspace, cx| {
                                    *workspace.notice.lock().unwrap() =
                                        format!("Sync save dialog failed: {error}");
                                    cx.notify();
                                });
                            }
                            Ok(Ok(None)) => {}
                        })
                        .detach();
                    });
                });
            let sync_file_import = div()
                .id("dock-sync-import")
                .text_xs()
                .cursor_pointer()
                .child("Merge encrypted sync bundle…")
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    let receiver = app.prompt_for_paths(PathPromptOptions {
                        files: true,
                        directories: false,
                        multiple: false,
                        prompt: Some("Import encrypted Tabula sync bundle".into()),
                    });
                    let _ = encrypted_import_owner.update(app, |_, cx| {
                        cx.spawn(async move |this, cx| match receiver.await {
                            Ok(Ok(Some(paths))) => {
                                if let Some(path) = paths.into_iter().next() {
                                    let _ = this.update(cx, |workspace, cx| {
                                        workspace.import_encrypted_connections_from(path, cx)
                                    });
                                }
                            }
                            Ok(Err(error)) => {
                                let _ = this.update(cx, |workspace, cx| {
                                    *workspace.notice.lock().unwrap() =
                                        format!("Could not open sync file picker: {error}");
                                    cx.notify();
                                });
                            }
                            Err(error) => {
                                let _ = this.update(cx, |workspace, cx| {
                                    *workspace.notice.lock().unwrap() =
                                        format!("Sync file picker failed: {error}");
                                    cx.notify();
                                });
                            }
                            Ok(Ok(None)) => {}
                        })
                        .detach();
                    });
                });
            let state_notice = notice.clone();
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_xs().font_semibold().child("Connections"))
                .children(connection_rows)
                .child(toggle_form)
                .child(connection_form)
                .child(
                    div()
                        .text_xs()
                        .text_color(theme_rgb(0x9ca3af))
                        .child("Or paste a URI"),
                )
                .child(div().h(px(28.)).child(uri_editor))
                .child(fill_uri_button)
                .child(add_button)
                .child(
                    div()
                        .mt_2()
                        .text_xs()
                        .child("Encrypted sync passphrase · share securely across your devices"),
                )
                .child(div().h(px(28.)).child(sync_passphrase_editor))
                .child(
                    div()
                        .mt_1()
                        .text_xs()
                        .child("Sync file or synced-folder path"),
                )
                .child(div().h(px(28.)).child(sync_folder_editor))
                .child(div().flex().gap_2().child(sync_enable).child(sync_disable))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(sync_file_export)
                        .child(sync_file_import),
                )
                .child(ai_settings_toggle)
                .child(ai_settings_content)
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            div()
                                .id("dock-connections-export")
                                .text_xs()
                                .cursor_pointer()
                                .child("Export")
                                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                                    let _ = export_owner.update(app, |workspace, cx| {
                                        workspace.export_connection_configs(cx)
                                    });
                                }),
                        )
                        .child(
                            div()
                                .id("dock-connections-import")
                                .text_xs()
                                .cursor_pointer()
                                .child("Import")
                                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                                    let _ = import_owner.update(app, |workspace, cx| {
                                        workspace.import_connection_configs(cx)
                                    });
                                }),
                        ),
                )
                .child(div().mt_2().text_xs().child("Folder for Move action"))
                .child(div().h(px(28.)).child(folder_editor))
                .child(div().mt_3().text_xs().font_semibold().child("Databases"))
                .children(database_rows)
                .when(!schemas.is_empty(), |sidebar| {
                    sidebar
                        .child(div().mt_2().text_xs().font_semibold().child("Schemas"))
                        .children(schema_rows)
                })
                .child({
                    let owner = self.workspace.clone();
                    div()
                        .id("dock-object-category-tables")
                        .mt_3()
                        .text_xs()
                        .font_semibold()
                        .cursor_pointer()
                        .child(format!(
                            "{} Tables & Views",
                            if tables_expanded { "▾" } else { "▸" }
                        ))
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            let _ = owner.update(app, |workspace, cx| {
                                workspace.toggle_object_category(ObjectCatalogCategory::Tables, cx)
                            });
                        })
                })
                .when(tables_expanded, |sidebar| {
                    sidebar
                        .child(div().h(px(28.)).child(filter_editor))
                        .child(table_rows)
                })
                .child({
                    let owner = self.workspace.clone();
                    div()
                        .id("dock-object-category-indexes")
                        .mt_2()
                        .text_xs()
                        .font_semibold()
                        .cursor_pointer()
                        .child(format!(
                            "{} Indexes",
                            if indexes_expanded { "▾" } else { "▸" }
                        ))
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            let _ = owner.update(app, |workspace, cx| {
                                workspace.toggle_object_category(ObjectCatalogCategory::Indexes, cx)
                            });
                        })
                })
                .when(indexes_expanded, |sidebar| {
                    sidebar.children(
                        indexes
                            .into_iter()
                            .filter(|name| fuzzy_match(&object_filter, name))
                            .map(|name| {
                                div()
                                    .pl_2()
                                    .py_1()
                                    .text_xs()
                                    .text_color(theme_rgb(0x9ca3af))
                                    .child(format!("⌗ {name}"))
                            }),
                    )
                })
                .child({
                    let owner = self.workspace.clone();
                    div()
                        .id("dock-object-category-functions")
                        .mt_2()
                        .text_xs()
                        .font_semibold()
                        .cursor_pointer()
                        .child(format!(
                            "{} Functions",
                            if functions_expanded { "▾" } else { "▸" }
                        ))
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            let _ = owner.update(app, |workspace, cx| {
                                workspace
                                    .toggle_object_category(ObjectCatalogCategory::Functions, cx)
                            });
                        })
                })
                .when(functions_expanded, |sidebar| {
                    sidebar.children(
                        functions
                            .into_iter()
                            .filter(|name| fuzzy_match(&object_filter, name))
                            .map(|name| {
                                div()
                                    .pl_2()
                                    .py_1()
                                    .text_xs()
                                    .text_color(theme_rgb(0x9ca3af))
                                    .child(format!("ƒ {name}"))
                            }),
                    )
                })
                .child(
                    div()
                        .mt_2()
                        .text_xs()
                        .text_color(theme_rgb(0x9ca3af))
                        .child(state_notice.lock().unwrap().clone()),
                )
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .bg(theme_rgb(0x191c22))
            .child(tabs)
            .child(div().flex_1().overflow_y_scrollbar().child(content))
    }
}
impl DockBasePanel for CellInspectorDockPanel {
    fn panel_name(&self) -> &'static str {
        "cell_inspector"
    }
    fn closable(&self, _: &App) -> bool {
        false
    }
    fn dump(&self, _: &App) -> PanelState {
        PanelState::new("cell_inspector")
    }
    fn on_added_to(&mut self, _: WeakEntity<TabGroup>, _: &mut Window, cx: &mut Context<Self>) {
        if self.watch_started {
            return;
        }
        self.watch_started = true;
        let inspector = self.inspector.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(200))
                    .await;
                let current = inspector.lock().unwrap().clone();
                if this
                    .update(cx, |panel, cx| {
                        if panel.last_seen != current {
                            panel.last_seen = current;
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }
}
impl DockPanel for CellInspectorDockPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Inspector".into())
    }
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().px_2().text_xs().child("Cell Inspector")
    }
    fn title_bar(&self, _: &App) -> bool {
        true
    }
    fn zoom_control(&self, _: &App) -> Option<gpui_kit::component::dock::PanelControl> {
        None
    }
}
impl EventEmitter<PanelEvent> for CellInspectorDockPanel {}
impl Focusable for CellInspectorDockPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl Render for CellInspectorDockPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let inspected = self.inspector.lock().unwrap().clone();
        if self.last_edit_source != inspected {
            if let Some((_, _, _, raw, _)) = &inspected {
                let raw = raw.clone();
                self.edit_input
                    .update(cx, |input, cx| input.set_value(raw, window, cx));
            }
            self.last_edit_source = inspected.clone();
        }
        let raw_value = inspected.as_ref().map(|(_, _, _, raw, _)| raw.clone());
        let copy_button = div()
            .id("dock-inspector-copy")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Copy raw")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                if let Some(value) = &raw_value {
                    app.write_to_clipboard(value.clone().into());
                }
            });
        let show_raw = self.show_raw;
        let collapsed_json = self.collapsed_json.clone();
        let weak_panel = cx.entity().downgrade();
        let selected_column = inspected
            .as_ref()
            .map(|(column, _, _, _, _)| column.clone());
        let column_is_hidden = selected_column
            .as_ref()
            .and_then(|column| {
                self.workspace
                    .read_with(cx, |workspace, _| workspace.hidden_columns.contains(column))
                    .ok()
            })
            .unwrap_or(false);
        let can_edit = self
            .workspace
            .read_with(cx, |workspace, _| {
                workspace.grid_query && !workspace.grid_is_read_only()
            })
            .unwrap_or(false);
        let column_owner = self.workspace.clone();
        let column_for_toggle = selected_column.clone();
        let column_toggle = div()
            .id("dock-inspector-toggle-column")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child(if column_is_hidden {
                "Show selected column"
            } else {
                "Hide selected column"
            })
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                if let Some(column) = &column_for_toggle {
                    let _ = column_owner.update(app, |workspace, cx| {
                        if !workspace.hidden_columns.remove(column) {
                            workspace.hidden_columns.insert(column.clone());
                        }
                        cx.notify();
                    });
                }
            });
        let edit_input = Input::new(&self.edit_input);
        let edit_entity = self.workspace.clone();
        let edit_input_state = self.edit_input.clone();
        let edit_column = inspected
            .as_ref()
            .map(|(column, _, _, _, _)| column.clone());
        let stage_edit = div()
            .id("dock-inspector-stage-edit")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x315cba))
            .text_xs()
            .cursor_pointer()
            .child("Stage value")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                let value = edit_input_state.read(app).value().to_string();
                let Some(column) = edit_column.clone() else {
                    return;
                };
                let _ = edit_entity.update(app, |workspace, cx| {
                    if !workspace.grid_query || workspace.grid_is_read_only() {
                        *workspace.notice.lock().unwrap() =
                            "Inspector editing is disabled for this result".into();
                        cx.notify();
                        return;
                    }
                    let Some(row_index) = *workspace.selected_grid_row.lock().unwrap() else {
                        *workspace.notice.lock().unwrap() =
                            "Select a grid cell before editing in the inspector".into();
                        cx.notify();
                        return;
                    };
                    let Some((columns, _)) = workspace.selected_row.lock().unwrap().clone() else {
                        return;
                    };
                    let Some(column_index) = columns.iter().position(|name| name == &column) else {
                        return;
                    };
                    workspace.editing_cell = Some((row_index, column_index));
                    if let Some(input) = workspace.grid_edit_input.clone() {
                        input.update(cx, |input, cx| input.set_value(value, window, cx));
                    }
                    workspace.stage_grid_cell_edit(cx);
                });
            });
        let formatted_toggle = div()
            .id("dock-inspector-format-toggle")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child(if show_raw { "Formatted" } else { "Raw" })
            .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                panel.show_raw = !panel.show_raw;
                cx.notify();
            }));
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(theme_rgb(0x191c22))
            .when_some(inspected, |panel, (column, kind, value, raw, image)| {
                let displayed = if show_raw {
                    div().child(raw).into_any_element()
                } else if let Ok(json) = serde_json::from_str::<serde_json::Value>(&value) {
                    render_json_inspector(&json, "".into(), 0, &collapsed_json, weak_panel.clone())
                        .into_any_element()
                } else {
                    div().child(value).into_any_element()
                };
                panel
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme_rgb(0x9ca3af))
                            .child(format!("{column} · {kind}")),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(formatted_toggle)
                            .child(copy_button),
                    )
                    .child(column_toggle)
                    .when(can_edit, |panel| {
                        panel
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme_rgb(0x9ca3af))
                                    .child("Edit selected value"),
                            )
                            .child(div().h(px(64.)).child(edit_input))
                            .child(stage_edit)
                    })
                    .when_some(image, |panel, (format, bytes)| {
                        panel.child(
                            img(Arc::new(Image::from_bytes(format, bytes)))
                                .max_w(px(380.))
                                .max_h(px(240.)),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .overflow_y_scrollbar()
                            .text_sm()
                            .font_family("monospace")
                            .child(displayed),
                    )
            })
            .when(self.inspector.lock().unwrap().is_none(), |panel| {
                panel.child(
                    div()
                        .text_xs()
                        .text_color(theme_rgb(0x9ca3af))
                        .child("Select a result cell to inspect its value"),
                )
            })
    }
}
impl DockBasePanel for RawLogDockPanel {
    fn panel_name(&self) -> &'static str {
        "raw_query_log"
    }
    fn closable(&self, _: &App) -> bool {
        false
    }
    fn dump(&self, _: &App) -> PanelState {
        PanelState::new("raw_query_log")
    }
    fn on_added_to(&mut self, _: WeakEntity<TabGroup>, _: &mut Window, cx: &mut Context<Self>) {
        if self.watch_started {
            return;
        }
        self.watch_started = true;
        let revision = self.state.raw_log_revision.clone();
        cx.spawn(async move |this, cx| {
            let mut observed_revision = revision.load(Ordering::Relaxed);
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(200))
                    .await;
                let current_revision = revision.load(Ordering::Relaxed);
                if current_revision == observed_revision {
                    continue;
                }
                observed_revision = current_revision;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
    }
}
impl DockPanel for RawLogDockPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Query Log".into())
    }
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().px_2().text_xs().child("Raw Query Log")
    }
    fn title_bar(&self, _: &App) -> bool {
        true
    }
    fn zoom_control(&self, _: &App) -> Option<gpui_kit::component::dock::PanelControl> {
        None
    }
}
impl EventEmitter<PanelEvent> for RawLogDockPanel {}
impl Focusable for RawLogDockPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl Render for RawLogDockPanel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let entries = self.state.recent_raw_log(50);
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .bg(theme_rgb(0x191c22))
            .overflow_y_scrollbar()
            .children(entries.iter().map(|entry| {
                div()
                    .min_h(px(16.))
                    .text_xs()
                    .text_color(theme_rgb(if entry.status == "success" {
                        0x9ca3af
                    } else {
                        0xe7a18c
                    }))
                    .child(format!(
                        "{} · {} ms · {} rows · {} · {}{}",
                        entry.connection,
                        entry.elapsed_ms,
                        entry.rows,
                        entry.status,
                        entry
                            .sql
                            .replace(['\r', '\n'], " ")
                            .chars()
                            .take(160)
                            .collect::<String>(),
                        entry
                            .detail
                            .as_ref()
                            .map(|detail| format!(
                                " · {}",
                                detail
                                    .replace(['\r', '\n'], " ")
                                    .chars()
                                    .take(180)
                                    .collect::<String>()
                            ))
                            .unwrap_or_default()
                    ))
            }))
    }
}
struct ColumnResizeDrag {
    column: String,
    initial_width: f32,
    start_x: Arc<Mutex<Option<f32>>>,
    local_offset_x: Arc<Mutex<Option<f32>>>,
}
struct PanelResizeDrag {
    initial_width: f32,
    start_x: Arc<Mutex<Option<f32>>>,
    local_offset_x: Arc<Mutex<Option<f32>>>,
}
struct PanelHeightResizeDrag {
    initial_height: f32,
    start_y: Arc<Mutex<Option<f32>>>,
    local_offset_y: Arc<Mutex<Option<f32>>>,
}
#[derive(Clone)]
struct ImportPreview {
    path: std::path::PathBuf,
    table: String,
    schema: TableSchema,
    source_data: import::ImportData,
    mapping: Vec<Option<String>>,
}
#[derive(Clone)]
struct StagedRowEdit {
    columns: Vec<String>,
    original: Vec<DbValue>,
    updated: Vec<DbValue>,
}
#[derive(Clone)]
struct StagedRowInsert {
    columns: Vec<String>,
    values: Vec<DbValue>,
    explicit_values: Vec<bool>,
}
#[derive(Clone)]
struct GridDraftSnapshot {
    edits: BTreeMap<usize, StagedRowEdit>,
    deletions: BTreeMap<usize, (Vec<String>, Vec<DbValue>)>,
    inserts: Vec<StagedRowInsert>,
}
#[derive(Clone)]
enum DdlColumnChange {
    Rename { old_name: String, new_name: String },
    Type { name: String, data_type: String },
    Nullable { name: String, nullable: bool },
    Default { name: String, value: Option<String> },
}
fn valid_ddl_default_literal(value: &str) -> bool {
    let upper = value.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "NULL" | "TRUE" | "FALSE" | "CURRENT_TIMESTAMP"
    ) {
        return true;
    }
    if value.parse::<i64>().is_ok() || value.parse::<f64>().is_ok_and(f64::is_finite) {
        return true;
    }
    let Some(inner) = value
        .strip_prefix('\'')
        .and_then(|value| value.strip_suffix('\''))
    else {
        return false;
    };
    let mut chars = inner.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '\'' && chars.next() != Some('\'') {
            return false;
        }
        if character.is_control() {
            return false;
        }
    }
    true
}
fn parse_ddl_column_definition(specification: &str) -> Option<(String, String)> {
    let split = specification.find(char::is_whitespace)?;
    let name = &specification[..split];
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return None;
    }
    let mut rest = specification[split..].trim();
    let mut primary_key = false;
    let mut unique = false;
    if rest.to_ascii_uppercase().ends_with(" UNIQUE") {
        rest = rest[..rest.len() - " UNIQUE".len()].trim_end();
        unique = true;
    }
    if rest.to_ascii_uppercase().ends_with(" PRIMARY KEY") {
        rest = rest[..rest.len() - " PRIMARY KEY".len()].trim_end();
        primary_key = true;
    }
    let upper = rest.to_ascii_uppercase();
    let (before_default, default) = match upper.find(" DEFAULT ") {
        Some(index) => {
            let value = rest[index + " DEFAULT ".len()..].trim();
            if !valid_ddl_default_literal(value) {
                return None;
            }
            (&rest[..index], Some(value))
        }
        None => (rest, None),
    };
    let before_upper = before_default.to_ascii_uppercase();
    let (data_type, not_null) = if before_upper.ends_with(" NOT NULL") {
        (
            before_default[..before_default.len() - " NOT NULL".len()].trim_end(),
            true,
        )
    } else {
        (before_default.trim_end(), false)
    };
    let valid_type = !data_type.is_empty()
        && data_type.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'(' | b')' | b',' | b' ')
        });
    if !valid_type {
        return None;
    }
    let mut definition = data_type.to_owned();
    if not_null {
        definition.push_str(" NOT NULL");
    }
    if let Some(default) = default {
        definition.push_str(" DEFAULT ");
        definition.push_str(default);
    }
    if primary_key {
        definition.push_str(" PRIMARY KEY");
    }
    if unique {
        definition.push_str(" UNIQUE");
    }
    Some((name.to_owned(), definition))
}
fn fuzzy_match(needle: &str, haystack: &str) -> bool {
    let mut remaining = needle.chars().flat_map(char::to_lowercase);
    let Some(mut next) = remaining.next() else {
        return true;
    };
    for character in haystack.chars().flat_map(char::to_lowercase) {
        if character == next {
            if let Some(character) = remaining.next() {
                next = character;
            } else {
                return true;
            }
        }
    }
    false
}

fn quote_filter_identifier(kind: &DatabaseKind, identifier: &str) -> String {
    match kind {
        DatabaseKind::Mysql => format!("`{}`", identifier.replace('`', "``")),
        DatabaseKind::SqlServer => format!("[{}]", identifier.replace(']', "]]")),
        _ => format!("\"{}\"", identifier.replace('"', "\"\"")),
    }
}
fn strip_where_keyword(filter: &str) -> Option<&str> {
    let trimmed = filter.trim_start();
    let Some(keyword) = trimmed.get(..5) else {
        return Some(filter.trim());
    };
    let boundary = trimmed[5..].chars().next();
    if keyword.eq_ignore_ascii_case("where")
        && boundary.is_none_or(|character| !character.is_ascii_alphanumeric() && character != '_')
    {
        let condition = trimmed[5..].trim_start();
        (!condition.is_empty()).then_some(condition)
    } else {
        Some(filter.trim())
    }
}
fn parse_grid_value(input: &str, original: &DbValue) -> anyhow::Result<DbValue> {
    if input.eq_ignore_ascii_case("NULL") {
        return Ok(DbValue::Null);
    }
    let text = input.strip_prefix("\\NULL").map_or(input, |_| "NULL");
    Ok(match original {
        DbValue::Null | DbValue::Text(_) => DbValue::Text(text.to_string()),
        DbValue::Bool(_) => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "1" => DbValue::Bool(true),
            "false" | "0" => DbValue::Bool(false),
            _ => anyhow::bail!("Expected true or false"),
        },
        DbValue::Int(_) => DbValue::Int(text.trim().parse().context("Expected an integer")?),
        DbValue::Float(_) => {
            let value = text.trim().parse::<f64>().context("Expected a number")?;
            if !value.is_finite() {
                anyhow::bail!("Number must be finite");
            }
            DbValue::Float(value)
        }
        DbValue::Json(_) => {
            let parsed: serde_json::Value =
                serde_json::from_str(text).context("Expected valid JSON")?;
            DbValue::Json(parsed.to_string())
        }
        DbValue::Bytes(_) => {
            let text = text.trim();
            if text.len() % 2 != 0 {
                anyhow::bail!("Binary values must contain an even number of hex digits");
            }
            let bytes = (0..text.len())
                .step_by(2)
                .map(|index| {
                    u8::from_str_radix(&text[index..index + 2], 16)
                        .context("Expected hexadecimal bytes")
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            DbValue::Bytes(bytes)
        }
        DbValue::DateTime(_) => DbValue::DateTime(text.to_string()),
    })
}
static LIGHT_THEME: AtomicBool = AtomicBool::new(false);
pub fn initialize_theme(
    appearance: gpui_kit::WindowAppearance,
    settings: &crate::config::settings::AppSettings,
) {
    let light = if settings.follow_system {
        matches!(
            appearance,
            gpui_kit::WindowAppearance::Light | gpui_kit::WindowAppearance::VibrantLight
        )
    } else {
        settings.light_theme
    };
    LIGHT_THEME.store(light, Ordering::Relaxed);
}

fn theme_rgb(color: u32) -> Rgba {
    if !LIGHT_THEME.load(Ordering::Relaxed) {
        return rgb(color);
    }
    let mapped = match color {
        0x111318 => 0xf5f6f8,
        0x171a20 => 0xf7f8fa,
        0x171b21 => 0xf2f4f7,
        0x191c22 => 0xffffff,
        0x1a2028 => 0xf8f9fb,
        0x1b1e25 => 0xe8ebf0,
        0x1d222a => 0xf0f2f6,
        0x20242c => 0xffffff,
        0x252a33 => 0xf0f2f6,
        0x303642 => 0xe4e7ed,
        0x30343d => 0xd7dbe3,
        0x353b46 => 0xd7dbe3,
        0x315cba => 0x2458b8,
        0x315c45 => 0xdff1e6,
        0x234638 => 0xdff1e6,
        0x293b58 => 0xdce7fb,
        0x315c68 => 0xd9ecee,
        0x35404d => 0xd7dbe3,
        0x354b68 => 0xdce7fb,
        0x3b82f6 => 0x2458b8,
        0x414957 => 0xc7ccd5,
        0x4c2928 => 0xf7e4e1,
        0x594d26 => 0xf7edcb,
        0x63352e => 0xf3dfdc,
        0x7a3e32 => 0xb74836,
        0x32a875 => 0x237c55,
        0x7fc89b => 0x237c55,
        0x788294 => 0x626a78,
        0x8b6fc0 => 0x70439d,
        0xc64b48 => 0xa33d32,
        0xd4a72c => 0x8a6200,
        0x74a7ff => 0x2458b8,
        0x7dd3a8 => 0x237c55,
        0x8bb8ff => 0x2458b8,
        0x8fb4ff => 0x2458b8,
        0x9bd39b => 0x237c55,
        0x9ca3af => 0x626a78,
        0xb6c0d1 => 0x3e4654,
        0xbac2cf => 0x3e4654,
        0xc6a0f6 => 0x7547a5,
        0xd5dbe5 => 0x3e4654,
        0xe7b879 => 0x97610f,
        0xe58c7f => 0xa33d32,
        0xe7a18c => 0xa33d32,
        0xe5e7eb => 0x1e2430,
        0x454b57 => 0xc7ccd5,
        _ => color,
    };
    rgb(mapped)
}
fn environment_color(environment: &str) -> Rgba {
    match environment.to_ascii_lowercase().as_str() {
        "local" => theme_rgb(0x32a875),
        "development" | "dev" => theme_rgb(0x315cba),
        "staging" | "stage" => theme_rgb(0xd4a72c),
        "production" | "prod" => theme_rgb(0xc64b48),
        _ => theme_rgb(0x8b6fc0),
    }
}

fn environment_badge_color(environment: &str) -> Rgba {
    if !LIGHT_THEME.load(Ordering::Relaxed) {
        return environment_color(environment);
    }
    match environment.to_ascii_lowercase().as_str() {
        "local" => rgb(0xdff1e6),
        "development" | "dev" => rgb(0xdce7fb),
        "staging" | "stage" => rgb(0xf7edcb),
        "production" | "prod" => rgb(0xf7e4e1),
        _ => rgb(0xeee4f7),
    }
}

fn environment_badge_text_color() -> Rgba {
    if LIGHT_THEME.load(Ordering::Relaxed) {
        theme_rgb(0xe5e7eb)
    } else {
        theme_rgb(0x111318)
    }
}

fn get_database_password(
    config: &ConnectionConfig,
) -> anyhow::Result<Option<zeroize::Zeroizing<String>>> {
    keyring::get_password_if_present(&config.id)
        .with_context(|| {
            format!(
                "Could not read the saved password for {} from the system credential store",
                config.name
            )
        })
        .map(|password| password.map(zeroize::Zeroizing::new))
}

fn history_database_name(config: &ConnectionConfig) -> String {
    match &config.kind {
        DatabaseKind::Sqlite => config.sqlite_path.clone().unwrap_or_else(|| "main".into()),
        DatabaseKind::Clickhouse => config.database.clone().unwrap_or_else(|| "default".into()),
        DatabaseKind::Redis => config.database.clone().unwrap_or_else(|| "0".into()),
        DatabaseKind::SqlServer => config.database.clone().unwrap_or_else(|| "master".into()),
        DatabaseKind::MongoDb => config.database.clone().unwrap_or_else(|| "test".into()),
        _ => config.database.clone().unwrap_or_default(),
    }
}

fn include_demo_connection(mut configs: Vec<ConnectionConfig>) -> Vec<ConnectionConfig> {
    if !configs.iter().any(|config| config.is_demo) {
        configs.insert(0, ConnectionConfig::demo());
    }
    configs
}

fn rebase_synced_connections(
    imported: &[ConnectionConfig],
    before_import: &[ConnectionConfig],
    current: &[ConnectionConfig],
) -> Vec<ConnectionConfig> {
    let before_by_id = before_import
        .iter()
        .map(|config| (config.id.as_str(), config))
        .collect::<HashMap<_, _>>();
    let current_by_id = current
        .iter()
        .map(|config| (config.id.as_str(), config))
        .collect::<HashMap<_, _>>();
    let mut rebased = imported.to_vec();

    for before in before_import {
        match current_by_id.get(before.id.as_str()) {
            None => rebased.retain(|config| config.id != before.id),
            Some(current) if !rebased.iter().any(|config| config.id == before.id) => {
                rebased.push((**current).clone());
            }
            Some(_) => {}
        }
    }
    for local in current {
        if before_by_id
            .get(local.id.as_str())
            .is_some_and(|before| *before == local)
        {
            continue;
        }
        if let Some(imported) = rebased.iter_mut().find(|config| config.id == local.id) {
            *imported = local.clone();
        } else {
            rebased.push(local.clone());
        }
    }
    rebased
}

#[derive(Clone)]
struct Active {
    config: ConnectionConfig,
    driver: Arc<dyn DatabaseDriver>,
}
async fn load_object_catalog(
    driver: &dyn DatabaseDriver,
    database: &str,
) -> anyhow::Result<(
    Vec<String>,
    std::collections::BTreeSet<String>,
    Vec<String>,
    Vec<String>,
)> {
    let mut tables = driver.list_tables(database).await?;
    let views = driver.list_views(database).await?;
    let view_names = views.iter().cloned().collect();
    tables.extend(views);
    tables.sort_unstable();
    tables.dedup();
    Ok((
        tables,
        view_names,
        driver.list_indexes(database).await?,
        driver.list_functions(database).await?,
    ))
}
fn inspector_image(value: &DbValue) -> Option<(ImageFormat, Vec<u8>)> {
    let DbValue::Bytes(bytes) = value else {
        return None;
    };
    let format = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        ImageFormat::Png
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        ImageFormat::Jpeg
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        ImageFormat::Gif
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        ImageFormat::Webp
    } else if bytes.starts_with(b"BM") {
        ImageFormat::Bmp
    } else {
        return None;
    };
    Some((format, bytes.clone()))
}

fn format_inspector_datetime(raw: &str) -> Option<String> {
    if let Ok(value) = chrono::DateTime::parse_from_rfc3339(raw) {
        return Some(value.format("%Y-%m-%d %H:%M:%S%.3f %:z").to_string());
    }
    ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f"]
        .into_iter()
        .find_map(|format| chrono::NaiveDateTime::parse_from_str(raw, format).ok())
        .map(|value| {
            format!(
                "{} (timezone unspecified)",
                value.format("%Y-%m-%d %H:%M:%S%.3f")
            )
        })
}

fn export_cancelled_notice(operation: &str, error: &anyhow::Error) -> String {
    let detail = format!("{error:#}");
    if detail.contains("database cancellation failed") {
        format!(
            "{operation} cancelled, but the database query may still be running; incomplete file removed: {detail}"
        )
    } else {
        format!("{operation} cancelled; incomplete file removed")
    }
}

fn inspector_value(value: &DbValue) -> String {
    match value {
        DbValue::Json(raw) => serde_json::from_str::<serde_json::Value>(raw)
            .ok()
            .and_then(|v| serde_json::to_string_pretty(&v).ok())
            .unwrap_or_else(|| raw.clone()),
        DbValue::Text(raw) => {
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(raw) {
                serde_json::to_string_pretty(&json).unwrap_or_else(|_| raw.clone())
            } else {
                format_inspector_datetime(raw)
                    .unwrap_or_else(|| grid_cell_label(&DbValue::Text(raw.clone())))
            }
        }
        DbValue::Bytes(bytes) => bytes
            .chunks(16)
            .enumerate()
            .map(|(line, chunk)| {
                let hex = chunk
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                let ascii = chunk
                    .iter()
                    .map(|byte| {
                        if (0x20..=0x7e).contains(byte) {
                            *byte as char
                        } else {
                            '.'
                        }
                    })
                    .collect::<String>();
                format!("{:08x}  {:<47}  |{}|", line * 16, hex, ascii,)
            })
            .collect::<Vec<_>>()
            .join("\n"),
        DbValue::DateTime(raw) => format_inspector_datetime(raw).unwrap_or_else(|| raw.clone()),
        _ => value.display(),
    }
}

#[derive(Clone)]
enum GridRowSelection {
    Query {
        rows: Arc<Vec<Vec<DbValue>>>,
        index: usize,
    },
    Owned(Arc<Vec<DbValue>>),
}

impl GridRowSelection {
    fn values(&self) -> &[DbValue] {
        match self {
            Self::Query { rows, index } => &rows[*index],
            Self::Owned(values) => values,
        }
    }
}

fn visible_grid_columns(
    columns: &[crate::db::Column],
    hidden: &BTreeSet<String>,
    widths: &BTreeMap<String, f32>,
    frozen: &BTreeSet<String>,
    scroll_offset: f32,
    viewport_width: f32,
) -> (BTreeSet<usize>, f32, f32) {
    let scrollable = columns
        .iter()
        .enumerate()
        .filter(|(_, column)| !hidden.contains(&column.name) && !frozen.contains(&column.name))
        .map(|(index, column)| {
            (
                index,
                widths.get(&column.name).copied().unwrap_or(160.).max(1.),
            )
        })
        .collect::<Vec<_>>();
    if scrollable.is_empty() {
        return (BTreeSet::new(), 0., 0.);
    }

    // Overscan keeps partially visible cells rendered during trackpad scrolls.
    let left = (scroll_offset.max(0.) - 360.).max(0.);
    let right = scroll_offset.max(0.) + viewport_width.max(400.) + 360.;
    let mut cursor = 0.;
    let mut visible = BTreeSet::new();
    let mut first_visible = None;
    let mut last_visible = None;
    for (index, width) in &scrollable {
        let start = cursor;
        let end = start + width;
        if end >= left && start <= right {
            visible.insert(*index);
            first_visible.get_or_insert(start);
            last_visible = Some(end);
        }
        cursor = end;
    }
    if visible.is_empty() {
        let target = scroll_offset.max(0.);
        let mut position = 0.;
        let nearest = scrollable
            .iter()
            .find(|(_, width)| {
                let inside = target <= position + *width;
                position += *width;
                inside
            })
            .or_else(|| scrollable.last())
            .map(|(index, _)| *index)
            .unwrap_or(scrollable[0].0);
        visible.insert(nearest);
    }
    let first_index = visible.first().copied().unwrap();
    let last_index = visible.last().copied().unwrap();
    let mut leading = 0.;
    let mut trailing = 0.;
    let mut started = false;
    for (index, width) in scrollable {
        if index == first_index {
            started = true;
        }
        if !started {
            leading += width;
        } else if index > last_index {
            trailing += width;
        }
    }
    let _ = (first_visible, last_visible);
    (visible, leading, trailing)
}

fn render_json_inspector(
    value: &serde_json::Value,
    path: String,
    depth: usize,
    collapsed: &BTreeSet<String>,
    panel: WeakEntity<CellInspectorDockPanel>,
) -> Div {
    let entries = match value {
        serde_json::Value::Object(object) => Some(
            object
                .iter()
                .map(|(key, value)| (Some(key.clone()), value))
                .collect::<Vec<_>>(),
        ),
        serde_json::Value::Array(array) => Some(
            array
                .iter()
                .enumerate()
                .map(|(index, value)| (Some(index.to_string()), value))
                .collect::<Vec<_>>(),
        ),
        _ => None,
    };
    let Some(entries) = entries else {
        let (formatted, color) = match value {
            serde_json::Value::String(value) => (
                serde_json::to_string(value).unwrap_or_else(|_| format!("\"{value}\"")),
                0x9bd39b,
            ),
            serde_json::Value::Number(_) => (value.to_string(), 0xe7b879),
            serde_json::Value::Bool(_) => (value.to_string(), 0xc6a0f6),
            serde_json::Value::Null => ("null".into(), 0x9ca3af),
            _ => (value.to_string(), 0xb6c0d1),
        };
        let mut row = div().flex().gap_1().pl(px(4. + depth as f32 * 12.));
        if !path.is_empty() {
            let label = path.rsplit('/').next().unwrap_or("").to_string();
            row = row.child(div().text_color(theme_rgb(0x8bb8ff)).child(label));
        }
        return row.child(div().text_color(theme_rgb(color)).child(formatted));
    };

    let is_object = value.is_object();
    let open = if is_object { "{" } else { "[" };
    let close = if is_object { "}" } else { "]" };
    let is_collapsed = collapsed.contains(&path);
    let marker = if is_collapsed { "▸" } else { "▾" };
    let summary = if is_object {
        format!("{{ … }}  {} keys", entries.len())
    } else {
        format!("[ … ]  {} items", entries.len())
    };
    let toggle_panel = panel.clone();
    let toggle_path = path.clone();
    let mut container = div().flex().flex_col();
    let mut header = div()
        .flex()
        .gap_1()
        .pl(px(4. + depth as f32 * 12.))
        .cursor_pointer()
        .id(format!("inspector-json-fold-{path}"))
        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
            let path = toggle_path.clone();
            let _ = toggle_panel.update(app, |panel, cx| {
                if !panel.collapsed_json.remove(&path) {
                    panel.collapsed_json.insert(path);
                }
                cx.notify();
            });
        })
        .child(div().text_color(theme_rgb(0x9ca3af)).child(marker));
    if !path.is_empty() {
        let label = path.rsplit('/').next().unwrap_or("").to_string();
        header = header.child(div().text_color(theme_rgb(0x8bb8ff)).child(label));
    }
    header = header.child(
        div()
            .text_color(theme_rgb(0xb6c0d1))
            .child(if is_collapsed { summary } else { open.into() }),
    );
    container = container.child(header);
    if !is_collapsed {
        for (key, child) in entries {
            let child_key = key.as_deref().unwrap_or("");
            let escaped_key = child_key.replace('~', "~0").replace('/', "~1");
            let child_path = format!("{path}/{escaped_key}");
            let child_element =
                render_json_inspector(child, child_path, depth + 1, collapsed, panel.clone());
            container = container.child(child_element);
        }
        container = container.child(
            div()
                .pl(px(4. + depth as f32 * 12.))
                .text_color(theme_rgb(0xb6c0d1))
                .child(close),
        );
    }
    container
}
fn tsv_field(value: &DbValue) -> String {
    let value = match value {
        DbValue::Null => "NULL".to_string(),
        DbValue::Text(text) if text.is_empty() => String::new(),
        _ => value.display(),
    };
    if value.contains(['\t', '\r', '\n', '"']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value
    }
}
fn grid_cell_label(value: &DbValue) -> String {
    match value {
        DbValue::Null => "NULL".into(),
        DbValue::Text(text) if text.is_empty() => "\"\"".into(),
        DbValue::Text(text) if text.chars().all(char::is_whitespace) => text
            .chars()
            .map(|character| match character {
                ' ' => "␠",
                '\t' => "⇥",
                '\n' => "↵",
                '\r' => "␍",
                '\u{00a0}' | '\u{202f}' => "⍽",
                _ => "␣",
            })
            .collect(),
        _ => value.display(),
    }
}
fn matching_sql_brackets(
    sql: &str,
    cursor: usize,
    kind: &DatabaseKind,
) -> Option<(std::ops::Range<usize>, std::ops::Range<usize>)> {
    let bytes = sql.as_bytes();
    let is_bracket = |byte: u8| matches!(byte, b'(' | b')' | b'[' | b']' | b'{' | b'}');
    let candidates = [
        cursor.min(bytes.len()),
        cursor.saturating_sub(1).min(bytes.len()),
    ];
    let target = candidates
        .into_iter()
        .find(|index| *index < bytes.len() && is_bracket(bytes[*index]))?;
    let opening_for = |close| match close {
        b')' => Some(b'('),
        b']' => Some(b'['),
        b'}' => Some(b'{'),
        _ => None,
    };
    let closing_for = |open| match open {
        b'(' => Some(b')'),
        b'[' => Some(b']'),
        b'{' => Some(b'}'),
        _ => None,
    };
    let mut stack: Vec<(u8, usize)> = Vec::new();
    let mut quote = None;
    let mut backslash_escapes_quote = false;
    let mut block_comment = false;
    let mut dollar_delimiter: Option<Vec<u8>> = None;
    let mut index = 0;
    while index < bytes.len() {
        if let Some(delimiter) = &dollar_delimiter {
            if bytes[index..].starts_with(delimiter) {
                index += delimiter.len();
                dollar_delimiter = None;
                continue;
            }
            index += 1;
            continue;
        }
        if block_comment {
            if bytes[index..].starts_with(b"*/") {
                block_comment = false;
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if let Some(delimiter) = quote {
            if bytes[index] == b'\\' && backslash_escapes_quote {
                index = (index + 2).min(bytes.len());
                continue;
            }
            if bytes[index] == delimiter {
                if bytes.get(index + 1) == Some(&delimiter) {
                    index += 2;
                } else {
                    quote = None;
                    backslash_escapes_quote = false;
                    index += 1;
                }
            } else {
                index += 1;
            }
            continue;
        }
        let hash_operator = bytes.get(index + 1).is_some_and(|next| {
            matches!(
                *next,
                b'>' | b'-' | b'!' | b'~' | b'@' | b'#' | b'$' | b'%' | b'^' | b'&' | b'|' | b'?'
            )
        });
        if bytes[index..].starts_with(b"--")
            || (bytes[index] == b'#' && *kind != DatabaseKind::SqlServer && !hash_operator)
        {
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if bytes[index..].starts_with(b"/*") {
            block_comment = true;
            index += 2;
            continue;
        }
        if *kind == DatabaseKind::SqlServer && bytes[index] == b'[' {
            index += 1;
            while index < bytes.len() {
                if bytes[index] == b']' {
                    if bytes.get(index + 1) == Some(&b']') {
                        index += 2;
                    } else {
                        index += 1;
                        break;
                    }
                } else {
                    index += 1;
                }
            }
            continue;
        }
        if bytes[index] == b'$' {
            let mut end = index + 1;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            if bytes.get(end) == Some(&b'$') {
                dollar_delimiter = Some(bytes[index..=end].to_vec());
                index = end + 1;
                continue;
            }
        }
        if matches!(bytes[index], b'\'' | b'"' | b'`') {
            quote = Some(bytes[index]);
            backslash_escapes_quote = *kind == DatabaseKind::Mysql
                || (*kind == DatabaseKind::Postgres
                    && bytes[index] == b'\''
                    && index > 0
                    && matches!(bytes[index - 1], b'E' | b'e')
                    && (index < 2
                        || !(bytes[index - 2].is_ascii_alphanumeric()
                            || matches!(bytes[index - 2], b'_' | b'$')
                            || bytes[index - 2] >= 0x80)));
            index += 1;
            continue;
        }
        if let Some(open) = closing_for(bytes[index]) {
            stack.push((open, index));
        } else if let Some(open) = opening_for(bytes[index]) {
            if stack
                .last()
                .is_some_and(|(candidate, _)| *candidate == open)
            {
                let (_, opening) = stack.pop().unwrap();
                if opening == target || index == target {
                    return Some((opening..opening + 1, index..index + 1));
                }
            }
        }
        index += 1;
    }
    None
}

fn format_rows_copy(
    format: &str,
    columns: &[String],
    rows: &[Vec<DbValue>],
    kind: &DatabaseKind,
) -> anyhow::Result<String> {
    format_rows_copy_into(format, columns, rows, kind, "exported_data")
}

fn format_rows_copy_into(
    format: &str,
    columns: &[String],
    rows: &[Vec<DbValue>],
    kind: &DatabaseKind,
    table: &str,
) -> anyhow::Result<String> {
    format_rows_copy_into_with_schema(format, columns, rows, kind, table, None, None)
}

fn format_rows_copy_into_with_schema(
    format: &str,
    columns: &[String],
    rows: &[Vec<DbValue>],
    kind: &DatabaseKind,
    table: &str,
    namespace: Option<&str>,
    table_schema: Option<&crate::db::schema::TableSchema>,
) -> anyhow::Result<String> {
    if format == "tsv" {
        return Ok(rows
            .iter()
            .map(|values| values.iter().map(tsv_field).collect::<Vec<_>>().join("\t"))
            .collect::<Vec<_>>()
            .join("\n"));
    }
    if format == "markdown" {
        let header = columns
            .iter()
            .map(|column| {
                column
                    .replace('\\', "\\\\")
                    .replace('|', "\\|")
                    .replace(['\r', '\n'], " ")
            })
            .collect::<Vec<_>>()
            .join(" | ");
        let separator = vec!["---"; columns.len()].join(" | ");
        let values = rows
            .iter()
            .map(|row| {
                let values = row
                    .iter()
                    .map(|value| {
                        value
                            .display()
                            .replace('\\', "\\\\")
                            .replace('|', "\\|")
                            .replace(['\r', '\n'], "<br>")
                    })
                    .collect::<Vec<_>>()
                    .join(" | ");
                format!("| {values} |")
            })
            .collect::<Vec<_>>()
            .join("\n");
        return Ok(format!("| {header} |\n| {separator} |\n{values}"));
    }
    let result = QueryResultSet {
        columns: columns
            .iter()
            .cloned()
            .map(|name| crate::db::Column { name })
            .collect(),
        rows: std::sync::Arc::new(rows.to_vec()),
        affected_rows: 0,
    };
    match format {
        "csv" => Ok(String::from_utf8(export::to_csv(&result)?)?),
        "json" => export::to_json(&result),
        "sql" if table == "exported_data" => export::to_sql_insert(&result, kind),
        "sql" if let Some(schema) = table_schema.filter(|schema| schema.name == table) => {
            export::to_sql_insert_for_schema(&result, kind, namespace, table, schema)
        }
        "sql" => export::to_sql_insert_into(&result, kind, table),
        _ => anyhow::bail!("unsupported row copy format"),
    }
}
pub struct Workspace {
    settings_snapshot: crate::config::settings::AppSettings,
    configs: Vec<ConnectionConfig>,
    collapsed_connection_folders: BTreeSet<String>,
    active: Option<Active>,
    runtime: Arc<AppRuntime>,
    plugin_manager: Option<gpui_shell::plugin::PluginManager>,
    plugin_runtime: Option<Rc<gpui_shell::ShellRuntime>>,
    plugin_formatters: crate::plugin_api::SharedCellFormatters,
    plugin_rows: crate::plugin_api::SharedRows,
    plugin_rows_cache_key: Option<PluginRowsCacheKey>,
    plugin_catalog: Vec<PluginCatalogItem>,
    plugin_manager_open: bool,
    plugin_manager_error: Option<String>,
    opened_plugins: BTreeSet<String>,
    shortcut_overrides_open: bool,
    shortcut_overrides_input: Option<Entity<InputState>>,
    vim_mode_enabled: bool,
    vim_insert_mode: bool,
    bracket_decorations: Option<gpui_kit::component::input::RangeDecorationCollection>,
    dock_area: Option<Entity<DockArea>>,
    sidebar_panel: Option<Entity<SidebarDockPanel>>,
    data_grid_panel: Option<Entity<WorkspaceViewDockPanel>>,
    structure_dock_panel: Option<Entity<WorkspaceViewDockPanel>>,
    structure_request_revision: Arc<AtomicU64>,
    raw_log_panel: Option<Entity<RawLogDockPanel>>,
    inspector_panel: Option<Entity<CellInspectorDockPanel>>,
    dock_layout_state: Option<DockAreaState>,
    dock_layout_revision: Arc<AtomicU64>,
    dock_layout_subscription: Option<Subscription>,
    input: Option<Entity<EditorState>>,
    query_tabs: Vec<QueryTab>,
    completion_provider: Rc<SqlCompletionProvider>,
    active_tab_index: usize,
    next_tab_number: usize,
    uri_input: Option<Entity<InputState>>,
    connection_form_open: bool,
    connection_form_kind: u8,
    connection_ssl_mode: u8,
    connection_form_read_only: bool,
    editing_connection_id: Option<String>,
    connection_name_input: Option<Entity<InputState>>,
    connection_host_input: Option<Entity<InputState>>,
    connection_port_input: Option<Entity<InputState>>,
    connection_user_input: Option<Entity<InputState>>,
    connection_password_input: Option<Entity<InputState>>,
    connection_database_input: Option<Entity<InputState>>,
    connection_path_input: Option<Entity<InputState>>,
    connection_ssl_ca_input: Option<Entity<InputState>>,
    connection_ssl_cert_input: Option<Entity<InputState>>,
    connection_ssl_key_input: Option<Entity<InputState>>,
    folder_input: Option<Entity<InputState>>,
    font_family_input: Option<Entity<InputState>>,
    connection_file_input: Option<Entity<InputState>>,
    connection_sync_passphrase_input: Option<Entity<InputState>>,
    connection_sync_folder_input: Option<Entity<InputState>>,
    ai_endpoint_input: Option<Entity<InputState>>,
    ai_model_input: Option<Entity<InputState>>,
    ai_api_key_input: Option<Entity<InputState>>,
    object_filter_input: Option<Entity<InputState>>,
    history_filter_input: Option<Entity<InputState>>,
    snippet_name_input: Option<Entity<InputState>>,
    find_input: Option<Entity<InputState>>,
    replace_input: Option<Entity<InputState>>,
    find_replace_open: bool,
    find_regex: bool,
    find_case_sensitive: bool,
    filter_input: Option<Entity<InputState>>,
    condition_value_input: Option<Entity<InputState>>,
    condition_column: Option<String>,
    condition_operator: usize,
    visual_conditions: Vec<String>,
    selected_table: Arc<Mutex<Option<String>>>,
    selected_table_is_view: bool,
    page_offset: u64,
    page_size: u32,
    grid_total_rows: Option<u64>,
    grid_has_more: bool,
    estimated_count: bool,
    order_by: Vec<(String, bool)>,
    hidden_columns: std::collections::BTreeSet<String>,
    column_widths: BTreeMap<String, f32>,
    frozen_columns: BTreeSet<String>,
    grid_horizontal_scroll: ScrollHandle,
    grid_vertical_scroll: UniformListScrollHandle,
    output: Arc<Mutex<String>>,
    results: Arc<Mutex<Vec<QueryResultSet>>>,
    import_preview: Option<ImportPreview>,
    import_error_log: Option<Vec<u8>>,
    import_conflict: import::ConflictStrategy,
    import_encoding: import::TextEncoding,
    sql_dump_mode: export::SqlDumpMode,
    selected_result: usize,
    notice: Arc<Mutex<String>>,
    state: AppState,
    history_entries: Vec<HistoryEntry>,
    favorite_entries: Vec<HistoryEntry>,
    snippet_entries: Vec<SqlSnippet>,
    requested_history_filter: Option<String>,
    history_load_revision: Arc<AtomicU64>,
    objects: Arc<Mutex<Vec<String>>>,
    object_views: Arc<Mutex<std::collections::BTreeSet<String>>>,
    object_indexes: Arc<Mutex<Vec<String>>>,
    object_functions: Arc<Mutex<Vec<String>>>,
    object_catalog_loading: bool,
    tables_loaded: bool,
    indexes_loaded: bool,
    functions_loaded: bool,
    tables_expanded: bool,
    indexes_expanded: bool,
    functions_expanded: bool,
    databases: Vec<String>,
    schemas: Vec<String>,
    active_schema: Option<String>,
    database_catalog_connection_id: Option<String>,
    connection_server_version: Option<String>,
    connection_latency_ms: Option<u64>,
    inspector: Arc<
        Mutex<
            Option<(
                String,
                String,
                String,
                String,
                Option<(ImageFormat, Vec<u8>)>,
            )>,
        >,
    >,
    selected_row: Arc<Mutex<Option<(Vec<String>, Vec<DbValue>)>>>,
    selected_grid_row: Arc<Mutex<Option<usize>>>,
    selected_grid_anchor: Arc<Mutex<Option<(usize, usize)>>>,
    selected_grid_range: Arc<Mutex<Option<(usize, usize, usize, usize)>>>,
    grid_query: bool,
    editing_cell: Option<(usize, usize)>,
    grid_edit_input: Option<Entity<InputState>>,
    ddl_table_input: Option<Entity<InputState>>,
    ddl_column_input: Option<Entity<InputState>>,
    ddl_index_input: Option<Entity<InputState>>,
    ddl_draft_open: bool,
    ddl_pending_sql: Option<String>,
    ddl_new_table: bool,
    ddl_columns: Vec<String>,
    ddl_column_changes: Vec<DdlColumnChange>,
    ddl_drop_columns: Vec<String>,
    ddl_indexes: Vec<(String, Vec<String>, bool)>,
    ddl_drop_indexes: Vec<String>,
    staged_row_edits: BTreeMap<usize, StagedRowEdit>,
    staged_row_deletions: BTreeMap<usize, (Vec<String>, Vec<DbValue>)>,
    staged_row_inserts: Vec<StagedRowInsert>,
    grid_undo_history: Vec<GridDraftSnapshot>,
    grid_focus_handle: RefCell<Option<FocusHandle>>,
    grid_sql_preview: Option<String>,
    danger_pending: bool,
    pending_sql: Option<String>,
    pending_restore_path: Option<std::path::PathBuf>,
    schema: Arc<Mutex<Option<TableSchema>>>,
    schema_diffs: Arc<Mutex<Option<Vec<crate::db::schema_diff::SchemaDiff>>>>,
    schema_diff_revision: Arc<AtomicU64>,
    er_diagram: Arc<Mutex<Option<crate::db::erd::ErDiagram>>>,
    er_diagram_revision: Arc<AtomicU64>,
    structure_tab: usize,
    structure_ddl_editor: Option<(String, String, Entity<EditorState>)>,
    palette_open: bool,
    palette_input: Option<Entity<InputState>>,
    query_cancel: Option<tokio_util::sync::CancellationToken>,
    export_cancel: Option<tokio_util::sync::CancellationToken>,
    export_progress: Arc<AtomicU64>,
    is_running: bool,
    query_started_at: Option<std::time::Instant>,
    pending_explain: Option<bool>,
    plan_text: Arc<Mutex<Option<String>>>,
    is_importing: bool,
    restore_cancel: Option<tokio_util::sync::CancellationToken>,
    sidebar_visible: bool,
    sidebar_history_tab: bool,
    sidebar_width: f32,
    center_view: u8,
    inspector_visible: bool,
    inspector_width: f32,
    result_panel_height: f32,
    light_theme: bool,
    follow_system_theme: bool,
    formatter_lowercase_keywords: bool,
    formatter_indent_width: u8,
    editor_font_size: u8,
    grid_row_height: u8,
    editor_font_family: String,
    perf_scroll_config: Option<crate::perf_harness::ScrollConfig>,
    perf_scroll_row: usize,
    draft_revision: Arc<AtomicU64>,
    settings_revision: Arc<AtomicU64>,
    grid_request_revision: Arc<AtomicU64>,
    connection_revision: Arc<AtomicU64>,
    connection_persist_revision: Arc<AtomicU64>,
    sync_monitor_started: bool,
    sync_file_stamp: Arc<Mutex<Option<crate::config::sync::FileStamp>>>,
    ai_settings_open: bool,
    ai_response: Arc<Mutex<Option<String>>>,
    ai_request_revision: Arc<AtomicU64>,
    ai_request_running: bool,
    draft_subscription: Option<Subscription>,
    filter_subscription: Option<Subscription>,
    restored_drafts: Vec<String>,
}
impl Workspace {
    pub fn from_settings(settings: crate::config::settings::AppSettings) -> Self {
        // Load small local configuration before the first frame. Deferring this
        // to an async task can leave GPUI parked on the loading view on startup.
        let settings_snapshot = settings.clone();
        let perf_scroll_config = crate::perf_harness::scroll_config();
        LIGHT_THEME.store(settings.light_theme, Ordering::Relaxed);
        let mut configs = connection::load_connections().unwrap_or_default();
        configs.insert(0, ConnectionConfig::demo());
        let dock_layout_state = if perf_scroll_config.is_some() {
            None
        } else {
            crate::config::settings::load_dock_layout()
                .and_then(|layout| serde_json::from_str(&layout).ok())
        };
        let restored_drafts = if perf_scroll_config.is_some() {
            vec!["-- Tabula synthetic scroll benchmark".into()]
        } else {
            crate::config::settings::load_drafts()
        };
        let objects = Arc::new(Mutex::new(Vec::new()));
        let object_views = Arc::new(Mutex::new(std::collections::BTreeSet::new()));
        let object_indexes = Arc::new(Mutex::new(Vec::new()));
        let object_functions = Arc::new(Mutex::new(Vec::new()));
        let completion_provider = Rc::new(SqlCompletionProvider::new(objects.clone()));
        Self {
            settings_snapshot,
            configs,
            collapsed_connection_folders: BTreeSet::new(),
            active: None,
            runtime: Arc::new(AppRuntime::new()),
            plugin_manager: None,
            plugin_runtime: None,
            plugin_formatters: Arc::new(Mutex::new(Vec::new())),
            plugin_rows: Arc::new(Mutex::new(Vec::new())),
            plugin_rows_cache_key: None,
            plugin_catalog: Vec::new(),
            plugin_manager_open: false,
            plugin_manager_error: None,
            opened_plugins: BTreeSet::new(),
            shortcut_overrides_open: false,
            shortcut_overrides_input: None,
            vim_mode_enabled: settings.vim_mode_enabled,
            vim_insert_mode: false,
            bracket_decorations: None,
            dock_area: None,
            sidebar_panel: None,
            data_grid_panel: None,
            structure_dock_panel: None,
            structure_request_revision: Arc::new(AtomicU64::new(0)),
            raw_log_panel: None,
            inspector_panel: None,
            dock_layout_state,
            dock_layout_revision: Arc::new(AtomicU64::new(0)),
            dock_layout_subscription: None,
            input: None,
            query_tabs: Vec::new(),
            completion_provider,
            active_tab_index: 0,
            next_tab_number: 0,
            uri_input: None,
            connection_form_open: false,
            connection_form_kind: 1,
            connection_ssl_mode: 0,
            connection_form_read_only: false,
            editing_connection_id: None,
            connection_name_input: None,
            connection_host_input: None,
            connection_port_input: None,
            connection_user_input: None,
            connection_password_input: None,
            connection_database_input: None,
            connection_path_input: None,
            connection_ssl_ca_input: None,
            connection_ssl_cert_input: None,
            connection_ssl_key_input: None,
            folder_input: None,
            font_family_input: None,
            connection_file_input: None,
            connection_sync_passphrase_input: None,
            connection_sync_folder_input: None,
            ai_endpoint_input: None,
            ai_model_input: None,
            ai_api_key_input: None,
            object_filter_input: None,
            history_filter_input: None,
            snippet_name_input: None,
            find_input: None,
            replace_input: None,
            find_replace_open: false,
            find_regex: false,
            find_case_sensitive: true,
            filter_input: None,
            condition_value_input: None,
            condition_column: None,
            condition_operator: 0,
            visual_conditions: Vec::new(),
            selected_table: Arc::new(Mutex::new(None)),
            selected_table_is_view: false,
            page_offset: 0,
            page_size: 200,
            grid_total_rows: None,
            grid_has_more: false,
            estimated_count: false,
            order_by: Vec::new(),
            hidden_columns: std::collections::BTreeSet::new(),
            column_widths: BTreeMap::new(),
            frozen_columns: BTreeSet::new(),
            grid_horizontal_scroll: ScrollHandle::new(),
            grid_vertical_scroll: UniformListScrollHandle::new(),
            output: Arc::new(Mutex::new(String::new())),
            results: Arc::new(Mutex::new(vec![])),
            import_preview: None,
            import_error_log: None,
            import_conflict: import::ConflictStrategy::Abort,
            import_encoding: import::TextEncoding::Utf8,
            sql_dump_mode: export::SqlDumpMode::StructureAndData,
            selected_result: 0,
            notice: Arc::new(Mutex::new("Disconnected".into())),
            state: AppState::default(),
            history_entries: Vec::new(),
            favorite_entries: Vec::new(),
            snippet_entries: Vec::new(),
            requested_history_filter: None,
            history_load_revision: Arc::new(AtomicU64::new(0)),
            objects,
            object_views,
            object_indexes,
            object_functions,
            object_catalog_loading: false,
            tables_loaded: false,
            indexes_loaded: false,
            functions_loaded: false,
            tables_expanded: false,
            indexes_expanded: false,
            functions_expanded: false,
            databases: Vec::new(),
            schemas: Vec::new(),
            active_schema: None,
            database_catalog_connection_id: None,
            connection_server_version: None,
            connection_latency_ms: None,
            inspector: Arc::new(Mutex::new(None)),
            selected_row: Arc::new(Mutex::new(None)),
            selected_grid_row: Arc::new(Mutex::new(None)),
            selected_grid_anchor: Arc::new(Mutex::new(None)),
            selected_grid_range: Arc::new(Mutex::new(None)),
            grid_query: false,
            editing_cell: None,
            grid_edit_input: None,
            ddl_table_input: None,
            ddl_column_input: None,
            ddl_index_input: None,
            ddl_draft_open: false,
            ddl_pending_sql: None,
            ddl_new_table: false,
            ddl_columns: Vec::new(),
            ddl_column_changes: Vec::new(),
            ddl_drop_columns: Vec::new(),
            ddl_indexes: Vec::new(),
            ddl_drop_indexes: Vec::new(),
            staged_row_edits: BTreeMap::new(),
            staged_row_deletions: BTreeMap::new(),
            staged_row_inserts: Vec::new(),
            grid_undo_history: Vec::new(),
            grid_focus_handle: RefCell::new(None),
            grid_sql_preview: None,
            danger_pending: false,
            pending_sql: None,
            pending_restore_path: None,
            schema: Arc::new(Mutex::new(None)),
            schema_diffs: Arc::new(Mutex::new(None)),
            schema_diff_revision: Arc::new(AtomicU64::new(0)),
            er_diagram: Arc::new(Mutex::new(None)),
            er_diagram_revision: Arc::new(AtomicU64::new(0)),
            structure_tab: 0,
            structure_ddl_editor: None,
            palette_open: false,
            palette_input: None,
            query_cancel: None,
            export_cancel: None,
            export_progress: Arc::new(AtomicU64::new(0)),
            is_running: false,
            query_started_at: None,
            pending_explain: None,
            plan_text: Arc::new(Mutex::new(None)),
            is_importing: false,
            restore_cancel: None,
            sidebar_visible: false,
            sidebar_history_tab: false,
            sidebar_width: 250.,
            center_view: 0,
            inspector_visible: true,
            inspector_width: 240.,
            result_panel_height: settings.result_panel_height.clamp(180, 800) as f32,
            light_theme: settings.light_theme,
            follow_system_theme: settings.follow_system,
            formatter_lowercase_keywords: settings.formatter_lowercase_keywords,
            formatter_indent_width: settings.formatter_indent_width.clamp(1, 8),
            editor_font_size: settings.editor_font_size.clamp(10, 18),
            grid_row_height: match settings.grid_row_height {
                28 | 36 | 44 => settings.grid_row_height,
                _ => 32,
            },
            editor_font_family: if settings.editor_font_family.trim().is_empty() {
                "monospace".into()
            } else {
                settings.editor_font_family
            },
            perf_scroll_config,
            perf_scroll_row: 0,
            draft_revision: Arc::new(AtomicU64::new(0)),
            settings_revision: Arc::new(AtomicU64::new(0)),
            grid_request_revision: Arc::new(AtomicU64::new(0)),
            connection_revision: Arc::new(AtomicU64::new(0)),
            connection_persist_revision: Arc::new(AtomicU64::new(0)),
            sync_monitor_started: false,
            sync_file_stamp: Arc::new(Mutex::new(None)),
            ai_settings_open: false,
            ai_response: Arc::new(Mutex::new(None)),
            ai_request_revision: Arc::new(AtomicU64::new(0)),
            ai_request_running: false,
            draft_subscription: None,
            filter_subscription: None,
            restored_drafts,
        }
    }
}
impl Default for Workspace {
    fn default() -> Self {
        Self::from_settings(crate::config::settings::load())
    }
}
impl Workspace {
    fn refresh_plugin_catalog(&mut self) {
        let Some(project_dirs) = directories::ProjectDirs::from("dev", "Tabula", "Tabula") else {
            self.plugin_manager_error = Some("No application data directory is available".into());
            return;
        };
        let plugin_dir = project_dirs.data_dir().join("plugins");
        if let Err(error) = std::fs::create_dir_all(&plugin_dir) {
            self.plugin_manager_error = Some(format!(
                "Could not create plugin directory {}: {error}",
                plugin_dir.display()
            ));
            return;
        }
        let formatters = self.plugin_formatters.clone();
        let rows = self.plugin_rows.clone();
        let manager = self.plugin_manager.get_or_insert_with(|| {
            gpui_shell::plugin::PluginManager::new(vec![plugin_dir])
                .with_host_module(crate::plugin_api::host_module(formatters, rows))
                .expect("Tabula plugin host API is valid")
        });
        let diagnostics = manager
            .discover()
            .into_iter()
            .filter_map(Result::err)
            .map(|error| error.to_string())
            .collect::<Vec<_>>();
        self.plugin_catalog = manager
            .available()
            .map(|manifest| PluginCatalogItem {
                id: manifest.id().to_owned(),
                name: manifest.name().to_owned(),
                version: manifest.version().to_owned(),
                manifest: format!("{manifest:#?}"),
                error: None,
            })
            .collect();
        self.plugin_catalog
            .extend(diagnostics.into_iter().map(|error| PluginCatalogItem {
                id: String::new(),
                name: "Plugin manifest error".into(),
                version: String::new(),
                manifest: String::new(),
                error: Some(error),
            }));
        self.plugin_manager_error = None;
    }

    fn toggle_plugin_manager(&mut self, cx: &mut Context<Self>) {
        self.shortcut_overrides_open = false;
        if !self.plugin_manager_open && self.plugin_manager.is_none() {
            self.refresh_plugin_catalog();
        }
        self.plugin_manager_open = !self.plugin_manager_open;
        cx.notify();
    }

    fn load_plugin_panel(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.opened_plugins.contains(id) {
            *self.notice.lock().unwrap() = format!("Plugin `{id}` is already open");
            cx.notify();
            return;
        }
        if self.plugin_runtime.is_none() {
            let runtime = gpui_shell::components::components()
                .map_err(anyhow::Error::from)
                .and_then(|components| {
                    gpui_shell::ShellRuntime::new_with_components(&mut *cx, components)
                });
            match runtime {
                Ok(runtime) => self.plugin_runtime = Some(runtime),
                Err(error) => {
                    self.plugin_manager_error =
                        Some(format!("Could not start plugin runtime: {error}"));
                    cx.notify();
                    return;
                }
            }
        }
        let Some(runtime) = self.plugin_runtime.clone() else {
            return;
        };
        self.refresh_plugin_rows();
        let Some(manager) = self.plugin_manager.as_mut() else {
            self.plugin_manager_error =
                Some("Refresh the plugin list before loading a plugin".into());
            cx.notify();
            return;
        };
        if let Err(error) = manager.load(&runtime, id, |_| true, window, &mut *cx) {
            self.plugin_manager_error = Some(format!("Could not load plugin `{id}`: {error}"));
            cx.notify();
            return;
        }
        let Some(view) = manager.plugin(id).map(|plugin| plugin.view().clone()) else {
            return;
        };
        let panel_name = gpui_shell::dock::panel_name("tabula", id);
        let panel = cx.new(|cx| {
            gpui_shell::dock::ScriptPanel::new(panel_name, view, cx).with_closable(false)
        });
        if let Some(area) = self.dock_area.clone() {
            area.update(cx, |area, cx| {
                area.add_panel(panel, DockPlacement::Right, None, window, cx);
            });
            self.opened_plugins.insert(id.to_owned());
            self.plugin_manager_open = false;
            self.plugin_manager_error = None;
            *self.notice.lock().unwrap() = format!("Plugin `{id}` loaded into the right dock");
        } else {
            self.plugin_manager_error = Some("The workspace dock is not ready yet".into());
        }
        cx.notify();
    }

    fn refresh_plugin_rows(&mut self) {
        let results = self.results.lock().unwrap();
        let selected = results.get(self.selected_result);
        let cache_key = selected.map(|result| PluginRowsCacheKey {
            result_sets: Arc::as_ptr(&self.results) as usize,
            selected_result: self.selected_result,
            columns: result.columns.as_ptr() as usize,
            column_count: result.columns.len(),
            rows: result.rows.as_ptr() as usize,
            row_count: result.rows.len().min(1_000),
        });
        if cache_key == self.plugin_rows_cache_key {
            return;
        }
        let visible_rows = selected.map_or_else(Vec::new, |result| {
            crate::plugin_api::result_rows(
                &result.columns,
                &result.rows[..result.rows.len().min(1_000)],
            )
        });
        drop(results);
        *self.plugin_rows.lock().unwrap() = visible_rows;
        self.plugin_rows_cache_key = cache_key;
    }

    fn invalidate_plugin_rows(&mut self) {
        invalidate_plugin_rows_cache(&mut self.plugin_rows_cache_key, &self.plugin_rows);
    }

    fn save_shortcut_overrides(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.shortcut_overrides_input.as_ref() else {
            return;
        };
        let raw = input.read(cx).value().to_string();
        let overrides = match serde_json::from_str::<BTreeMap<String, String>>(&raw) {
            Ok(overrides) => overrides,
            Err(error) => {
                *self.notice.lock().unwrap() =
                    format!("Shortcut settings must be a JSON object: {error}");
                cx.notify();
                return;
            }
        };
        if overrides
            .keys()
            .any(|key| !CUSTOMIZABLE_SHORTCUTS.contains(&key.as_str()))
        {
            *self.notice.lock().unwrap() = format!(
                "Shortcut keys must be one of: {}",
                CUSTOMIZABLE_SHORTCUTS.join(", ")
            );
            cx.notify();
            return;
        }
        if !crate::config::settings::valid_shortcut_overrides(&overrides) {
            *self.notice.lock().unwrap() =
                "Shortcuts must use valid GPUI key syntax and cannot conflict with another action"
                    .into();
            cx.notify();
            return;
        }
        match crate::config::settings::set_shortcut_overrides(overrides) {
            Ok(()) => {
                *self.notice.lock().unwrap() =
                    "Shortcut overrides saved. Restart Tabula to activate them.".into()
            }
            Err(error) => {
                *self.notice.lock().unwrap() = format!("Could not save shortcuts: {error}")
            }
        }
        cx.notify();
    }

    fn activate_query_tab(&mut self, index: usize) {
        if index >= self.query_tabs.len() {
            return;
        }
        let changed = self.active_tab_index != index;
        if changed {
            if let Some(current) = self.query_tabs.get_mut(self.active_tab_index) {
                current.selected_result = self.selected_result;
            }
            self.clear_grid_inspector_selection();
        }
        self.active_tab_index = index;
        let (state, results, output, plan_text, selected_result) = {
            let tab = &self.query_tabs[index];
            (
                tab.state.clone(),
                tab.results.clone(),
                tab.output.clone(),
                tab.plan_text.clone(),
                tab.selected_result,
            )
        };
        self.input = Some(state);
        self.results = results;
        self.output = output;
        self.plan_text = plan_text;
        if changed {
            self.selected_result = selected_result;
            self.grid_query = false;
        } else if let Some(current) = self.query_tabs.get_mut(index) {
            current.selected_result = self.selected_result;
        }
        self.draft_subscription = None;
    }

    fn clear_grid_inspector_selection(&mut self) {
        *self.selected_row.lock().unwrap() = None;
        *self.selected_grid_row.lock().unwrap() = None;
        *self.selected_grid_anchor.lock().unwrap() = None;
        *self.selected_grid_range.lock().unwrap() = None;
        *self.inspector.lock().unwrap() = None;
        self.editing_cell = None;
        self.frozen_columns.clear();
    }

    fn create_query_panel(
        &self,
        title: String,
        editor: Entity<EditorState>,
        grid_context: Option<GridTabContext>,
        structure_context: Option<ObjectTabContext>,
        cx: &mut Context<Self>,
    ) -> Entity<SqlEditorDockPanel> {
        let workspace = cx.entity().downgrade();
        cx.new(|cx| SqlEditorDockPanel {
            title,
            grid_context,
            structure_context,
            editor,
            workspace,
            focus_handle: cx.focus_handle(),
        })
    }

    fn new_grid_tab_context(&self, table: String, is_view: bool) -> Option<GridTabContext> {
        Some(GridTabContext {
            connection_id: self.active.as_ref()?.config.id.clone(),
            table,
            is_view,
            session: GridTabSession {
                loaded: false,
                page_offset: 0,
                grid_total_rows: None,
                grid_has_more: false,
                estimated_count: self.estimated_count,
                order_by: Vec::new(),
                hidden_columns: BTreeSet::new(),
                column_widths: BTreeMap::new(),
                frozen_columns: BTreeSet::new(),
                filter: String::new(),
                visual_conditions: Vec::new(),
                condition_column: None,
                condition_operator: 0,
            },
        })
    }

    fn capture_active_grid_session(&mut self, cx: &Context<Self>) {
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
        let Some(context) = &mut tab.grid_context else {
            return;
        };
        context.session = GridTabSession {
            loaded: self.grid_query,
            page_offset: self.page_offset,
            grid_total_rows: self.grid_total_rows,
            grid_has_more: self.grid_has_more,
            estimated_count: self.estimated_count,
            order_by: self.order_by.clone(),
            hidden_columns: self.hidden_columns.clone(),
            column_widths: self.column_widths.clone(),
            frozen_columns: self.frozen_columns.clone(),
            filter: self
                .filter_input
                .as_ref()
                .map(|input| input.read(cx).value().to_string())
                .unwrap_or_default(),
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

    fn activate_dock_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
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
        let already_active = same_editor_active
            && grid_context.as_ref().is_none_or(|context| {
                self.active
                    .as_ref()
                    .is_some_and(|active| active.config.id == context.connection_id)
                    && self.selected_table.lock().unwrap().as_deref()
                        == Some(context.table.as_str())
            })
            && structure_context.as_ref().is_none_or(|context| {
                self.active
                    .as_ref()
                    .is_some_and(|active| active.config.id == context.connection_id)
                    && self.selected_table.lock().unwrap().as_deref()
                        == Some(context.table.as_str())
            });
        if already_active {
            return;
        }

        if self.has_grid_drafts()
            && grid_context
                .as_ref()
                .map(|target| (&target.connection_id, &target.table))
                .or_else(|| {
                    structure_context
                        .as_ref()
                        .map(|target| (&target.connection_id, &target.table))
                })
                .is_some_and(|(connection_id, table)| {
                    self.selected_table.lock().unwrap().as_deref() != Some(table.as_str())
                        || self.active.as_ref().map(|active| active.config.id.as_str())
                            != Some(connection_id.as_str())
                })
        {
            *self.notice.lock().unwrap() =
                "Commit or discard staged row changes before switching to another table".into();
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

        self.capture_active_grid_session(cx);
        self.capture_active_structure_tab();
        self.activate_query_tab(index);
        self.selected_result = selected_result;
        if let Some(tab) = self.query_tabs.get_mut(index) {
            tab.selected_result = selected_result;
        }
        self.center_view = 0;
        self.grid_request_revision.fetch_add(1, Ordering::Relaxed);
        self.clear_grid_inspector_selection();
        let Some(context) = grid_context else {
            self.grid_query = false;
            if let Some(context) = structure_context {
                let connection_matches = self
                    .active
                    .as_ref()
                    .is_some_and(|active| active.config.id == context.connection_id);
                if !connection_matches {
                    *self.selected_table.lock().unwrap() = None;
                    *self.notice.lock().unwrap() =
                        "Reconnect the matching connection to display this Structure tab".into();
                    cx.notify();
                    return;
                }
                let changed_table =
                    self.selected_table.lock().unwrap().as_deref() != Some(context.table.as_str());
                *self.selected_table.lock().unwrap() = Some(context.table.clone());
                self.selected_table_is_view = context.is_view;
                if changed_table {
                    *self.schema.lock().unwrap() = None;
                }
                self.center_view = 0;
                self.load_structure(cx);
                self.structure_tab = context.structure_tab;
            }
            cx.notify();
            return;
        };

        let connection_matches = self
            .active
            .as_ref()
            .is_some_and(|active| active.config.id == context.connection_id);
        if !connection_matches {
            *self.selected_table.lock().unwrap() = None;
            self.grid_query = false;
            *self.notice.lock().unwrap() =
                "This Data Grid tab belongs to another connection. Reconnect that connection to load it.".into();
            cx.notify();
            return;
        }

        *self.selected_table.lock().unwrap() = Some(context.table.clone());
        self.selected_table_is_view = context.is_view;
        let session = context.session;
        self.page_offset = session.page_offset;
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
        if let Some(input) = &self.filter_input {
            input.update(cx, |state, cx| state.set_value(session.filter, window, cx));
        }
        if self
            .schema
            .lock()
            .unwrap()
            .as_ref()
            .is_none_or(|schema| schema.name != context.table)
        {
            *self.schema.lock().unwrap() = None;
        }
        self.grid_query = session.loaded
            && self
                .results
                .lock()
                .unwrap()
                .get(self.selected_result)
                .is_some();
        if !self.grid_query {
            self.apply_filter(cx);
        }
        cx.notify();
    }

    fn render_grid_tab(
        &self,
        context: &GridTabContext,
        viewport_width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let connection_matches = self
            .active
            .as_ref()
            .is_some_and(|active| active.config.id == context.connection_id);
        let selected_table_matches =
            self.selected_table.lock().unwrap().as_deref() == Some(context.table.as_str());
        if !connection_matches || !selected_table_matches {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(theme_rgb(0x929dad))
                .child("Reconnect the matching connection to display this Data Grid tab");
        }
        self.render_data_grid_dock(viewport_width, cx)
    }

    fn render_structure_tab(&self, context: &ObjectTabContext, cx: &mut Context<Self>) -> Div {
        let connection_matches = self
            .active
            .as_ref()
            .is_some_and(|active| active.config.id == context.connection_id);
        let selected_table_matches =
            self.selected_table.lock().unwrap().as_deref() == Some(context.table.as_str());
        if !connection_matches || !selected_table_matches {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(theme_rgb(0x929dad))
                .child("Reconnect the matching connection to display this Structure tab");
        }
        self.render_structure_dock(cx)
    }

    fn open_sidebar_table(
        &mut self,
        table: &str,
        open_data: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock().unwrap() =
                "Wait for the current operation to finish before opening another table".into();
            cx.notify();
            return;
        }
        if self.has_grid_drafts() {
            *self.notice.lock().unwrap() =
                "Commit or discard staged row changes before opening another table".into();
            cx.notify();
            return;
        }
        let table = table.to_owned();
        let kind = self
            .active
            .as_ref()
            .map(|active| active.config.kind.clone())
            .unwrap_or(DatabaseKind::Sqlite);
        let sql = if kind == DatabaseKind::Redis {
            format!(
                "TYPE \"{}\"",
                table.replace('\\', "\\\\").replace('"', "\\\"")
            )
        } else if kind == DatabaseKind::MongoDb {
            format!(
                "{{\"find\":{},\"filter\":{{}},\"limit\":{}}}",
                serde_json::to_string(&table).unwrap_or_else(|_| "\"\"".into()),
                self.page_size
            )
        } else {
            crate::db::page_query_sql(
                &kind,
                &crate::db::PageQueryRequest {
                    table: table.clone(),
                    schema: None,
                    limit: self.page_size,
                    offset: 0,
                    order_by: Vec::new(),
                    where_clause: None,
                },
            ) + ";"
        };
        if open_data {
            self.open_data_grid_tab(&table, sql, window, cx);
            return;
        }
        *self.selected_table.lock().unwrap() = Some(table.clone());
        self.schema_diff_revision.fetch_add(1, Ordering::Relaxed);
        *self.schema_diffs.lock().unwrap() = None;
        self.grid_request_revision.fetch_add(1, Ordering::Relaxed);
        self.grid_total_rows = None;
        self.selected_table_is_view = self.object_views.lock().unwrap().contains(&table);
        self.hidden_columns.clear();
        self.frozen_columns.clear();
        self.grid_horizontal_scroll
            .set_offset(point(px(0.), px(0.)));
        self.page_offset = 0;
        self.order_by.clear();
        self.visual_conditions.clear();
        self.condition_column = None;
        if let Some(input) = &self.filter_input {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
        if let Some(input) = &self.condition_value_input {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
        self.staged_row_edits.clear();
        self.staged_row_deletions.clear();
        self.staged_row_inserts.clear();
        self.grid_undo_history.clear();
        self.grid_sql_preview = None;
        self.editing_cell = None;
        self.grid_query = false;
        *self.selected_grid_row.lock().unwrap() = None;
        *self.selected_grid_anchor.lock().unwrap() = None;
        *self.selected_grid_range.lock().unwrap() = None;
        *self.selected_row.lock().unwrap() = None;
        *self.inspector.lock().unwrap() = None;
        *self.schema.lock().unwrap() = None;
        if let Some(input) = &self.input {
            input.update(cx, |state, cx| state.set_value(sql, window, cx));
        }
        if open_data {
            self.center_view = 0;
            self.select_center_view(1, window, cx);
            self.apply_filter(cx);
        }
        cx.notify();
    }

    fn open_data_grid_tab(
        &mut self,
        table: &str,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((connection_id, kind)) = self
            .active
            .as_ref()
            .map(|active| (active.config.id.clone(), active.config.kind.clone()))
        else {
            *self.notice.lock().unwrap() = "Connect to a database before opening table data".into();
            cx.notify();
            return;
        };
        let is_view = self.object_views.lock().unwrap().contains(table);
        let context = self
            .new_grid_tab_context(table.to_owned(), is_view)
            .expect("active connection was checked");
        if let Some(index) = self.query_tabs.iter().position(|tab| {
            tab.grid_context.as_ref().is_some_and(|existing| {
                existing.connection_id == connection_id && existing.table == table
            })
        }) {
            self.activate_dock_tab(index, window, cx);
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

        let provider = self.completion_provider.clone();
        let language = crate::sql_highlighting::language_for(&kind).to_owned();
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language(language)
                .searchable(true)
                .default_value(sql);
            state.lsp_mut().completion_provider = Some(provider);
            state
        });
        let suffix = connection_id.chars().take(8).collect::<String>();
        let title = format!("Data · {table} · {suffix}");
        let panel = self.create_query_panel(
            title.clone(),
            state.clone(),
            Some(context.clone()),
            None,
            cx,
        );
        let results = Arc::new(Mutex::new(Vec::new()));
        let output = Arc::new(Mutex::new(String::new()));
        let plan_text = Arc::new(Mutex::new(None));
        self.query_tabs.push(QueryTab {
            title,
            is_welcome: false,
            grid_context: Some(context.clone()),
            structure_context: None,
            state,
            panel: panel.clone(),
            results,
            output,
            plan_text,
            selected_result: 0,
        });
        if let Some(area) = self.dock_area.clone() {
            area.update(cx, |area, cx| {
                area.add_panel_view(panel_handle(panel), DockPlacement::Center, None, window, cx);
            });
        }
        self.persist_query_drafts(cx);
        let index = self.query_tabs.len() - 1;
        self.activate_dock_tab(index, window, cx);
        cx.notify();
    }

    fn open_structure_tab(
        &mut self,
        table: &str,
        is_view: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock().unwrap() =
                "Wait for the current operation to finish before opening table structure".into();
            cx.notify();
            return;
        }
        let Some(connection_id) = self.active.as_ref().map(|active| active.config.id.clone())
        else {
            *self.notice.lock().unwrap() =
                "Connect to a database before opening table structure".into();
            cx.notify();
            return;
        };
        let context = ObjectTabContext {
            connection_id: connection_id.clone(),
            table: table.to_owned(),
            is_view,
            structure_tab: 0,
        };
        if let Some(index) = self.query_tabs.iter().position(|tab| {
            tab.structure_context.as_ref().is_some_and(|existing| {
                existing.connection_id == connection_id && existing.table == table
            })
        }) {
            self.activate_dock_tab(index, window, cx);
            return;
        }
        if self.has_grid_drafts() {
            *self.notice.lock().unwrap() =
                "Commit or discard staged row changes before opening another table".into();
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
        let provider = self.completion_provider.clone();
        let kind = self
            .active
            .as_ref()
            .map(|active| active.config.kind.clone())
            .unwrap_or(DatabaseKind::Sqlite);
        let language = crate::sql_highlighting::language_for(&kind).to_owned();
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language(language)
                .searchable(true)
                .default_value("");
            state.lsp_mut().completion_provider = Some(provider);
            state
        });
        let suffix = connection_id.chars().take(8).collect::<String>();
        let title = format!("Structure · {table} · {suffix}");
        let panel = self.create_query_panel(
            title.clone(),
            state.clone(),
            None,
            Some(context.clone()),
            cx,
        );
        self.query_tabs.push(QueryTab {
            title,
            is_welcome: false,
            grid_context: None,
            structure_context: Some(context),
            state,
            panel: panel.clone(),
            results: Arc::new(Mutex::new(Vec::new())),
            output: Arc::new(Mutex::new(String::new())),
            plan_text: Arc::new(Mutex::new(None)),
            selected_result: 0,
        });
        if let Some(area) = self.dock_area.clone() {
            area.update(cx, |area, cx| {
                area.add_panel_view(panel_handle(panel), DockPlacement::Center, None, window, cx);
            });
        }
        let index = self.query_tabs.len() - 1;
        self.activate_dock_tab(index, window, cx);
        self.persist_query_drafts(cx);
        cx.notify();
    }

    fn duplicate_connection(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(mut duplicate) = self.configs.get(index).cloned() else {
            return;
        };
        let original_id = duplicate.id.clone();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        duplicate.id = format!("{}-copy-{stamp}", original_id);
        duplicate.name = format!("{} Copy", duplicate.name);
        duplicate.is_demo = false;
        let mut updated = self.configs.clone();
        updated.push(duplicate.clone());
        let duplicate_id = duplicate.id.clone();
        let duplicate_name = duplicate.name.clone();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let revision = self
            .connection_persist_revision
            .fetch_add(1, Ordering::Relaxed)
            + 1;
        let latest_revision = self.connection_persist_revision.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || -> anyhow::Result<(Vec<ConnectionConfig>, bool)> {
                    let _credential_guard = keyring::credential_write_lock();
                    let password = keyring::get_password_if_present(&original_id)
                        .context("Could not read the source connection password from Keychain")?;
                    let mut ssh_credentials = Vec::new();
                    for credential in ["password", "passphrase"] {
                        if let Some(secret) = keyring::get_ssh_secret_if_present(&original_id, credential)
                            .with_context(|| format!("Could not read SSH {credential} from Keychain"))?
                        {
                            ssh_credentials.push((credential, secret));
                        }
                    }
                    let mut password_attempted = false;
                    let mut copied_ssh: Vec<String> = Vec::new();
                    let rollback = |password_attempted, copied_ssh: &[String]| {
                        keyring::rollback_copied_credentials(
                            &duplicate_id,
                            password_attempted,
                            copied_ssh,
                        )
                    };
                    if let Some(password) = password {
                        password_attempted = true;
                        if let Err(error) = keyring::set_password(&duplicate_id, &password) {
                            let rollback_failures = rollback(password_attempted, &copied_ssh);
                            let context = if rollback_failures.is_empty() {
                                "Could not copy Keychain credential".to_owned()
                            } else {
                                format!(
                                    "Could not copy Keychain credential; cleanup also failed: {}",
                                    rollback_failures.join(", ")
                                )
                            };
                            return Err(error).context(context);
                        }
                    }
                    for (credential, secret) in ssh_credentials {
                        copied_ssh.push(credential.to_owned());
                        if let Err(error) = keyring::set_ssh_secret(&duplicate_id, credential, &secret) {
                            let rollback_failures = rollback(password_attempted, &copied_ssh);
                            let context = if rollback_failures.is_empty() {
                                "Could not copy SSH Keychain credential".to_owned()
                            } else {
                                format!(
                                    "Could not copy SSH Keychain credential; cleanup also failed: {}",
                                    rollback_failures.join(", ")
                                )
                            };
                            return Err(error).context(context);
                        }
                    }
                    let password_copied = password_attempted;
                    let saved = updated.iter().filter(|config| !config.is_demo).cloned().collect::<Vec<_>>();
                    match connection::save_connections_if_current_locked(&saved, revision, &latest_revision) {
                        Ok(true) => {}
                        Ok(false) => {
                            let rollback_failures = rollback(password_attempted, &copied_ssh);
                            let detail = if rollback_failures.is_empty() {
                                "Connection list changed while saving; please retry".to_owned()
                            } else {
                                format!(
                                    "Connection list changed while saving; please retry; credential cleanup also failed: {}",
                                    rollback_failures.join(", ")
                                )
                            };
                            anyhow::bail!(detail);
                        }
                        Err(error) => {
                            let rollback_failures = rollback(password_attempted, &copied_ssh);
                            if rollback_failures.is_empty() {
                                return Err(error);
                            }
                            return Err(error).context(format!(
                                "credential cleanup also failed: {}",
                                rollback_failures.join(", ")
                            ));
                        }
                    }
                    Ok((updated, password_copied))
                })
                .await;
            match result {
                Ok((updated, password_copied)) => {
                    let _ = this.update(cx, |workspace, cx| {
                        workspace.configs = updated;
                        *notice.lock().unwrap() = if password_copied {
                            format!("Duplicated connection {duplicate_name} with its Keychain credential")
                        } else {
                            format!("Duplicated connection {duplicate_name}; no Keychain credential was available")
                        };
                        cx.notify();
                    });
                }
                Err(error) => {
                    *notice.lock().unwrap() = format!("Could not duplicate connection: {error}");
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            }
        }).detach();
        cx.notify();
    }

    fn export_connection_configs(&mut self, cx: &mut Context<Self>) {
        let requested_path = self
            .connection_file_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let path = if requested_path.trim().is_empty() {
            connection::config_path().map(|path| path.with_file_name("connections-export.toml"))
        } else {
            Ok(std::path::PathBuf::from(requested_path.trim()))
        };
        let path = match path {
            Ok(path) => path,
            Err(error) => {
                *self.notice.lock().unwrap() = format!("Could not resolve export path: {error}");
                return;
            }
        };
        self.export_connection_configs_to(path, cx);
    }

    fn export_connection_configs_to(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        let items = self
            .configs
            .iter()
            .filter(|config| !config.is_demo)
            .cloned()
            .collect::<Vec<_>>();
        let count = items.len();
        let display_path = path.display().to_string();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || connection::save_connections_to(&path, &items))
                .await;
            *notice.lock().unwrap() = match result {
                Ok(()) => format!("Exported {count} connections to {display_path}"),
                Err(error) => format!("Connection export failed: {error}"),
            };
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn export_encrypted_connections_to(
        &mut self,
        path: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        let passphrase = zeroize::Zeroizing::new(
            self.connection_sync_passphrase_input
                .as_ref()
                .map(|input| input.read(cx).value().to_string())
                .unwrap_or_default(),
        );
        let items = self
            .configs
            .iter()
            .filter(|config| !config.is_demo)
            .cloned()
            .collect::<Vec<_>>();
        let count = items.len();
        let display_path = path.display().to_string();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || {
                    crate::config::sync::export_connections(&path, &items, &passphrase)
                })
                .await;
            *notice.lock().unwrap() = match result {
                Ok(()) => format!("Encrypted {count} connections for sync at {display_path}"),
                Err(error) => format!("Encrypted connection export failed: {error}"),
            };
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn import_encrypted_connections_from(
        &mut self,
        path: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        let before_import = self.configs.clone();
        let passphrase = zeroize::Zeroizing::new(
            self.connection_sync_passphrase_input
                .as_ref()
                .map(|input| input.read(cx).value().to_string())
                .unwrap_or_default(),
        );
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime.run_blocking(move || crate::config::sync::import_connections(&path, &passphrase)).await;
            match result {
                Ok((configs, credential_count)) => {
                    let _ = this.update(cx, |workspace, cx| {
                        let rebased = rebase_synced_connections(
                            &configs,
                            &before_import,
                            &workspace.configs,
                        );
                        let config_count = rebased.iter().filter(|config| !config.is_demo).count();
                        workspace.configs = include_demo_connection(rebased.clone());
                        workspace.persist_connection_configs(
                            rebased.into_iter().filter(|config| !config.is_demo).collect(),
                            "Could not save connections after encrypted import",
                            "",
                            cx,
                        );
                        *workspace.notice.lock().unwrap() = format!("Merged {config_count} connections and {credential_count} encrypted credentials");
                        cx.notify();
                    });
                }
                Err(error) => {
                    *notice.lock().unwrap() = format!("Encrypted connection import failed: {error}");
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            }
        }).detach();
    }

    fn enable_auto_sync(&mut self, cx: &mut Context<Self>) {
        let folder_text = self
            .connection_sync_folder_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let passphrase = zeroize::Zeroizing::new(
            self.connection_sync_passphrase_input
                .as_ref()
                .map(|input| input.read(cx).value().to_string())
                .unwrap_or_default(),
        );
        if folder_text.trim().is_empty() {
            *self.notice.lock().unwrap() =
                "Enter a local folder already synced by iCloud, WebDAV, or Git".into();
            cx.notify();
            return;
        }
        let folder = std::path::PathBuf::from(folder_text.trim());
        let connections = self
            .configs
            .iter()
            .filter(|config| !config.is_demo)
            .cloned()
            .collect::<Vec<_>>();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || {
                    crate::config::sync::configure_sync(&folder, &passphrase, &connections)
                })
                .await;
            match result {
                Ok(path) => {
                    *notice.lock().unwrap() =
                        format!("Automatic encrypted sync enabled at {}", path.display());
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
                Err(error) => {
                    *notice.lock().unwrap() = format!("Could not enable automatic sync: {error}");
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            }
        })
        .detach();
        *self.notice.lock().unwrap() = "Enabling encrypted sync…".into();
        cx.notify();
    }

    fn disable_auto_sync(&mut self, cx: &mut Context<Self>) {
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(crate::config::sync::disable_sync)
                .await;
            *notice.lock().unwrap() = match result {
                Ok(()) => {
                    "Automatic sync disabled; the encrypted bundle stays in its folder".into()
                }
                Err(error) => format!("Could not disable automatic sync: {error}"),
            };
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn save_ai_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let endpoint = self
            .ai_endpoint_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default()
            .trim()
            .to_owned();
        let model = self
            .ai_model_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default()
            .trim()
            .to_owned();
        let api_key = zeroize::Zeroizing::new(
            self.ai_api_key_input
                .as_ref()
                .map(|input| input.read(cx).value().to_string())
                .unwrap_or_default(),
        );
        if let Err(error) = crate::ai::validate_endpoint(&endpoint) {
            *self.notice.lock().unwrap() = format!("Invalid AI endpoint: {error}");
            cx.notify();
            return;
        }
        if model.is_empty() {
            *self.notice.lock().unwrap() =
                "Enter the model name supported by your AI provider".into();
            cx.notify();
            return;
        }
        if let Some(input) = self.ai_api_key_input.as_ref() {
            input.update(cx, |input, cx| input.set_value(String::new(), window, cx));
        }
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || {
                    let _credential_guard =
                        crate::config::keyring::credential_write_lock();
                    let previous_key = crate::config::keyring::get_ai_api_key()?;
                    if !api_key.trim().is_empty() {
                        crate::config::keyring::set_ai_api_key(&api_key)?;
                    }
                    if let Err(error) = crate::config::settings::set_ai_config(endpoint, model) {
                        if !api_key.trim().is_empty() {
                            let rollback = if let Some(previous) = previous_key.as_ref() {
                                crate::config::keyring::set_ai_api_key(previous)
                            } else {
                                crate::config::keyring::delete_ai_api_key()
                            };
                            if let Err(rollback_error) = rollback {
                                return Err(anyhow::anyhow!(
                                    "{error}; restoring the previous AI API key failed: {rollback_error}"
                                ));
                            }
                        }
                        return Err(error);
                    }
                    Ok(())
                })
                .await;
            *notice.lock().unwrap() = match result {
                Ok(()) => "AI SQL settings saved; the API key stays in the system keychain".into(),
                Err(error) => format!("Could not save AI SQL settings: {error}"),
            };
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        *self.notice.lock().unwrap() = "Saving AI SQL settings…".into();
        cx.notify();
    }

    fn ask_ai_sql(&mut self, cx: &mut Context<Self>) {
        if self.ai_request_running {
            *self.notice.lock().unwrap() = "An AI SQL request is already running".into();
            cx.notify();
            return;
        }
        let Some(active) = self.active.as_ref() else {
            *self.notice.lock().unwrap() =
                "Connect to a database to set the SQL dialect before asking AI".into();
            cx.notify();
            return;
        };
        if active.config.kind == DatabaseKind::Redis {
            *self.notice.lock().unwrap() =
                "AI SQL assistance is not available for Redis commands".into();
            cx.notify();
            return;
        }
        if active.config.kind == DatabaseKind::MongoDb {
            *self.notice.lock().unwrap() =
                "AI SQL assistance is not available for MongoDB commands".into();
            cx.notify();
            return;
        }
        let Some(input) = self.input.as_ref() else {
            return;
        };
        let editor = input.read(cx);
        let selected = editor.selected_text().to_string();
        let sql = if selected.trim().is_empty() {
            crate::db::sql_splitter::statement_at_cursor_with_kind(
                &editor.value().to_string(),
                editor.cursor(),
                Some(&active.config.kind),
            )
            .unwrap_or_default()
        } else {
            selected
        };
        if sql.trim().is_empty() {
            *self.notice.lock().unwrap() =
                "Select SQL or place the cursor inside a SQL statement".into();
            cx.notify();
            return;
        }
        let dialect = match &active.config.kind {
            DatabaseKind::Postgres => "PostgreSQL",
            DatabaseKind::Mysql => "MySQL",
            DatabaseKind::Sqlite => "SQLite",
            DatabaseKind::Clickhouse => "ClickHouse",
            DatabaseKind::Redis => "Redis commands",
            DatabaseKind::SqlServer => "SQL Server",
            DatabaseKind::MongoDb => "MongoDB",
        }
        .to_owned();
        let settings = crate::config::settings::load();
        let endpoint = settings.ai_endpoint;
        let model = settings.ai_model;
        let revision = self
            .ai_request_revision
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let latest_revision = self.ai_request_revision.clone();
        let response_state = self.ai_response.clone();
        let notice = self.notice.clone();
        let runtime = self.runtime.clone();
        *response_state.lock().unwrap() = None;
        self.ai_request_running = true;
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    let api_key = crate::config::keyring::get_ai_api_key()?
                        .context("Save an AI API key in AI SQL settings first")?;
                    crate::ai::review_sql(&endpoint, &model, &api_key, &dialect, &sql).await
                })
                .await;
            if latest_revision.load(Ordering::Relaxed) != revision {
                return;
            }
            match result {
                Ok(Ok(response)) => {
                    *response_state.lock().unwrap() = Some(response);
                    *notice.lock().unwrap() =
                        "AI suggestion ready for review; it has not been executed".into();
                }
                Ok(Err(error)) | Err(error) => {
                    *response_state.lock().unwrap() = None;
                    *notice.lock().unwrap() = format!("AI SQL request failed: {error}");
                }
            }
            let _ = this.update(cx, |workspace, cx| {
                workspace.ai_request_running = false;
                cx.notify();
            });
        })
        .detach();
        *self.notice.lock().unwrap() =
            "Sending the selected SQL to your configured AI provider…".into();
        cx.notify();
    }

    fn close_ai_response(&mut self, cx: &mut Context<Self>) {
        *self.ai_response.lock().unwrap() = None;
        cx.notify();
    }

    fn apply_ai_suggestion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let suggestion = self
            .ai_response
            .lock()
            .unwrap()
            .as_deref()
            .and_then(crate::ai::extract_sql_suggestion);
        let Some(suggestion) = suggestion else {
            *self.notice.lock().unwrap() =
                "The AI response did not include a SQL code block".into();
            cx.notify();
            return;
        };
        if let Some(editor) = self.input.as_ref() {
            editor.update(cx, |editor, cx| editor.set_value(suggestion, window, cx));
            *self.notice.lock().unwrap() =
                "AI SQL suggestion copied into the editor; review it before running".into();
            *self.ai_response.lock().unwrap() = None;
            cx.notify();
        }
    }

    fn start_sync_monitor(&mut self, cx: &mut Context<Self>) {
        if self.sync_monitor_started {
            return;
        }
        self.sync_monitor_started = true;
        let runtime = self.runtime.clone();
        let stamp = self.sync_file_stamp.clone();
        let notice = self.notice.clone();
        cx.spawn(async move |this, cx| {
            let initial_baseline = this
                .read_with(cx, |workspace, _| workspace.configs.clone())
                .unwrap_or_default();
            if let Ok(Some((configs, count))) = runtime
                .run_blocking(crate::config::sync::import_configured)
                .await
            {
                let _ = this.update(cx, |workspace, cx| {
                    let rebased =
                        rebase_synced_connections(&configs, &initial_baseline, &workspace.configs);
                    let config_count = rebased.iter().filter(|config| !config.is_demo).count();
                    workspace.configs = include_demo_connection(rebased.clone());
                    workspace.persist_connection_configs(
                        rebased
                            .into_iter()
                            .filter(|config| !config.is_demo)
                            .collect(),
                        "Could not save connections after automatic sync",
                        "",
                        cx,
                    );
                    *workspace.notice.lock().unwrap() =
                        format!("Loaded {config_count} synced connections and {count} credentials");
                    cx.notify();
                });
            }
            if let Ok(initial_stamp) = runtime
                .run_blocking(crate::config::sync::configured_file_stamp)
                .await
            {
                *stamp.lock().unwrap() = initial_stamp;
            }
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(4))
                    .await;
                let current = match runtime
                    .run_blocking(crate::config::sync::configured_file_stamp)
                    .await
                {
                    Ok(stamp) => stamp,
                    Err(_) => continue,
                };
                if current.is_none() || *stamp.lock().unwrap() == current {
                    continue;
                }
                *stamp.lock().unwrap() = current;
                let before_import = this
                    .read_with(cx, |workspace, _| workspace.configs.clone())
                    .unwrap_or_default();
                match runtime
                    .run_blocking(crate::config::sync::import_configured)
                    .await
                {
                    Ok(Some((configs, count))) => {
                        let _ = this.update(cx, |workspace, cx| {
                            let rebased = rebase_synced_connections(
                                &configs,
                                &before_import,
                                &workspace.configs,
                            );
                            let config_count =
                                rebased.iter().filter(|config| !config.is_demo).count();
                            workspace.configs = include_demo_connection(rebased.clone());
                            workspace.persist_connection_configs(
                                rebased
                                    .into_iter()
                                    .filter(|config| !config.is_demo)
                                    .collect(),
                                "Could not save connections after automatic sync",
                                "",
                                cx,
                            );
                            *workspace.notice.lock().unwrap() = format!(
                                "Merged {config_count} synced connections and {count} credentials"
                            );
                            cx.notify();
                        });
                        if let Ok(latest_stamp) = runtime
                            .run_blocking(crate::config::sync::configured_file_stamp)
                            .await
                        {
                            *stamp.lock().unwrap() = latest_stamp;
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        *notice.lock().unwrap() = format!("Automatic sync import failed: {error}");
                        let _ = this.update(cx, |_, cx| cx.notify());
                    }
                }
            }
        })
        .detach();
    }

    fn import_connection_configs(&mut self, cx: &mut Context<Self>) {
        let path = self
            .connection_file_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        if path.trim().is_empty() {
            *self.notice.lock().unwrap() = "Enter a TOML file path to import".into();
            return;
        }
        self.import_connection_configs_from(std::path::PathBuf::from(path.trim()), cx);
    }

    fn import_connection_configs_from(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        let existing = self.configs.clone();
        let existing_saved_count = existing.iter().filter(|config| !config.is_demo).count();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let revision = self
            .connection_persist_revision
            .fetch_add(1, Ordering::Relaxed)
            + 1;
        let latest_revision = self.connection_persist_revision.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || {
                    let imported = connection::load_connections_from(&path)?;
                    if imported.is_empty() {
                        anyhow::bail!("The selected file contains no connections");
                    }
                    let stamp = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos();
                    let mut updated = existing;
                    for (index, mut config) in imported.into_iter().enumerate() {
                        config.id = format!("{}-import-{stamp}-{index}", config.id);
                        config.is_demo = false;
                        updated.push(config);
                    }
                    let imported_count = updated
                        .iter()
                        .filter(|config| !config.is_demo)
                        .count()
                        .saturating_sub(existing_saved_count);
                    let saved = updated
                        .iter()
                        .filter(|config| !config.is_demo)
                        .cloned()
                        .collect::<Vec<_>>();
                    if !connection::save_connections_if_current(&saved, revision, &latest_revision)?
                    {
                        return Ok(None);
                    }
                    Ok(Some((updated, imported_count)))
                })
                .await;
            match result {
                Ok(Some((updated, imported_count))) => {
                    let _ = this.update(cx, |workspace, cx| {
                        workspace.configs = updated;
                        *notice.lock().unwrap() = format!(
                            "Imported {imported_count} connections; passwords are not included"
                        );
                        cx.notify();
                    });
                }
                Ok(None) => {}
                Err(error) => {
                    *notice.lock().unwrap() = format!("Connection import failed: {error}");
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            }
        })
        .detach();
    }

    fn set_connection_folder(&mut self, index: usize, folder: String, cx: &mut Context<Self>) {
        let Some(config) = self.configs.get(index) else {
            return;
        };
        let id = config.id.clone();
        let folder = (!folder.trim().is_empty()).then(|| folder.trim().to_string());
        let saved = self
            .configs
            .iter()
            .filter(|config| !config.is_demo)
            .cloned()
            .map(|mut config| {
                if config.id == id {
                    config.folder = folder.clone();
                }
                config
            })
            .collect::<Vec<_>>();
        self.configs[index].folder = folder.clone();
        self.persist_connection_configs(
            saved,
            "Folder changed but could not be saved",
            if folder.is_some() {
                "Connection folder saved"
            } else {
                "Connection moved to Ungrouped"
            },
            cx,
        );
        cx.notify();
    }

    fn reorder_connection_before(
        &mut self,
        source_id: &str,
        target_id: &str,
        cx: &mut Context<Self>,
    ) {
        if source_id == target_id {
            return;
        }
        let Some(source_index) = self
            .configs
            .iter()
            .position(|item| item.id == source_id && !item.is_demo)
        else {
            return;
        };
        let Some(target_index) = self
            .configs
            .iter()
            .position(|item| item.id == target_id && !item.is_demo)
        else {
            return;
        };
        let mut updated = self.configs.clone();
        let mut moving = updated.remove(source_index);
        let insert_index = if source_index < target_index {
            target_index - 1
        } else {
            target_index
        };
        moving.folder = updated
            .get(insert_index)
            .and_then(|target| target.folder.clone());
        updated.insert(insert_index, moving);
        self.persist_reordered_connections(updated, cx);
    }

    fn move_connection_to_folder(&mut self, source_id: &str, folder: &str, cx: &mut Context<Self>) {
        let Some(source_index) = self
            .configs
            .iter()
            .position(|item| item.id == source_id && !item.is_demo)
        else {
            return;
        };
        let normalized_folder = (folder != "Ungrouped").then(|| folder.to_string());
        if self.configs[source_index].folder == normalized_folder {
            return;
        }
        let mut updated = self.configs.clone();
        let mut moving = updated.remove(source_index);
        moving.folder = normalized_folder;
        updated.push(moving);
        self.persist_reordered_connections(updated, cx);
    }

    fn persist_reordered_connections(
        &mut self,
        updated: Vec<ConnectionConfig>,
        cx: &mut Context<Self>,
    ) {
        let saved = updated
            .iter()
            .filter(|item| !item.is_demo)
            .cloned()
            .collect::<Vec<_>>();
        self.configs = updated;
        self.persist_connection_configs(
            saved,
            "Connection order changed but could not be saved",
            "Connection order saved",
            cx,
        );
        cx.notify();
    }

    fn cycle_environment(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(config) = self.configs.get(index) else {
            return;
        };
        const ENVIRONMENTS: [&str; 4] = ["Local", "Development", "Staging", "Production"];
        let current = ENVIRONMENTS
            .iter()
            .position(|environment| environment.eq_ignore_ascii_case(&config.environment));
        let environment = ENVIRONMENTS
            .get(current.map_or(0, |index| (index + 1) % ENVIRONMENTS.len()))
            .unwrap()
            .to_string();
        let connection_id = config.id.clone();
        let saved = self
            .configs
            .iter()
            .filter(|config| !config.is_demo)
            .cloned()
            .map(|mut config| {
                if config.id == connection_id {
                    config.environment = environment.clone();
                }
                config
            })
            .collect::<Vec<_>>();
        self.configs[index].environment = environment.clone();
        if let Some(active) = &mut self.active {
            if active.config.id == connection_id {
                active.config.environment = environment.clone();
            }
        }
        self.persist_connection_configs(
            saved,
            "Environment changed but could not be saved",
            "Environment preference saved",
            cx,
        );
        cx.notify();
    }

    fn set_custom_environment(&mut self, index: usize, value: String, cx: &mut Context<Self>) {
        let environment = value.trim();
        if environment.is_empty() {
            *self.notice.lock().unwrap() = "Enter a custom environment label first".into();
            cx.notify();
            return;
        }
        let Some(config) = self.configs.get(index) else {
            return;
        };
        let id = config.id.clone();
        let environment = environment.to_owned();
        let saved = self
            .configs
            .iter()
            .filter(|config| !config.is_demo)
            .cloned()
            .map(|mut config| {
                if config.id == id {
                    config.environment = environment.clone();
                }
                config
            })
            .collect::<Vec<_>>();
        self.configs[index].environment = environment.clone();
        if let Some(active) = &mut self.active {
            if active.config.id == id {
                active.config.environment = environment.clone();
            }
        }
        self.persist_connection_configs(
            saved,
            "Custom environment changed but could not be saved",
            "Custom environment saved",
            cx,
        );
        cx.notify();
    }

    fn new_query_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.capture_active_grid_session(cx);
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
        let provider = self.completion_provider.clone();
        let language = self
            .active
            .as_ref()
            .map(|active| crate::sql_highlighting::language_for(&active.config.kind))
            .unwrap_or("sql")
            .to_owned();
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language(language)
                .searchable(true)
                .default_value("");
            state.lsp_mut().completion_provider = Some(provider);
            state
        });
        let title = format!("Query {}", self.next_tab_number);
        let panel = self.create_query_panel(title.clone(), state.clone(), None, None, cx);
        let results = Arc::new(Mutex::new(Vec::new()));
        let output = Arc::new(Mutex::new(String::new()));
        let plan_text = Arc::new(Mutex::new(None));
        self.query_tabs.push(QueryTab {
            title,
            is_welcome: false,
            grid_context: None,
            structure_context: None,
            state: state.clone(),
            panel: panel.clone(),
            results: results.clone(),
            output: output.clone(),
            plan_text: plan_text.clone(),
            selected_result: 0,
        });
        if let Some(dock_area) = self.dock_area.clone() {
            dock_area.update(cx, |area, cx| {
                area.add_panel_view(
                    panel_handle(panel),
                    gpui_kit::component::dock::DockPlacement::Center,
                    None,
                    window,
                    cx,
                );
            });
        }
        self.persist_query_drafts(cx);
        let index = self.query_tabs.len() - 1;
        self.activate_query_tab(index);
        self.palette_open = false;
        self.danger_pending = false;
        self.pending_sql = None;
        self.pending_restore_path = None;
        cx.notify();
    }

    fn close_query_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.query_tabs.get(index).is_some_and(|tab| tab.is_welcome) {
            return;
        }
        if self.has_grid_drafts()
            && self.query_tabs.get(index).is_some_and(|tab| {
                tab.grid_context
                    .as_ref()
                    .map(|context| (&context.connection_id, &context.table))
                    .or_else(|| {
                        tab.structure_context
                            .as_ref()
                            .map(|context| (&context.connection_id, &context.table))
                    })
                    .is_some_and(|(connection_id, table)| {
                        self.selected_table.lock().unwrap().as_deref() == Some(table.as_str())
                            && self.active.as_ref().map(|active| active.config.id.as_str())
                                == Some(connection_id.as_str())
                    })
            })
        {
            *self.notice.lock().unwrap() =
                "Commit or discard staged row changes before closing this table tab".into();
            cx.notify();
            return;
        }
        if index == self.active_tab_index {
            if self.is_running {
                self.cancel_query();
            }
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
                tab.grid_context = None;
                tab.structure_context = None;
                tab.state = editor.clone();
                tab.panel = panel;
                cleared_cells = clear_query_result_sets(&tab.results);
                *tab.output.lock().unwrap() = String::new();
                *tab.plan_text.lock().unwrap() = None;
                tab.selected_result = 0;
            }
            if cleared_cells >= 200_000 {
                self.schedule_heap_reclamation();
            }
            self.selected_result = 0;
            self.grid_query = false;
            self.input = Some(editor);
            self.draft_subscription = None;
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
        // The autosave subscription snapshots the current tab entities. Rebuild
        // it after any removal so a later edit cannot persist a closed tab.
        self.draft_subscription = None;
        if index == self.active_tab_index {
            self.active_tab_index = index.min(self.query_tabs.len() - 1);
            let active_index = self.active_tab_index;
            self.activate_dock_tab(active_index, window, cx);
        } else if index < self.active_tab_index {
            self.active_tab_index -= 1;
        }
        self.persist_query_drafts(cx);
        cx.notify();
    }

    fn schedule_heap_reclamation(&self) {
        self.runtime.spawn(async {
            for delay_ms in [100, 300, 600] {
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                let _ = tokio::task::spawn_blocking(crate::memory::release_unused_heap_pages).await;
            }
        });
    }

    fn persist_query_drafts(&self, cx: &mut Context<Self>) {
        let drafts = self
            .query_tabs
            .iter()
            .filter(|tab| {
                !tab.is_welcome && tab.grid_context.is_none() && tab.structure_context.is_none()
            })
            .map(|tab| tab.state.read(cx).value().to_string())
            .collect::<Vec<_>>();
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
                    *workspace.notice.lock().unwrap() =
                        format!("Could not save SQL drafts: {error}");
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn render_welcome(&self, cx: &mut Context<Self>) -> Div {
        let owner = cx.entity();
        let new_query_owner = owner.clone();
        let new_query = div()
            .id("welcome-new-query")
            .px_3()
            .py_2()
            .rounded_md()
            .bg(theme_rgb(0x315cba))
            .text_sm()
            .cursor_pointer()
            .child("New SQL query")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                new_query_owner.update(app, |workspace, cx| workspace.new_query_tab(window, cx));
            });
        let new_connection_owner = owner.clone();
        let new_connection = div()
            .id("welcome-new-connection")
            .px_3()
            .py_2()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_sm()
            .cursor_pointer()
            .child("New connection")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                new_connection_owner.update(app, |workspace, cx| {
                    workspace.connection_form_open = true;
                    workspace.sidebar_visible = true;
                    cx.notify();
                });
            });
        let mut recent_indices = Vec::new();
        for entry in &self.history_entries {
            if let Some(index) = self
                .configs
                .iter()
                .position(|config| !config.is_demo && config.name == entry.connection)
                && !recent_indices.contains(&index)
            {
                recent_indices.push(index);
            }
            if recent_indices.len() == 5 {
                break;
            }
        }
        let has_recent_connections = !recent_indices.is_empty();
        if recent_indices.is_empty() {
            recent_indices.extend(
                self.configs
                    .iter()
                    .enumerate()
                    .filter(|(_, config)| !config.is_demo)
                    .take(5)
                    .map(|(index, _)| index),
            );
        }
        let connections = recent_indices
            .into_iter()
            .filter_map(|index| self.configs.get(index).map(|config| (index, config)))
            .map(|(index, config)| {
                let owner = owner.clone();
                let label = format!("{} · {:?}", config.name, config.kind);
                div()
                    .id(format!("welcome-connection-{}", config.id))
                    .w(px(360.))
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(theme_rgb(0x252a33))
                    .text_sm()
                    .cursor_pointer()
                    .child(format!("Connect · {label}"))
                    .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                        owner.update(app, |workspace, cx| workspace.connect(index, cx));
                    })
            })
            .collect::<Vec<_>>();
        let demo_owner = owner;
        let demo = div()
            .id("welcome-demo-sqlite")
            .px_3()
            .py_2()
            .rounded_md()
            .bg(theme_rgb(0x234638))
            .text_sm()
            .cursor_pointer()
            .child("Open example SQLite")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                demo_owner.update(app, |workspace, cx| workspace.connect(0, cx));
            });
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .bg(theme_rgb(0x111318))
            .child(div().text_2xl().font_semibold().child("Welcome to Tabula"))
            .child(
                div()
                    .text_sm()
                    .text_color(theme_rgb(0x9ca3af))
                    .child("Choose a connection or start a new SQL query."),
            )
            .child(new_query)
            .child(new_connection)
            .child(div().text_xs().text_color(theme_rgb(0x9ca3af)).child(
                if has_recent_connections {
                    "Recent connections"
                } else {
                    "Saved connections"
                },
            ))
            .children(connections)
            .child(demo)
    }

    fn save_named_snippet(&mut self, name: String, sql: String, cx: &mut Context<Self>) {
        let name = name.trim().to_owned();
        if name.is_empty() || sql.trim().is_empty() {
            *self.notice.lock().unwrap() =
                "Enter a snippet name and non-empty SQL before saving".into();
            cx.notify();
            return;
        }
        let state = self.state.clone();
        let runtime = self.runtime.clone();
        let revision = self.history_load_revision.clone();
        let notice = self.notice.clone();
        let save_name = name.clone();
        let save_sql = sql;
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || state.save_snippet(&save_name, &save_sql))
                .await;
            let _ = this.update(cx, |workspace, cx| {
                match result {
                    Ok(()) => {
                        *notice.lock().unwrap() = format!("Saved SQL snippet: {name}");
                        workspace.requested_history_filter = None;
                        revision.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(error) => {
                        *notice.lock().unwrap() = format!("Could not save SQL snippet: {error}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn connect(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(config) = self.configs.get(index).cloned() else {
            *self.notice.lock().unwrap() = "Selected connection no longer exists".into();
            cx.notify();
            return;
        };
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock().unwrap() =
                "Wait for the current operation to finish before switching connections".into();
            cx.notify();
            return;
        }
        if self.has_grid_drafts() {
            *self.notice.lock().unwrap() =
                "Commit or discard staged row changes before switching connections".into();
            cx.notify();
            return;
        }
        let revision = self.connection_revision.fetch_add(1, Ordering::Relaxed) + 1;
        self.completion_provider.set_kind(config.kind.clone());
        self.schema_diff_revision.fetch_add(1, Ordering::Relaxed);
        *self.schema_diffs.lock().unwrap() = None;
        let latest_revision = self.connection_revision.clone();
        self.active = None;
        for tab in &self.query_tabs {
            tab.state.update(cx, |editor, cx| {
                editor.set_highlighter("sql", cx);
            });
        }
        self.active_schema = None;
        self.schemas.clear();
        if self.database_catalog_connection_id.as_deref() != Some(config.id.as_str()) {
            self.databases.clear();
            self.database_catalog_connection_id = None;
        }
        self.grid_request_revision.fetch_add(1, Ordering::Relaxed);
        self.grid_total_rows = None;
        self.page_offset = 0;
        self.order_by.clear();
        self.ddl_pending_sql = None;
        self.danger_pending = false;
        self.pending_sql = None;
        self.pending_restore_path = None;
        self.query_started_at = None;
        self.objects.lock().unwrap().clear();
        self.object_views.lock().unwrap().clear();
        self.object_indexes.lock().unwrap().clear();
        self.object_functions.lock().unwrap().clear();
        self.object_catalog_loading = false;
        self.tables_loaded = false;
        self.indexes_loaded = false;
        self.functions_loaded = false;
        self.tables_expanded = false;
        self.indexes_expanded = false;
        self.functions_expanded = false;
        *self.selected_table.lock().unwrap() = None;
        for tab in &mut self.query_tabs {
            *tab.results.lock().unwrap() = Vec::new();
            *tab.output.lock().unwrap() = String::new();
            *tab.plan_text.lock().unwrap() = None;
            tab.selected_result = 0;
        }
        *self.selected_row.lock().unwrap() = None;
        *self.selected_grid_row.lock().unwrap() = None;
        *self.selected_grid_anchor.lock().unwrap() = None;
        *self.selected_grid_range.lock().unwrap() = None;
        *self.inspector.lock().unwrap() = None;
        self.grid_total_rows = None;
        self.selected_table_is_view = false;
        self.staged_row_edits.clear();
        self.staged_row_deletions.clear();
        self.staged_row_inserts.clear();
        self.grid_undo_history.clear();
        self.grid_sql_preview = None;
        self.editing_cell = None;
        self.grid_query = false;
        self.connection_server_version = None;
        self.connection_latency_ms = None;
        self.completion_provider.clear_schemas();
        *self.notice.lock().unwrap() = format!("Connecting to {}…", config.name);
        cx.notify();
        let notice = self.notice.clone();
        let runtime = self.runtime.clone();
        let query_logger = self.state.raw_query_logger(config.name.clone());
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    crate::sql_highlighting::register_dialect_languages();
                    let driver: Arc<dyn DatabaseDriver> = if config.kind == DatabaseKind::Sqlite {
                        let db = SqliteDriver::open(
                            config.sqlite_path.as_deref().unwrap_or(":memory:"),
                        )?
                        .with_query_logger(query_logger.clone());
                        if config.is_demo {
                            db.execute_sql("CREATE TABLE projects(id INTEGER PRIMARY KEY, name TEXT NOT NULL, status TEXT, stars INTEGER, homepage TEXT); INSERT INTO projects(name,status,stars,homepage) VALUES ('Tabula','active',128,'https://example.dev'),('GPUI Kit','research',64,NULL),('SQLite adapter','done',32,'');").await?;
                        }
                        Arc::new(db)
                    } else if config.kind == DatabaseKind::Clickhouse {
                        let password = get_database_password(&config)?;
                        Arc::new(
                            crate::db::clickhouse::ClickHouseDriver::connect(
                                &config,
                                password.as_ref().map(|password| password.as_str()),
                            )
                            .await?
                            .with_query_logger(query_logger.clone()),
                        )
                    } else if config.kind == DatabaseKind::Redis {
                        let password = get_database_password(&config)?;
                        Arc::new(
                            crate::db::redis::RedisDriver::connect(&config, password.as_ref().map(|password| password.as_str()))
                                .await?
                                .with_query_logger(query_logger.clone()),
                        )
                    } else if config.kind == DatabaseKind::SqlServer {
                        let password = get_database_password(&config)?;
                        Arc::new(
                            crate::db::sqlserver::SqlServerDriver::connect(&config, password.as_ref().map(|password| password.as_str()))
                                .await?
                                .with_query_logger(query_logger.clone()),
                        )
                    } else if config.kind == DatabaseKind::MongoDb {
                        let password = get_database_password(&config)?;
                        Arc::new(
                            crate::db::mongodb::MongoDriver::connect(&config, password.as_ref().map(|password| password.as_str()))
                                .await?
                                .with_query_logger(query_logger.clone()),
                        )
                    } else {
                        let password = get_database_password(&config)?;
                        Arc::new(
                            NetworkDriver::connect(&config, password.as_ref().map(|password| password.as_str()))
                                .await?
                                .with_query_logger(query_logger.clone()),
                        )
                    };
                    let ping_started = std::time::Instant::now();
                    let server = driver.ping().await?;
                    let ping_latency_ms = ping_started.elapsed().as_millis() as u64;
                    let databases = driver.list_databases().await?;
                    let schemas = driver.list_schemas().await?;
                    let current_schema = driver.current_schema().await?;
                    anyhow::Ok((
                        Active { config, driver },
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
                    databases,
                    schemas,
                    current_schema,
                    server_version,
                    latency_ms,
                )) => {
                    *notice.lock().unwrap() =
                        format!("Connected · {}", active.config.environment);
                    let _ = this.update(cx, |workspace, cx| {
                        let language = crate::sql_highlighting::language_for(&active.config.kind);
                        for tab in &workspace.query_tabs {
                            let language = language.to_owned();
                            tab.state.update(cx, |editor, cx| {
                                editor.set_highlighter(language, cx);
                            });
                        }
                        workspace.database_catalog_connection_id = Some(active.config.id.clone());
                        workspace.active = Some(active);
                        workspace.databases = databases;
                        workspace.schemas = schemas;
                        workspace.active_schema = current_schema;
                        workspace.connection_server_version = Some(server_version);
                        workspace.connection_latency_ms = Some(latency_ms);
                        cx.notify();
                    });
                }
                Err(error) => {
                    *notice.lock().unwrap() = format!("Connection failed: {error}");
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            }
        }).detach();
    }
    fn test_connection(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(config) = self.configs.get(index).cloned() else {
            return;
        };
        let notice = self.notice.clone();
        let runtime = self.runtime.clone();
        let query_logger = self.state.raw_query_logger(config.name.clone());
        cx.spawn(async move |this, cx| {
            let started = std::time::Instant::now();
            let result = runtime
                .run(async move {
                    tokio::time::timeout(std::time::Duration::from_secs(5), async {
                        let driver: Arc<dyn DatabaseDriver> = if config.kind == DatabaseKind::Sqlite
                        {
                            Arc::new(
                                SqliteDriver::open(
                                    config.sqlite_path.as_deref().unwrap_or(":memory:"),
                                )?
                                .with_query_logger(query_logger.clone()),
                            )
                        } else if config.kind == DatabaseKind::Clickhouse {
                            let password = get_database_password(&config)?;
                            Arc::new(
                                crate::db::clickhouse::ClickHouseDriver::connect(
                                    &config,
                                    password.as_ref().map(|password| password.as_str()),
                                )
                                .await?
                                .with_query_logger(query_logger.clone()),
                            )
                        } else if config.kind == DatabaseKind::Redis {
                            let password = get_database_password(&config)?;
                            Arc::new(
                                crate::db::redis::RedisDriver::connect(
                                    &config,
                                    password.as_ref().map(|password| password.as_str()),
                                )
                                .await?
                                .with_query_logger(query_logger.clone()),
                            )
                        } else if config.kind == DatabaseKind::SqlServer {
                            let password = get_database_password(&config)?;
                            Arc::new(
                                crate::db::sqlserver::SqlServerDriver::connect(
                                    &config,
                                    password.as_ref().map(|password| password.as_str()),
                                )
                                .await?
                                .with_query_logger(query_logger.clone()),
                            )
                        } else if config.kind == DatabaseKind::MongoDb {
                            let password = get_database_password(&config)?;
                            Arc::new(
                                crate::db::mongodb::MongoDriver::connect(
                                    &config,
                                    password.as_ref().map(|password| password.as_str()),
                                )
                                .await?
                                .with_query_logger(query_logger.clone()),
                            )
                        } else {
                            let password = get_database_password(&config)?;
                            Arc::new(
                                NetworkDriver::connect(
                                    &config,
                                    password.as_ref().map(|password| password.as_str()),
                                )
                                .await?
                                .with_query_logger(query_logger.clone()),
                            )
                        };
                        let server = driver.ping().await?;
                        anyhow::Ok(server.version)
                    })
                    .await
                })
                .await;
            *notice.lock().unwrap() = match result {
                Ok(Ok(Ok(version))) => format!(
                    "Connection test passed · {} ms · {}",
                    started.elapsed().as_millis(),
                    version
                ),
                Ok(Ok(Err(error))) => format!("Connection test failed: {error}"),
                Ok(Err(_)) => "Connection test timed out after 5 seconds".into(),
                Err(error) => format!("Connection test failed: {error}"),
            };
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }
    fn refresh_objects(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.active.clone() else {
            *self.notice.lock().unwrap() = "Connect to a database first".into();
            return;
        };
        if self.object_catalog_loading {
            return;
        }
        let database = match active.config.kind.clone() {
            DatabaseKind::Sqlite => "main".to_string(),
            DatabaseKind::Postgres => active.config.schema.clone().unwrap_or_default(),
            DatabaseKind::Mysql => active.config.database.clone().unwrap_or_default(),
            DatabaseKind::Clickhouse => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "default".into()),
            DatabaseKind::Redis => active.config.database.clone().unwrap_or_else(|| "0".into()),
            DatabaseKind::SqlServer => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "master".into()),
            DatabaseKind::MongoDb => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "test".into()),
        };
        let connection_id = active.config.id;
        let driver = active.driver;
        let runtime = self.runtime.clone();
        self.object_catalog_loading = true;
        *self.notice.lock().unwrap() = "Loading database objects…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move { load_object_catalog(driver.as_ref(), &database).await })
                .await;
            let _ = this.update(cx, |workspace, cx| {
                if workspace
                    .active
                    .as_ref()
                    .map_or(true, |active| active.config.id != connection_id)
                {
                    return;
                }
                workspace.object_catalog_loading = false;
                match result {
                    Ok(Ok((tables, views, indexes, functions))) => {
                        *workspace.objects.lock().unwrap() = tables;
                        *workspace.object_views.lock().unwrap() = views;
                        *workspace.object_indexes.lock().unwrap() = indexes;
                        *workspace.object_functions.lock().unwrap() = functions;
                        workspace.tables_loaded = true;
                        workspace.indexes_loaded = true;
                        workspace.functions_loaded = true;
                        *workspace.notice.lock().unwrap() = "Database objects loaded".into();
                    }
                    Ok(Err(error)) | Err(error) => {
                        *workspace.notice.lock().unwrap() =
                            format!("Could not load database objects: {error}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn toggle_object_category(&mut self, category: ObjectCatalogCategory, cx: &mut Context<Self>) {
        if self.object_catalog_loading {
            *self.notice.lock().unwrap() = "Wait for the current object request to finish".into();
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
    fn load_object_category(&mut self, category: ObjectCatalogCategory, cx: &mut Context<Self>) {
        let Some(active) = self.active.clone() else {
            *self.notice.lock().unwrap() = "Connect to a database first".into();
            cx.notify();
            return;
        };
        if self.object_catalog_loading {
            return;
        }
        let kind = active.config.kind.clone();
        let database = match kind.clone() {
            DatabaseKind::Sqlite => "main".to_string(),
            DatabaseKind::Postgres => active.config.schema.clone().unwrap_or_default(),
            DatabaseKind::Mysql => active.config.database.clone().unwrap_or_default(),
            DatabaseKind::Clickhouse => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "default".into()),
            DatabaseKind::Redis => active.config.database.clone().unwrap_or_else(|| "0".into()),
            DatabaseKind::SqlServer => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "master".into()),
            DatabaseKind::MongoDb => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "test".into()),
        };
        let connection_id = active.config.id;
        let driver = active.driver;
        let runtime = self.runtime.clone();
        self.object_catalog_loading = true;
        *self.notice.lock().unwrap() = "Loading database objects…".into();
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
                if workspace
                    .active
                    .as_ref()
                    .map_or(true, |active| active.config.id != connection_id)
                {
                    return;
                }
                workspace.object_catalog_loading = false;
                match result {
                    Ok(Ok(LoadedObjectCategory::Tables(tables, views))) => {
                        *workspace.objects.lock().unwrap() = tables;
                        *workspace.object_views.lock().unwrap() = views;
                        workspace.tables_loaded = true;
                    }
                    Ok(Ok(LoadedObjectCategory::Indexes(indexes))) => {
                        *workspace.object_indexes.lock().unwrap() = indexes;
                        workspace.indexes_loaded = true;
                    }
                    Ok(Ok(LoadedObjectCategory::Functions(functions))) => {
                        *workspace.object_functions.lock().unwrap() = functions;
                        workspace.functions_loaded = true;
                    }
                    Ok(Err(error)) | Err(error) => {
                        *workspace.notice.lock().unwrap() =
                            format!("Could not load database objects: {error}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn switch_database(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.active.as_ref() else {
            *self.notice.lock().unwrap() = "Connect to a database first".into();
            return;
        };
        if self.databases.len() < 2 {
            *self.notice.lock().unwrap() = "This connection has no other databases".into();
            return;
        }
        let current = active
            .config
            .database
            .as_deref()
            .unwrap_or(match active.config.kind {
                DatabaseKind::Clickhouse => "default",
                DatabaseKind::Redis => "0",
                DatabaseKind::SqlServer => "master",
                DatabaseKind::MongoDb => "test",
                _ => "main",
            });
        let current_index = self
            .databases
            .iter()
            .position(|database| database == current)
            .unwrap_or(0);
        let next_database = self.databases[(current_index + 1) % self.databases.len()].clone();
        self.select_database(&next_database, cx);
    }
    fn select_database(&mut self, database: &str, cx: &mut Context<Self>) {
        let current_connection = self
            .active
            .as_ref()
            .map(|active| {
                (
                    active.config.id.clone(),
                    active
                        .config
                        .database
                        .as_deref()
                        .unwrap_or(match active.config.kind {
                            DatabaseKind::Clickhouse => "default",
                            DatabaseKind::Redis => "0",
                            DatabaseKind::SqlServer => "master",
                            DatabaseKind::MongoDb => "test",
                            _ => "main",
                        })
                        .to_owned(),
                )
            })
            .or_else(|| {
                let id = self.database_catalog_connection_id.as_ref()?;
                let config = self.configs.iter().find(|config| &config.id == id)?;
                Some((
                    id.clone(),
                    config
                        .database
                        .as_deref()
                        .unwrap_or(match config.kind {
                            DatabaseKind::Clickhouse => "default",
                            DatabaseKind::Redis => "0",
                            DatabaseKind::SqlServer => "master",
                            DatabaseKind::MongoDb => "test",
                            _ => "main",
                        })
                        .to_owned(),
                ))
            });
        let Some((id, current_database)) = current_connection else {
            *self.notice.lock().unwrap() = "Connect to a database first".into();
            cx.notify();
            return;
        };
        if current_database == database {
            return;
        }
        if !self.databases.iter().any(|candidate| candidate == database) {
            *self.notice.lock().unwrap() =
                "Selected database is not available on this connection".into();
            cx.notify();
            return;
        }
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock().unwrap() =
                "Wait for the current operation to finish before switching databases".into();
            cx.notify();
            return;
        }
        if self.has_grid_drafts() {
            *self.notice.lock().unwrap() =
                "Commit or discard staged row changes before switching databases".into();
            cx.notify();
            return;
        }
        let Some(index) = self.configs.iter().position(|config| config.id == id) else {
            *self.notice.lock().unwrap() = "Active connection is not saved".into();
            return;
        };
        self.configs[index].database = Some(database.to_owned());
        self.configs[index].schema = None;
        let saved: Vec<_> = self
            .configs
            .iter()
            .filter(|config| !config.is_demo)
            .cloned()
            .collect();
        self.persist_connection_configs(
            saved,
            "Selected database changed but could not be saved",
            "Selected database saved",
            cx,
        );
        self.active = None;
        self.staged_row_edits.clear();
        self.staged_row_deletions.clear();
        self.staged_row_inserts.clear();
        self.grid_undo_history.clear();
        self.editing_cell = None;
        self.databases.clear();
        self.objects.lock().unwrap().clear();
        self.object_views.lock().unwrap().clear();
        self.object_indexes.lock().unwrap().clear();
        self.object_functions.lock().unwrap().clear();
        *self.selected_table.lock().unwrap() = None;
        self.selected_table_is_view = false;
        self.visual_conditions.clear();
        self.condition_column = None;
        *self.schema.lock().unwrap() = None;
        *self.results.lock().unwrap() = Vec::new();
        *self.notice.lock().unwrap() = format!("Connecting to {database}…");
        self.connect(index, cx);
    }
    fn select_schema(&mut self, schema: &str, cx: &mut Context<Self>) {
        let Some(active) = self.active.as_ref() else {
            *self.notice.lock().unwrap() = "Connect to a database first".into();
            cx.notify();
            return;
        };
        if active.config.kind != DatabaseKind::Postgres {
            return;
        }
        if active.config.schema.as_deref() == Some(schema) {
            return;
        }
        if !self.schemas.iter().any(|candidate| candidate == schema) {
            *self.notice.lock().unwrap() = "Selected schema is not available".into();
            cx.notify();
            return;
        }
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock().unwrap() =
                "Wait for the current operation to finish before switching schemas".into();
            cx.notify();
            return;
        }
        if self.has_grid_drafts() {
            *self.notice.lock().unwrap() =
                "Commit or discard staged row changes before switching schemas".into();
            cx.notify();
            return;
        }
        let Some(index) = self
            .configs
            .iter()
            .position(|config| config.id == active.config.id)
        else {
            *self.notice.lock().unwrap() = "Active connection is not saved".into();
            return;
        };
        self.configs[index].schema = Some(schema.to_owned());
        let saved = self
            .configs
            .iter()
            .filter(|config| !config.is_demo)
            .cloned()
            .collect();
        self.persist_connection_configs(
            saved,
            "Selected schema changed but could not be saved",
            "Selected schema saved",
            cx,
        );
        self.connect(index, cx);
    }
    fn run_query(&mut self, cx: &mut Context<Self>, confirmed: bool, override_sql: Option<String>) {
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock().unwrap() = "Wait for the current operation to finish".into();
            cx.notify();
            return;
        }
        if confirmed && !self.danger_pending {
            *self.notice.lock().unwrap() = "No pending risky query to confirm".into();
            cx.notify();
            return;
        }
        let Some(active) = self.active.clone() else {
            *self.notice.lock().unwrap() = "Connect to a database first".into();
            cx.notify();
            return;
        };
        if let Some(editor_id) = self.input.as_ref().map(|input| input.entity_id())
            && let Some(index) = self
                .query_tabs
                .iter()
                .position(|tab| tab.state.entity_id() == editor_id)
        {
            self.activate_query_tab(index);
        }
        let sql = if confirmed {
            self.pending_sql.clone().unwrap_or_default()
        } else {
            override_sql.unwrap_or_else(|| {
                self.input
                    .as_ref()
                    .map(|i| i.read(cx).value().to_string())
                    .unwrap_or_default()
            })
        };
        let ddl_commit = self.ddl_pending_sql.as_deref() == Some(sql.as_str());
        if self.ddl_pending_sql.is_some() && !ddl_commit && !confirmed {
            self.ddl_pending_sql = None;
            self.ddl_draft_open = true;
        }
        let redis_commands = if active.config.kind == DatabaseKind::Redis {
            match crate::db::redis::parse_commands(&sql) {
                Ok(commands) => Some(commands),
                Err(error) => {
                    *self.notice.lock().unwrap() = format!("Invalid Redis command: {error}");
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
                    *self.notice.lock().unwrap() = format!("Invalid MongoDB command: {error}");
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
            crate::db::sql_splitter::split_sql_with_kind(&sql, Some(&active.config.kind))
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
                    Some(&active.config.kind),
                )
            })
        };
        if self.has_grid_drafts() && has_write {
            *self.notice.lock().unwrap() =
                "Commit or discard staged row changes before executing a write operation".into();
            cx.notify();
            return;
        }
        if active.config.read_only && has_write {
            if ddl_commit {
                self.ddl_pending_sql = None;
                self.ddl_draft_open = true;
            }
            *self.notice.lock().unwrap() = "Blocked: connection is read-only".into();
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
                    Some(&active.config.kind),
                )
            })
        };
        if active.config.safe_mode && !confirmed && is_unsafe {
            self.danger_pending = true;
            self.pending_sql = Some(sql);
            *self.notice.lock().unwrap() =
                "Potentially destructive database operation detected. Review it, then choose Confirm risky operation.".into();
            cx.notify();
            return;
        }
        let query_editor_id = self.input.as_ref().map(|input| input.entity_id());
        let query_tab_index = query_editor_id.and_then(|editor_id| {
            self.query_tabs
                .iter()
                .position(|tab| tab.state.entity_id() == editor_id)
        });
        let results = query_tab_index
            .and_then(|index| self.query_tabs.get(index).map(|tab| tab.results.clone()))
            .unwrap_or_else(|| self.results.clone());
        let output = query_tab_index
            .and_then(|index| self.query_tabs.get(index).map(|tab| tab.output.clone()))
            .unwrap_or_else(|| self.output.clone());
        let plan_text = query_tab_index
            .and_then(|index| self.query_tabs.get(index).map(|tab| tab.plan_text.clone()))
            .unwrap_or_else(|| self.plan_text.clone());
        let explain_mode = self.pending_explain.take();
        let plan_kind = active.config.kind.clone();
        if explain_mode.is_some() {
            *plan_text.lock().unwrap() = None;
            *results.lock().unwrap() = Vec::new();
        } else {
            *plan_text.lock().unwrap() = None;
        }
        self.danger_pending = false;
        self.pending_sql = None;
        let notice = self.notice.clone();
        let state = self.state.clone();
        let connection = active.config.name.clone();
        let history_database = history_database_name(&active.config);
        let runtime = self.runtime.clone();
        let driver = active.driver.clone();
        let refresh_driver = active.driver.clone();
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
        let refresh_database = match active.config.kind {
            DatabaseKind::Sqlite => "main".to_string(),
            DatabaseKind::Postgres => active.config.schema.clone().unwrap_or_default(),
            DatabaseKind::Mysql => active.config.database.clone().unwrap_or_default(),
            DatabaseKind::Clickhouse => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "default".into()),
            DatabaseKind::Redis => active.config.database.clone().unwrap_or_else(|| "0".into()),
            DatabaseKind::SqlServer => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "master".into()),
            DatabaseKind::MongoDb => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "test".into()),
        };
        let objects = self.objects.clone();
        let object_views = self.object_views.clone();
        let object_indexes = self.object_indexes.clone();
        let object_functions = self.object_functions.clone();
        let query_sql = sql.clone();
        let query_kind = plan_kind.clone();
        let cancel = tokio_util::sync::CancellationToken::new();
        self.query_cancel = Some(cancel.clone());
        self.is_running = true;
        self.query_started_at = Some(std::time::Instant::now());
        self.grid_query = false;
        self.editing_cell = None;
        *self.selected_grid_row.lock().unwrap() = None;
        *self.selected_grid_anchor.lock().unwrap() = None;
        *self.selected_grid_range.lock().unwrap() = None;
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
                        } else {
                            driver.execute_sql(&query_sql).await
                        }
                    };
                    tokio::select! {
                        result = execute => Some(result),
                        _ = cancel.cancelled() => {
                            match driver.cancel_running_query().await {
                                Ok(()) => None,
                                Err(error) => Some(Err(error.context("could not cancel the running database query"))),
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
                    let _ = state.record_query_with_database_async(
                        &runtime,
                        &connection,
                        &history_database,
                        &sql,
                        started.elapsed().as_millis() as u64,
                        0,
                        "cancelled",
                    )
                    .await;
                    if plan_kind == DatabaseKind::SqlServer {
                        *output.lock().unwrap() = "Query cancelled; SQL Server session reconnecting".into();
                        *notice.lock().unwrap() = "Query cancelled · SQL Server session reconnecting; active transaction rolled back".into();
                    } else {
                        *output.lock().unwrap() = "Query cancelled".into();
                        *notice.lock().unwrap() = "Query cancelled".into();
                    }
                }
                Some(Ok(r)) => {
                    if explain_mode.is_some() {
                        *plan_text.lock().unwrap() =
                            crate::db::explain::render_plan(&plan_kind, &r);
                    }
                    if refresh_catalog {
                        if let Ok(Ok((tables, views, indexes, functions))) = runtime
                            .run(async move {
                                load_object_catalog(refresh_driver.as_ref(), &refresh_database)
                                    .await
                            })
                            .await
                        {
                            *objects.lock().unwrap() = tables;
                            *object_views.lock().unwrap() = views;
                            *object_indexes.lock().unwrap() = indexes;
                            *object_functions.lock().unwrap() = functions;
                        }
                    }
                    let count = r
                        .iter()
                        .map(|x| x.rows.len() as u64 + x.affected_rows)
                        .sum::<u64>();
                    let elapsed = started.elapsed().as_millis() as u64;
                    let _ = state
                        .record_query_with_database_async(
                            &runtime,
                            &connection,
                            &history_database,
                            &sql,
                            elapsed,
                            count,
                            "success",
                        )
                        .await;
                    completed_results = Some(r);
                    *output.lock().unwrap() = format!("{count} rows · {elapsed} ms",);
                    *notice.lock().unwrap() = "Query completed".into();
                }
                Some(Err(e)) => {
                    *plan_text.lock().unwrap() = None;
                    let _ = state.record_query_detail_with_database_async(
                        &runtime,
                        &connection,
                        &history_database,
                        &sql,
                        started.elapsed().as_millis() as u64,
                        0,
                        "error",
                        Some(&e.to_string()),
                    )
                    .await;
                    *output.lock().unwrap() = e.to_string();
                    *notice.lock().unwrap() = "Query failed".into();
                }
            }
            let _ = this.update(cx, |s, cx| {
                s.is_running = false;
                s.query_cancel = None;
                s.query_started_at = None;
                if let Some(index) = query_editor_id.and_then(|editor_id| {
                    s.query_tabs
                        .iter()
                        .position(|tab| tab.state.entity_id() == editor_id)
                }) {
                    if let Some(completed) = completed_results.take() {
                        *s.query_tabs[index].results.lock().unwrap() = completed;
                    }
                    let result_tab_is_active = index == s.active_tab_index;
                    if result_tab_is_active {
                        s.results = s.query_tabs[index].results.clone();
                    }
                    s.invalidate_plugin_rows();
                    s.query_tabs[index].selected_result = 0;
                    if result_tab_is_active {
                        s.selected_result = 0;
                        s.frozen_columns.clear();
                        s.grid_horizontal_scroll.set_offset(point(px(0.), px(0.)));
                        s.grid_vertical_scroll
                            .scroll_to_item(0, ScrollStrategy::Top);
                        s.grid_query = false;
                    }
                    let panel = s.query_tabs[index].panel.clone();
                    panel.update(cx, |_, cx| cx.notify());
                }
                s.requested_history_filter = None;
                s.history_load_revision.fetch_add(1, Ordering::Relaxed);
                if ddl_commit {
                    s.ddl_pending_sql = None;
                    if query_succeeded {
                        s.ddl_columns.clear();
                        s.ddl_column_changes.clear();
                        s.ddl_drop_columns.clear();
                        s.ddl_indexes.clear();
                        s.ddl_drop_indexes.clear();
                        s.ddl_draft_open = false;
                    } else {
                        s.ddl_draft_open = true;
                    }
                }
                cx.notify();
            });
        }).detach();
    }
    fn run_current_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
            self.active.as_ref().map(|active| &active.config.kind),
        ) {
            statement
        } else {
            *self.notice.lock().unwrap() = "No SQL statement at the cursor".into();
            cx.notify();
            return;
        };
        let _ = window;
        self.run_query(cx, false, Some(sql));
    }
    fn run_all_query(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.input.as_ref() else {
            return;
        };
        let sql = input.read(cx).value().to_string();
        if crate::db::sql_splitter::split_sql_with_kind(
            &sql,
            self.active.as_ref().map(|active| &active.config.kind),
        )
        .is_empty()
        {
            *self.notice.lock().unwrap() = "The SQL editor is empty".into();
            cx.notify();
            return;
        }
        self.run_query(cx, false, Some(sql));
    }
    fn run_explain(&mut self, analyze: bool, cx: &mut Context<Self>) {
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock().unwrap() = "Wait for the current operation to finish".into();
            cx.notify();
            return;
        }
        let Some(active) = self.active.as_ref() else {
            *self.notice.lock().unwrap() = "Connect to a database first".into();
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
                Some(&active.config.kind),
            )
            .unwrap_or_default()
        };
        if let Err(error) = crate::db::explain::explain_sql(&active.config.kind, &sql, analyze) {
            *self.notice.lock().unwrap() = format!("Cannot explain query: {error}");
            cx.notify();
            return;
        }
        self.pending_explain = Some(analyze);
        self.run_query(cx, false, Some(sql));
    }
    fn find_pattern(&self, cx: &Context<Self>) -> anyhow::Result<regex::Regex> {
        let query = self
            .find_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        if query.is_empty() {
            anyhow::bail!("Enter text to find");
        }
        let pattern = if self.find_regex {
            query
        } else {
            regex::escape(&query)
        };
        regex::RegexBuilder::new(&pattern)
            .case_insensitive(!self.find_case_sensitive)
            .build()
            .map_err(Into::into)
    }
    fn find_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.input.as_ref().cloned() else {
            return;
        };
        let pattern = match self.find_pattern(cx) {
            Ok(pattern) => pattern,
            Err(error) => {
                *self.notice.lock().unwrap() = error.to_string();
                cx.notify();
                return;
            }
        };
        let text_state = input.read(cx);
        let text = text_state.value().to_string();
        let selection = text_state.selected_range();
        let cursor = if selection.start < selection.end {
            selection.end
        } else {
            text_state.cursor()
        };
        let range = pattern
            .find_iter(&text)
            .find(|matched| matched.start() >= cursor)
            .or_else(|| pattern.find(&text))
            .map(|matched| matched.start()..matched.end());
        let Some(range) = range else {
            *self.notice.lock().unwrap() = "No matches found".into();
            cx.notify();
            return;
        };
        input.update(cx, |editor, cx| {
            let focus = editor.presentation().focus_handle().clone();
            editor.set_selected_range(range, cx);
            window.focus(&focus, cx);
        });
        *self.notice.lock().unwrap() = "Match selected".into();
        cx.notify();
    }
    fn select_all_matches(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.input.as_ref().cloned() else {
            return;
        };
        let pattern = match self.find_pattern(cx) {
            Ok(pattern) => pattern,
            Err(error) => {
                *self.notice.lock().unwrap() = error.to_string();
                cx.notify();
                return;
            }
        };
        let text = input.read(cx).value().to_string();
        let ranges = pattern
            .find_iter(&text)
            .filter(|matched| matched.start() < matched.end())
            .map(|matched| matched.start()..matched.end())
            .collect::<Vec<_>>();
        if ranges.is_empty() {
            *self.notice.lock().unwrap() = "No non-empty matches found".into();
            cx.notify();
            return;
        }
        let count = ranges.len();
        input.update(cx, |editor, cx| {
            let focus = editor.presentation().focus_handle().clone();
            editor.set_selected_range(ranges[0].clone(), cx);
            for range in ranges.into_iter().skip(1) {
                editor.add_selection(range, cx);
            }
            window.focus(&focus, cx);
        });
        *self.notice.lock().unwrap() = format!("Selected {count} matches for multi-cursor editing");
        cx.notify();
    }
    fn replace_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.input.as_ref().cloned() else {
            return;
        };
        let pattern = match self.find_pattern(cx) {
            Ok(pattern) => pattern,
            Err(error) => {
                *self.notice.lock().unwrap() = error.to_string();
                cx.notify();
                return;
            }
        };
        let replacement = self
            .replace_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let text = input.read(cx).value().to_string();
        let range = input.read(cx).selected_range();
        let Some(matched) = text
            .get(range.clone())
            .filter(|value| pattern.is_match(value))
        else {
            *self.notice.lock().unwrap() = "Select a current match before replacing".into();
            cx.notify();
            return;
        };
        let replaced = pattern.replace(matched, replacement.as_str()).into_owned();
        let updated = format!("{}{}{}", &text[..range.start], replaced, &text[range.end..]);
        input.update(cx, |editor, cx| {
            let focus = editor.presentation().focus_handle().clone();
            editor.replace_all(updated, window, cx);
            window.focus(&focus, cx);
        });
        *self.notice.lock().unwrap() = "Current match replaced".into();
        cx.notify();
    }
    fn replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.input.as_ref().cloned() else {
            return;
        };
        let pattern = match self.find_pattern(cx) {
            Ok(pattern) => pattern,
            Err(error) => {
                *self.notice.lock().unwrap() = error.to_string();
                cx.notify();
                return;
            }
        };
        let replacement = self
            .replace_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let text = input.read(cx).value().to_string();
        let count = pattern.find_iter(&text).count();
        if count == 0 {
            *self.notice.lock().unwrap() = "No matches found".into();
            cx.notify();
            return;
        }
        let updated = pattern
            .replace_all(&text, replacement.as_str())
            .into_owned();
        input.update(cx, |editor, cx| {
            let focus = editor.presentation().focus_handle().clone();
            editor.replace_all(updated, window, cx);
            window.focus(&focus, cx);
        });
        *self.notice.lock().unwrap() = format!("Replaced {count} matches");
        cx.notify();
    }
    fn format_active_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.input.as_ref().cloned() else {
            return;
        };
        let sql = input.read(cx).value().to_string();
        let formatted = crate::db::sql_splitter::format_sql_with_options(
            &sql,
            self.active.as_ref().map(|active| &active.config.kind),
            self.formatter_lowercase_keywords,
            self.formatter_indent_width as usize,
        );
        input.update(cx, |editor, cx| editor.set_value(formatted, window, cx));
        *self.notice.lock().unwrap() = "SQL formatted".into();
    }
    fn highlight_matching_bracket(&mut self, cx: &mut Context<Self>) {
        if self.update_bracket_highlight(cx) {
            *self.notice.lock().unwrap() = "Matching brackets highlighted".into();
        } else {
            *self.notice.lock().unwrap() = "No matching bracket at the cursor".into();
        }
        cx.notify();
    }
    fn update_bracket_highlight(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(input) = self.input.as_ref().cloned() else {
            return false;
        };
        if let Some(previous) = self.bracket_decorations.take() {
            previous.dispose(cx);
        }
        let (text, cursor) = {
            let editor = input.read(cx);
            (editor.value().to_string(), editor.cursor())
        };
        let kind = self
            .active
            .as_ref()
            .map(|active| active.config.kind.clone())
            .unwrap_or(DatabaseKind::Sqlite);
        let Some((left, right)) = matching_sql_brackets(&text, cursor, &kind) else {
            return false;
        };
        let collection = input.update(cx, |editor, cx| {
            editor.create_range_decorations_collection(Vec::new(), cx)
        });
        let color = theme_rgb(0x3b82f6);
        collection.set(
            vec![
                gpui_kit::component::input::RangeDecoration::new(left)
                    .with_style(gpui_kit::component::input::RangeDecorationStyle::Fill)
                    .with_color(color.into()),
                gpui_kit::component::input::RangeDecoration::new(right)
                    .with_style(gpui_kit::component::input::RangeDecorationStyle::Fill)
                    .with_color(color.into()),
            ],
            cx,
        );
        self.bracket_decorations = Some(collection);
        true
    }
    fn cancel_query(&mut self) {
        if let Some(token) = &self.query_cancel {
            token.cancel();
            *self.notice.lock().unwrap() = "Cancelling query…".into();
        } else if let Some(token) = &self.export_cancel {
            token.cancel();
            *self.notice.lock().unwrap() = "Cancelling export…".into();
        } else if let Some(token) = &self.restore_cancel {
            token.cancel();
            *self.notice.lock().unwrap() = "Cancelling SQL restore…".into();
        }
    }
    fn begin_export(&mut self) -> Option<tokio_util::sync::CancellationToken> {
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock().unwrap() =
                "Wait for the current database operation to finish".into();
            return None;
        }
        let token = tokio_util::sync::CancellationToken::new();
        self.export_progress.store(0, Ordering::Relaxed);
        self.export_cancel = Some(token.clone());
        Some(token)
    }
    fn watch_export_progress(&self, cx: &mut Context<Self>, label: String) {
        let progress = self.export_progress.clone();
        let notice = self.notice.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(200))
                    .await;
                let _rows_exported = progress.load(Ordering::Relaxed);
                let keep_watching = this
                    .update(cx, |state, cx| {
                        let Some(cancel) = state.export_cancel.as_ref() else {
                            return false;
                        };
                        if cancel.is_cancelled() {
                            *notice.lock().unwrap() = format!("Cancelling {label}…");
                        } else {
                            *notice.lock().unwrap() = label.clone();
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_watching {
                    break;
                }
            }
        })
        .detach();
    }
    fn save_display_settings(
        &self,
        follow_system: bool,
        failure_context: &'static str,
        cx: &mut Context<Self>,
    ) {
        let mut settings = crate::config::settings::load();
        settings.light_theme = self.light_theme;
        settings.follow_system = follow_system;
        settings.formatter_lowercase_keywords = self.formatter_lowercase_keywords;
        settings.formatter_indent_width = self.formatter_indent_width;
        settings.editor_font_size = self.editor_font_size;
        settings.grid_row_height = self.grid_row_height;
        settings.result_panel_height = self.result_panel_height as u16;
        settings.editor_font_family = self.editor_font_family.clone();
        let runtime = self.runtime.clone();
        let revision = self.settings_revision.fetch_add(1, Ordering::Relaxed) + 1;
        let latest_revision = self.settings_revision.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(150))
                .await;
            if latest_revision.load(Ordering::Relaxed) != revision {
                return;
            }
            let result = runtime
                .run_blocking(move || {
                    crate::config::settings::save_if_current(&settings, revision, &latest_revision)
                })
                .await;
            if let Err(error) = result {
                let _ = this.update(cx, |workspace, cx| {
                    *workspace.notice.lock().unwrap() = format!("{failure_context}: {error}");
                    cx.notify();
                });
            }
        })
        .detach();
    }
    fn apply_editor_font_family(&mut self, family: String, cx: &mut Context<Self>) {
        let family = family.trim();
        if family.is_empty() || family.len() > 128 {
            *self.notice.lock().unwrap() = "Font family must contain 1–128 characters".into();
            cx.notify();
            return;
        }
        self.editor_font_family = family.to_owned();
        self.save_display_settings(
            self.follow_system_theme,
            "Editor font preference could not be saved",
            cx,
        );
        cx.notify();
    }
    fn cycle_editor_font_size(&mut self, cx: &mut Context<Self>) {
        self.editor_font_size = match self.editor_font_size {
            10 => 12,
            12 => 14,
            14 => 16,
            _ => 10,
        };
        self.save_display_settings(
            self.follow_system_theme,
            "Editor font preference could not be saved",
            cx,
        );
        cx.notify();
    }
    fn cycle_grid_row_height(&mut self, cx: &mut Context<Self>) {
        self.grid_row_height = match self.grid_row_height {
            28 => 36,
            36 => 44,
            _ => 28,
        };
        self.save_display_settings(
            self.follow_system_theme,
            "Grid density preference could not be saved",
            cx,
        );
        cx.notify();
    }
    fn cycle_formatter_case(&mut self, cx: &mut Context<Self>) {
        self.formatter_lowercase_keywords = !self.formatter_lowercase_keywords;
        self.save_display_settings(
            self.follow_system_theme,
            "Formatter preference could not be saved",
            cx,
        );
        cx.notify();
    }
    fn cycle_formatter_indent(&mut self, cx: &mut Context<Self>) {
        self.formatter_indent_width = match self.formatter_indent_width {
            2 => 4,
            4 => 8,
            _ => 2,
        };
        self.save_display_settings(
            self.follow_system_theme,
            "Formatter preference could not be saved",
            cx,
        );
        cx.notify();
    }
    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.light_theme = !self.light_theme;
        LIGHT_THEME.store(self.light_theme, Ordering::Relaxed);
        self.follow_system_theme = false;
        self.save_display_settings(false, "Theme changed but settings could not be saved", cx);
        cx.notify();
    }
    fn use_system_theme(&mut self, cx: &mut Context<Self>) {
        self.follow_system_theme = true;
        self.save_display_settings(
            true,
            "System theme enabled but settings could not be saved",
            cx,
        );
        cx.notify();
    }
    fn set_active_read_only(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.is_running || self.is_importing {
            *self.notice.lock().unwrap() =
                "Wait for the current database operation to finish before changing read-only mode"
                    .into();
            cx.notify();
            return;
        }
        let Some(active) = &mut self.active else {
            *self.notice.lock().unwrap() = "Connect to a database first".into();
            return;
        };
        active.config.read_only = enabled;
        let id = active.config.id.clone();
        for config in &mut self.configs {
            if config.id == id {
                config.read_only = enabled;
            }
        }
        let saved: Vec<_> = self
            .configs
            .iter()
            .filter(|config| !config.is_demo)
            .cloned()
            .collect();
        self.persist_connection_configs(
            saved,
            "Read-only mode changed but could not be saved",
            if enabled {
                "Read-only mode enabled for this connection"
            } else {
                "Read-only mode disabled for this connection"
            },
            cx,
        );
        cx.notify();
    }
    fn set_active_safe_mode(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.is_running || self.is_importing {
            *self.notice.lock().unwrap() =
                "Wait for the current database operation to finish before changing safe mode"
                    .into();
            cx.notify();
            return;
        }
        let Some(active) = &mut self.active else {
            *self.notice.lock().unwrap() = "Connect to a database first".into();
            return;
        };
        active.config.safe_mode = enabled;
        let id = active.config.id.clone();
        for config in &mut self.configs {
            if config.id == id {
                config.safe_mode = enabled;
            }
        }
        let saved: Vec<_> = self
            .configs
            .iter()
            .filter(|config| !config.is_demo)
            .cloned()
            .collect();
        self.persist_connection_configs(
            saved,
            "Safe mode changed but could not be saved",
            if enabled {
                "Safe mode enabled for this connection"
            } else {
                "Safe mode disabled for this connection"
            },
            cx,
        );
        cx.notify();
    }

    fn persist_connection_configs(
        &self,
        configs: Vec<ConnectionConfig>,
        failure_context: &'static str,
        success_message: &'static str,
        cx: &mut Context<Self>,
    ) {
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let revision = self
            .connection_persist_revision
            .fetch_add(1, Ordering::Relaxed)
            + 1;
        let latest_revision = self.connection_persist_revision.clone();
        let write_revision = latest_revision.clone();
        let reload_runtime = runtime.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || {
                    connection::save_connections_if_current(&configs, revision, &write_revision)
                })
                .await;
            match result {
                Ok(true) if !success_message.is_empty() => {
                    *notice.lock().unwrap() = success_message.into()
                }
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => {
                    let message = if latest_revision.load(Ordering::Relaxed) == revision {
                        match reload_runtime
                            .run_blocking(connection::load_connections)
                            .await
                        {
                            Ok(configs) => {
                                let _ = this.update(cx, |workspace, cx| {
                                    workspace.configs = include_demo_connection(configs);
                                    if let Some(active) = &mut workspace.active {
                                        if let Some(saved) = workspace
                                            .configs
                                            .iter()
                                            .find(|config| config.id == active.config.id)
                                        {
                                            active.config = saved.clone();
                                        }
                                    }
                                    cx.notify();
                                });
                                format!("{failure_context}: {error}. Restored the saved connection settings.")
                            }
                            Err(reload_error) => format!(
                                "{failure_context}: {error}. Could not reload saved settings: {reload_error}"
                            ),
                        }
                    } else {
                        format!("{failure_context}: {error}")
                    };
                    *notice.lock().unwrap() = message;
                }
            }
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }
    fn export_current(&mut self, format: &'static str, cx: &mut Context<Self>) {
        let results = self.results.lock().unwrap();
        let Some(result) = results
            .get(self.selected_result.min(results.len().saturating_sub(1)))
            .cloned()
        else {
            *self.notice.lock().unwrap() = "There are no query results to export".into();
            return;
        };
        drop(results);
        let notice = self.notice.clone();
        let kind = self
            .active
            .as_ref()
            .map(|active| active.config.kind.clone())
            .unwrap_or(DatabaseKind::Sqlite);
        if format == "sql" && matches!(kind, DatabaseKind::MongoDb | DatabaseKind::Redis) {
            *self.notice.lock().unwrap() =
                "SQL INSERT export is not supported for MongoDB or Redis".into();
            cx.notify();
            return;
        }
        let Some(cancel) = self.begin_export() else {
            return;
        };
        let was_cancelled = cancel.clone();
        let progress = self.export_progress.clone();
        self.watch_export_progress(cx, format!("Exporting query result as {format}"));
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let saved = runtime
                .run(async move {
                    let cancel_for_write = cancel.clone();
                    let progress_for_write = progress.clone();
                    tokio::task::spawn_blocking(move || {
                        if format == "xlsx" {
                            let mut workbook = export::ExcelStream::create("Results")?;
                            workbook.write_page_cancellable(
                                &result,
                                Some(&cancel_for_write),
                                Some(&progress_for_write),
                            )?;
                            if cancel_for_write.is_cancelled() {
                                anyhow::bail!("Export cancelled");
                            }
                            return workbook.finish();
                        }
                        let stream_format = match format {
                            "json" => export::StreamFormat::Json,
                            "ndjson" => export::StreamFormat::Ndjson,
                            "sql" => export::StreamFormat::Sql,
                            _ => export::StreamFormat::Csv,
                        };
                        let mut stream =
                            export::ExportStream::create(stream_format, kind, "exported_data")?;
                        stream.write_page_cancellable(
                            &result,
                            Some(&cancel_for_write),
                            Some(&progress_for_write),
                        )?;
                        if cancel_for_write.is_cancelled() {
                            anyhow::bail!("Export cancelled");
                        }
                        stream.finish()
                    })
                    .await?
                })
                .await;
            match saved {
                Ok(Ok(path)) => *notice.lock().unwrap() = format!("Exported to {}", path.display()),
                Ok(Err(_)) | Err(_) if was_cancelled.is_cancelled() => {
                    *notice.lock().unwrap() = "Query result export cancelled".into()
                }
                Ok(Err(error)) => *notice.lock().unwrap() = format!("Export failed: {error}"),
                Err(error) => *notice.lock().unwrap() = format!("Export failed: {error}"),
            };
            let _ = this.update(cx, |state, cx| {
                state.export_cancel = None;
                cx.notify();
            });
        })
        .detach();
    }
    fn execute_table_action(&mut self, drop_table: bool, cx: &mut Context<Self>) {
        if self.has_grid_drafts() {
            *self.notice.lock().unwrap() =
                "Commit or discard staged row changes before dropping or truncating a table".into();
            cx.notify();
            return;
        }
        let (Some(active), Some(table)) = (
            self.active.as_ref(),
            self.selected_table.lock().unwrap().clone(),
        ) else {
            *self.notice.lock().unwrap() = "Select a table first".into();
            cx.notify();
            return;
        };
        if self.selected_table_is_view {
            *self.notice.lock().unwrap() = "Table actions are unavailable for views".into();
            cx.notify();
            return;
        }
        if active.config.read_only {
            *self.notice.lock().unwrap() = "Blocked: connection is read-only".into();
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
            *self.notice.lock().unwrap() =
                "Drop and truncate actions are not supported for this data source".into();
            cx.notify();
            return;
        }
        let table_identifier = match active.config.kind {
            DatabaseKind::Mysql => format!("`{}`", table.replace('`', "``")),
            DatabaseKind::SqlServer => table
                .split('.')
                .map(|part| format!("[{}]", part.replace(']', "]]")))
                .collect::<Vec<_>>()
                .join("."),
            _ => format!("\"{}\"", table.replace('"', "\"\"")),
        };
        let sql = if drop_table {
            format!("DROP TABLE {table_identifier};")
        } else if active.config.kind == DatabaseKind::Sqlite {
            format!("DELETE FROM {table_identifier};")
        } else {
            format!("TRUNCATE TABLE {table_identifier};")
        };
        self.run_query(cx, false, Some(sql));
    }
    fn export_table(&mut self, format: export::StreamFormat, cx: &mut Context<Self>) {
        let (Some(active), Some(table)) = (
            self.active.clone(),
            self.selected_table.lock().unwrap().clone(),
        ) else {
            *self.notice.lock().unwrap() = "Select a table before exporting it".into();
            return;
        };
        if matches!(format, export::StreamFormat::Sql)
            && matches!(
                active.config.kind.clone(),
                DatabaseKind::MongoDb | DatabaseKind::Redis
            )
        {
            *self.notice.lock().unwrap() =
                "SQL INSERT export is not supported for MongoDB or Redis".into();
            return;
        }
        let Some(cancel) = self.begin_export() else {
            return;
        };
        let was_cancelled = cancel.clone();
        *self.notice.lock().unwrap() = format!("Exporting {table}…");
        self.watch_export_progress(cx, format!("Exporting {table}"));
        let notice = self.notice.clone();
        let runtime = self.runtime.clone();
        let progress = self.export_progress.clone();
        let kind = active.config.kind.clone();
        let database = match kind.clone() {
            DatabaseKind::Sqlite => "main".to_string(),
            DatabaseKind::Postgres => active.config.schema.clone().unwrap_or_default(),
            DatabaseKind::Mysql => active.config.database.clone().unwrap_or_default(),
            DatabaseKind::Clickhouse => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "default".into()),
            DatabaseKind::Redis => active.config.database.clone().unwrap_or_else(|| "0".into()),
            DatabaseKind::SqlServer => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "master".into()),
            DatabaseKind::MongoDb => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "test".into()),
        };
        let query_schema =
            (kind == DatabaseKind::Postgres && !database.is_empty()).then(|| database.clone());
        let kind = active.config.kind.clone();
        let driver = active.driver.clone();
        let dump_mode = self.sql_dump_mode;
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    let schema = driver.describe_table(&database, &table).await?;
                    if matches!(format, export::StreamFormat::Sql) {
                        let progress = progress.clone();
                        let mut stream = export::SqlDumpStream::create(
                            kind.clone(),
                            &table,
                            dump_mode,
                            query_schema.as_deref(),
                            matches!(
                                dump_mode,
                                export::SqlDumpMode::StructureOnly
                                    | export::SqlDumpMode::StructureAndData
                            )
                            .then_some(&schema),
                        )?;
                        let identity_insert = kind == DatabaseKind::SqlServer
                            && !matches!(dump_mode, export::SqlDumpMode::StructureOnly)
                            && schema
                                .columns
                                .iter()
                                .any(|column| column.extra.starts_with("IDENTITY("));
                        if identity_insert {
                            stream.set_identity_insert(&table, true)?;
                        }
                        if !matches!(dump_mode, export::SqlDumpMode::StructureOnly) {
                            let page_size = 1000_u32;
                            let mut offset = 0_u64;
                            loop {
                                if cancel.is_cancelled() {
                                    anyhow::bail!("Export cancelled");
                                }
                                let page = export::query_page_cancellable(
                                    driver.as_ref(),
                                    crate::db::PageQueryRequest {
                                        table: table.clone(),
                                        schema: query_schema.clone(),
                                        limit: page_size,
                                        offset,
                                        order_by: export::table_export_order(&schema),
                                        where_clause: None,
                                    },
                                    &cancel,
                                )
                                .await?;
                                let rows = page.rows.len();
                                stream.write_page_with_schema_cancellable(
                                    &page,
                                    &schema,
                                    Some(&cancel),
                                )?;
                                progress
                                    .store(offset.saturating_add(rows as u64), Ordering::Relaxed);
                                if rows < page_size as usize {
                                    break;
                                }
                                offset = offset.saturating_add(rows as u64);
                            }
                        }
                        if identity_insert {
                            stream.set_identity_insert(&table, false)?;
                        }
                        if cancel.is_cancelled() {
                            anyhow::bail!("Export cancelled");
                        }
                        return stream.finish();
                    }
                    let mut stream = export::ExportStream::create(format, kind.clone(), &table)?;
                    let progress = progress.clone();
                    let page_size = 1000_u32;
                    let mut offset = 0_u64;
                    loop {
                        if cancel.is_cancelled() {
                            anyhow::bail!("Export cancelled");
                        }
                        let page = export::query_page_cancellable(
                            driver.as_ref(),
                            crate::db::PageQueryRequest {
                                table: table.clone(),
                                schema: query_schema.clone(),
                                limit: page_size,
                                offset,
                                order_by: export::table_export_order(&schema),
                                where_clause: None,
                            },
                            &cancel,
                        )
                        .await?;
                        let rows = page.rows.len();
                        stream.write_page_cancellable(&page, Some(&cancel), None)?;
                        progress.store(offset.saturating_add(rows as u64), Ordering::Relaxed);
                        if rows < page_size as usize {
                            break;
                        }
                        offset = offset.saturating_add(rows as u64);
                    }
                    if cancel.is_cancelled() {
                        anyhow::bail!("Export cancelled");
                    }
                    stream.finish()
                })
                .await;
            match result {
                Ok(Ok(path)) => {
                    *notice.lock().unwrap() = format!("Exported table to {}", path.display())
                }
                Ok(Err(error)) | Err(error) => {
                    *notice.lock().unwrap() = if was_cancelled.is_cancelled() {
                        export_cancelled_notice("Table export", &error)
                    } else {
                        format!("Table export failed: {error}")
                    }
                }
            }
            let _ = this.update(cx, |state, cx| {
                state.export_cancel = None;
                cx.notify();
            });
        })
        .detach();
    }
    fn export_table_xlsx(&mut self, cx: &mut Context<Self>) {
        let (Some(active), Some(table)) = (
            self.active.clone(),
            self.selected_table.lock().unwrap().clone(),
        ) else {
            *self.notice.lock().unwrap() = "Select a table before exporting it".into();
            return;
        };
        let Some(cancel) = self.begin_export() else {
            return;
        };
        let was_cancelled = cancel.clone();
        let driver = active.driver.clone();
        let database = match active.config.kind.clone() {
            DatabaseKind::Sqlite => "main".to_string(),
            DatabaseKind::Postgres => active.config.schema.clone().unwrap_or_default(),
            DatabaseKind::Mysql => active.config.database.clone().unwrap_or_default(),
            DatabaseKind::Clickhouse => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "default".into()),
            DatabaseKind::Redis => active.config.database.clone().unwrap_or_else(|| "0".into()),
            DatabaseKind::SqlServer => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "master".into()),
            DatabaseKind::MongoDb => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "test".into()),
        };
        let query_schema = (active.config.kind == DatabaseKind::Postgres && !database.is_empty())
            .then(|| database.clone());
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        *notice.lock().unwrap() = format!("Exporting {table} to Excel…");
        self.watch_export_progress(cx, format!("Exporting {table} to Excel"));
        let progress = self.export_progress.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    let schema = driver.describe_table(&database, &table).await?;
                    let mut workbook = export::ExcelStream::create(&table)?;
                    let progress = progress.clone();
                    let mut offset = 0_u64;
                    let page_size = 1000_u32;
                    loop {
                        if cancel.is_cancelled() {
                            anyhow::bail!("Export cancelled");
                        }
                        let page = export::query_page_cancellable(
                            driver.as_ref(),
                            crate::db::PageQueryRequest {
                                table: table.clone(),
                                schema: query_schema.clone(),
                                limit: page_size,
                                offset,
                                order_by: export::table_export_order(&schema),
                                where_clause: None,
                            },
                            &cancel,
                        )
                        .await?;
                        let rows = page.rows.len();
                        workbook.write_page_cancellable(&page, Some(&cancel), None)?;
                        progress.store(offset.saturating_add(rows as u64), Ordering::Relaxed);
                        if rows < page_size as usize {
                            break;
                        }
                        offset = offset.saturating_add(rows as u64);
                    }
                    if cancel.is_cancelled() {
                        anyhow::bail!("Export cancelled");
                    }
                    workbook.finish()
                })
                .await;
            match result {
                Ok(Ok(path)) => {
                    *notice.lock().unwrap() = format!("Exported Excel table to {}", path.display())
                }
                Ok(Err(error)) | Err(error) => {
                    *notice.lock().unwrap() = if was_cancelled.is_cancelled() {
                        export_cancelled_notice("Excel export", &error)
                    } else {
                        format!("Excel table export failed: {error:#}")
                    }
                }
            }
            let _ = this.update(cx, |state, cx| {
                state.export_cancel = None;
                cx.notify();
            });
        })
        .detach();
    }
    fn restore_sql_file(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        let Some(active) = self.active.clone() else {
            *self.notice.lock().unwrap() = "Connect to a database before restoring SQL".into();
            return;
        };
        if active.config.read_only {
            *self.notice.lock().unwrap() = "Restore is disabled for a read-only connection".into();
            return;
        }
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock().unwrap() = "Wait for the current operation to finish".into();
            return;
        }
        if active.config.safe_mode {
            let runtime = self.runtime.clone();
            let kind = active.config.kind.clone();
            let path_to_scan = path.clone();
            let notice = self.notice.clone();
            self.is_importing = true;
            *notice.lock().unwrap() = format!("Checking {} for risky SQL…", path.display());
            cx.spawn(async move |this, cx| {
                let result = runtime
                    .run_blocking(move || {
                        crate::restore::file_contains_unsafe_statement(&path_to_scan, &kind)
                    })
                    .await;
                let _ = this.update(cx, |state, cx| {
                    state.is_importing = false;
                    match result {
                        Ok(true) => {
                            state.danger_pending = true;
                            state.pending_restore_path = Some(path.clone());
                            state.pending_sql = None;
                            *notice.lock().unwrap() = format!(
                                "{} contains potentially destructive SQL. Review the dump, then confirm the restore.",
                                path.display()
                            );
                        }
                        Ok(false) => state.start_restore_sql_file(path, false, cx),
                        Err(error) => {
                            *notice.lock().unwrap() =
                                format!("Could not inspect SQL restore file: {error:#}");
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        self.start_restore_sql_file(path, true, cx);
    }

    fn start_restore_sql_file(
        &mut self,
        path: std::path::PathBuf,
        allow_unsafe: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.active.clone() else {
            *self.notice.lock().unwrap() = "Connect to a database before restoring SQL".into();
            return;
        };
        if active.config.read_only {
            *self.notice.lock().unwrap() = "Restore is disabled for a read-only connection".into();
            return;
        }
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock().unwrap() = "Wait for the current operation to finish".into();
            return;
        }
        let driver = active.driver.clone();
        let kind = active.config.kind.clone();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let (progress_sender, mut progress_receiver) = tokio::sync::watch::channel(0_u64);
        let cancel = tokio_util::sync::CancellationToken::new();
        self.restore_cancel = Some(cancel.clone());
        let task = runtime.spawn(crate::restore::restore_sql_file(
            path.clone(),
            driver,
            kind,
            progress_sender,
            cancel,
            allow_unsafe,
        ));
        self.danger_pending = false;
        self.pending_restore_path = None;
        self.pending_sql = None;
        self.is_importing = true;
        *notice.lock().unwrap() = format!("Restoring {} · 0 statements", path.display());
        cx.spawn(async move |this, cx| {
            tokio::pin!(task);
            loop {
                tokio::select! {
                    result = &mut task => {
                        let final_count = *progress_receiver.borrow();
                        match result {
                            Ok(Ok(count)) => *notice.lock().unwrap() = format!("Restored {count} SQL statements from {}", path.display()),
                            Ok(Err(error)) => *notice.lock().unwrap() = format!("SQL restore stopped after {final_count} statements: {error:#}"),
                            Err(error) => *notice.lock().unwrap() = format!("SQL restore task failed: {error}"),
                        }
                        let _ = this.update(cx, |state, cx| {
                            state.is_importing = false;
                            state.restore_cancel = None;
                            cx.notify();
                        });
                        break;
                    }
                    changed = progress_receiver.changed() => {
                        if changed.is_ok() {
                            let count = *progress_receiver.borrow();
                            let _ = this.update(cx, |_, cx| {
                                *notice.lock().unwrap() = format!("Restoring {} · {count} statements", path.display());
                                cx.notify();
                            });
                        }
                    }
                }
            }
        }).detach();
    }
    fn export_database_dump(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.active.clone() else {
            *self.notice.lock().unwrap() = "Connect to a database before exporting it".into();
            return;
        };
        if matches!(
            active.config.kind.clone(),
            DatabaseKind::MongoDb | DatabaseKind::Redis
        ) {
            *self.notice.lock().unwrap() =
                "SQL database dumps are not supported for MongoDB or Redis".into();
            return;
        }
        let Some(cancel) = self.begin_export() else {
            return;
        };
        let was_cancelled = cancel.clone();
        let kind = active.config.kind.clone();
        let database = match kind {
            DatabaseKind::Sqlite => "main".to_string(),
            DatabaseKind::Postgres => active.config.schema.clone().unwrap_or_default(),
            DatabaseKind::Mysql => active.config.database.clone().unwrap_or_default(),
            DatabaseKind::Clickhouse => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "default".into()),
            DatabaseKind::Redis => active.config.database.clone().unwrap_or_else(|| "0".into()),
            DatabaseKind::SqlServer => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "master".into()),
            DatabaseKind::MongoDb => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "test".into()),
        };
        let driver = active.driver.clone();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let mode = self.sql_dump_mode;
        *notice.lock().unwrap() = "Exporting database SQL dump…".into();
        self.watch_export_progress(cx, "Exporting database SQL dump".into());
        let progress = self.export_progress.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    export::dump_database_sql(
                        driver.as_ref(),
                        kind,
                        &database,
                        mode,
                        cancel,
                        progress,
                    )
                    .await
                })
                .await;
            match result {
                Ok(Ok((path, tables, rows))) => {
                    *notice.lock().unwrap() = format!(
                        "Exported {tables} tables/views and {rows} rows to {}",
                        path.display()
                    );
                }
                Ok(Err(error)) | Err(error) => {
                    *notice.lock().unwrap() = if was_cancelled.is_cancelled() {
                        export_cancelled_notice("Database export", &error)
                    } else {
                        format!("Database SQL dump failed: {error:#}")
                    }
                }
            }
            let _ = this.update(cx, |state, cx| {
                state.export_cancel = None;
                cx.notify();
            });
        })
        .detach();
    }
    fn load_import_preview(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        let (Some(active), Some(table)) = (
            self.active.clone(),
            self.selected_table.lock().unwrap().clone(),
        ) else {
            *self.notice.lock().unwrap() = "Select a destination table before importing".into();
            return;
        };
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock().unwrap() = "Wait for the current operation to finish".into();
            return;
        }
        let kind = active.config.kind.clone();
        let database = match kind.clone() {
            DatabaseKind::Sqlite => "main".to_string(),
            DatabaseKind::Postgres => active.config.schema.clone().unwrap_or_default(),
            DatabaseKind::Mysql => active.config.database.clone().unwrap_or_default(),
            DatabaseKind::Clickhouse => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "default".into()),
            DatabaseKind::Redis => active.config.database.clone().unwrap_or_else(|| "0".into()),
            DatabaseKind::SqlServer => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "master".into()),
            DatabaseKind::MongoDb => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "test".into()),
        };
        let driver = active.driver.clone();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let encoding = self.import_encoding;
        let path_for_preview = path.clone();
        let table_for_query = table.clone();
        self.is_importing = true;
        self.import_error_log = None;
        *notice.lock().unwrap() = format!("Reading {}…", path.display());
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    let data =
                        tokio::task::spawn_blocking(move || import::read_file(&path, encoding))
                            .await??;
                    let schema = driver.describe_table(&database, &table_for_query).await?;
                    let mapping = import::default_mapping(&kind, &data.columns, &schema);
                    Ok::<_, anyhow::Error>((schema, data, mapping))
                })
                .await;
            let _ = this.update(cx, |state, cx| {
                state.is_importing = false;
                match result {
                    Ok(Ok((schema, source_data, mapping))) => {
                        state.completion_provider.cache_schema(
                            &schema.name,
                            &schema
                                .columns
                                .iter()
                                .map(|column| column.name.clone())
                                .collect::<Vec<_>>(),
                        );
                        let rows = source_data.rows.len();
                        state.import_preview = Some(ImportPreview {
                            path: path_for_preview,
                            table,
                            schema,
                            source_data,
                            mapping,
                        });
                        *state.notice.lock().unwrap() = format!(
                            "Import preview ready · {rows} rows. Review each column mapping."
                        );
                    }
                    Ok(Err(error)) | Err(error) => {
                        *state.notice.lock().unwrap() = format!("Import preview failed: {error}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn create_import_table(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        let Some(active) = self.active.clone() else {
            *self.notice.lock().unwrap() = "Connect to a database before importing".into();
            return;
        };
        if active.config.read_only {
            *self.notice.lock().unwrap() = "Import is disabled for a read-only connection".into();
            return;
        }
        if !active.driver.supports_transactions() {
            *self.notice.lock().unwrap() = "This connection cannot provide atomic file import; ClickHouse bulk import is not enabled".into();
            return;
        }
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock().unwrap() = "Wait for the current operation to finish".into();
            return;
        }
        let stem = path
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("import");
        let mut table = stem
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() || character == '_' {
                    character
                } else {
                    '_'
                }
            })
            .collect::<String>();
        if table.is_empty()
            || table
                .chars()
                .next()
                .is_some_and(|character| character.is_ascii_digit())
        {
            table.insert_str(0, "import_");
        }
        let encoding = self.import_encoding;
        let kind = active.config.kind.clone();
        let driver = active.driver.clone();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let path_for_preview = path.clone();
        let table_for_db = table.clone();
        self.is_importing = true;
        self.import_error_log = None;
        *notice.lock().unwrap() = format!(
            "Inferring schema from the first 100 rows of {}…",
            path.display()
        );
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    let path_to_read = path.clone();
                    let data = tokio::task::spawn_blocking(move || {
                        import::read_file(&path_to_read, encoding)
                    })
                    .await??;
                    let ddl = import::infer_create_table_sql(&kind, &table_for_db, &data)?;
                    driver.execute_sql(&ddl).await?;
                    Ok::<_, anyhow::Error>(())
                })
                .await;
            let _ = this.update(cx, |state, cx| {
                state.is_importing = false;
                match result {
                    Ok(Ok(())) => {
                        *state.selected_table.lock().unwrap() = Some(table);
                        state.load_import_preview(path_for_preview, cx);
                    }
                    Ok(Err(error)) | Err(error) => {
                        *state.notice.lock().unwrap() =
                            format!("Could not create import table: {error}")
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn commit_import(&mut self, cx: &mut Context<Self>) {
        let Some(preview) = self.import_preview.clone() else {
            *self.notice.lock().unwrap() = "Choose a CSV or JSON file first".into();
            return;
        };
        let Some(active) = self.active.clone() else {
            *self.notice.lock().unwrap() = "Connect to a database before importing".into();
            return;
        };
        if active.config.read_only {
            *self.notice.lock().unwrap() = "Import is disabled for a read-only connection".into();
            return;
        }
        if !active.driver.supports_transactions() {
            *self.notice.lock().unwrap() = "This connection cannot provide atomic file import; ClickHouse bulk import is not enabled".into();
            return;
        }
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock().unwrap() = "Wait for the current operation to finish".into();
            return;
        }
        let strategy = self.import_conflict;
        let kind = active.config.kind.clone();
        let schema = preview.schema.clone();
        let table = preview.table.clone();
        let source_data = preview.source_data.clone();
        let source_data_for_log = source_data.clone();
        let mapping = preview.mapping.clone();
        let driver = active.driver.clone();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let connection_name = active.config.name.clone();
        let history_database = history_database_name(&active.config);
        let history = self.state.clone();
        let started = std::time::Instant::now();
        self.is_importing = true;
        self.import_error_log = None;
        *notice.lock().unwrap() =
            format!("Importing {} rows into {}…", source_data.rows.len(), table);
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    driver
                        .ensure_atomic_import_target(&table)
                        .await
                        .context("IMPORT_PREFLIGHT_FAILED")?;
                    let data = import::apply_mapping(&source_data, &mapping)
                        .context("IMPORT_VALIDATION_FAILED")?;
                    let statements = import::build_insert_statements(
                        &kind,
                        &table,
                        &data.columns,
                        &data.rows,
                        &schema,
                        strategy,
                    )
                    .context("IMPORT_VALIDATION_FAILED")?;
                    driver.execute_transaction(&statements).await
                })
                .await;
            let elapsed = started.elapsed().as_millis() as u64;
            match result {
                Ok(Ok(affected)) => {
                    let _ = history
                        .record_query_with_database_async(
                            &runtime,
                            &connection_name,
                            &history_database,
                            "IMPORT FILE",
                            elapsed,
                            affected,
                            "success",
                        )
                        .await;
                    *notice.lock().unwrap() =
                        format!("Imported {affected} rows into {}", preview.table);
                    let _ = this.update(cx, |state, cx| {
                        state.is_importing = false;
                        state.import_preview = None;
                        state.apply_filter(cx);
                    });
                }
                Ok(Err(error)) | Err(error) => {
                    let error_detail = format!("{error:#}");
                    let rollback_failed = error
                        .chain()
                        .any(|cause| cause.to_string().contains("transaction rollback also failed"));
                    let commit_uncertain = error
                        .chain()
                        .any(|cause| cause.to_string().contains("transaction commit failed"));
                    let preflight_failed = error
                        .chain()
                        .any(|cause| {
                            let message = cause.to_string();
                            message.contains("IMPORT_PREFLIGHT_FAILED")
                                || message.contains("IMPORT_VALIDATION_FAILED")
                        });
                    let _ = history
                        .record_query_detail_with_database_async(
                            &runtime,
                            &connection_name,
                            &history_database,
                            "IMPORT FILE",
                            elapsed,
                            0,
                            "error",
                            Some(&error_detail),
                        )
                        .await;
                    let row_index = import::error_row_index(&error_detail, source_data_for_log.rows.len());
                    let error_log = import::error_log_csv(
                        &source_data_for_log,
                        &error_detail,
                        row_index,
                    )
                    .ok();
                    *notice.lock().unwrap() = if preflight_failed {
                        format!("Import did not start: {error_detail}")
                    } else if rollback_failed || commit_uncertain {
                        format!(
                            "Import failed; transaction outcome could not be confirmed: {error_detail}"
                        )
                    } else {
                        format!("Import failed before completion: {error_detail}")
                    };
                    let _ = this.update(cx, |state, cx| {
                        state.is_importing = false;
                        state.import_error_log = error_log;
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn load_structure(&mut self, cx: &mut Context<Self>) {
        let (Some(active), Some(table)) = (
            self.active.clone(),
            self.selected_table.lock().unwrap().clone(),
        ) else {
            *self.notice.lock().unwrap() = "Select a table to inspect its structure".into();
            return;
        };
        self.structure_tab = 0;
        *self.schema_diffs.lock().unwrap() = None;
        let schema = self.schema.clone();
        let completion_provider = self.completion_provider.clone();
        let notice = self.notice.clone();
        let database = match active.config.kind {
            DatabaseKind::Sqlite => "main".to_string(),
            DatabaseKind::Postgres => active.config.schema.clone().unwrap_or_default(),
            DatabaseKind::Mysql => active.config.database.clone().unwrap_or_default(),
            DatabaseKind::Clickhouse => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "default".into()),
            DatabaseKind::Redis => active.config.database.clone().unwrap_or_else(|| "0".into()),
            DatabaseKind::SqlServer => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "master".into()),
            DatabaseKind::MongoDb => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "test".into()),
        };
        let driver = active.driver.clone();
        let runtime = self.runtime.clone();
        let request_revision = self
            .structure_request_revision
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let latest_revision = self.structure_request_revision.clone();
        let table_label = table.clone();
        cx.spawn(async move |this, cx| {
            match runtime
                .run(async move { driver.describe_table(&database, &table).await })
                .await
            {
                Ok(Ok(value)) => {
                    if latest_revision.load(Ordering::Relaxed) != request_revision {
                        return;
                    }
                    completion_provider.cache_schema(
                        &value.name,
                        &value
                            .columns
                            .iter()
                            .map(|column| column.name.clone())
                            .collect::<Vec<_>>(),
                    );
                    *schema.lock().unwrap() = Some(value);
                    *notice.lock().unwrap() = format!("Loaded structure for {table_label}")
                }
                Ok(Err(e)) | Err(e) => {
                    if latest_revision.load(Ordering::Relaxed) != request_revision {
                        return;
                    }
                    *notice.lock().unwrap() = format!("Structure query failed: {e}")
                }
            };
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }
    fn compare_table_across_schemas(&mut self, cx: &mut Context<Self>) {
        let (Some(active), Some(table)) = (
            self.active.clone(),
            self.selected_table.lock().unwrap().clone(),
        ) else {
            *self.notice.lock().unwrap() = "Select a table before comparing schemas".into();
            cx.notify();
            return;
        };
        if self.selected_table_is_view {
            *self.notice.lock().unwrap() =
                "Schema comparison is available for tables, not views".into();
            cx.notify();
            return;
        }
        if !matches!(
            active.config.kind,
            DatabaseKind::Postgres | DatabaseKind::Mysql
        ) {
            *self.notice.lock().unwrap() =
                "Schema comparison requires PostgreSQL schemas or MySQL databases".into();
            cx.notify();
            return;
        }
        let kind = active.config.kind.clone();
        let source_schema = match &kind {
            DatabaseKind::Postgres => self
                .active_schema
                .clone()
                .or_else(|| active.config.schema.clone())
                .unwrap_or_default(),
            DatabaseKind::Mysql => active.config.database.clone().unwrap_or_default(),
            DatabaseKind::Clickhouse => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "default".into()),
            DatabaseKind::Redis | DatabaseKind::SqlServer | DatabaseKind::MongoDb => unreachable!(),
            DatabaseKind::Sqlite => unreachable!(),
        };
        let targets = match &kind {
            DatabaseKind::Postgres => self.schemas.iter(),
            DatabaseKind::Mysql => self.databases.iter(),
            DatabaseKind::Clickhouse => unreachable!(),
            DatabaseKind::Redis | DatabaseKind::SqlServer | DatabaseKind::MongoDb => unreachable!(),
            DatabaseKind::Sqlite => unreachable!(),
        }
        .filter(|schema| schema.as_str() != source_schema)
        .cloned()
        .collect::<Vec<_>>();
        if targets.is_empty() {
            *self.notice.lock().unwrap() =
                "The active connection has no other schema or database to compare".into();
            cx.notify();
            return;
        }
        let revision = self
            .schema_diff_revision
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let latest_revision = self.schema_diff_revision.clone();
        let diff_result = self.schema_diffs.clone();
        let notice = self.notice.clone();
        *diff_result.lock().unwrap() = None;
        let driver = active.driver.clone();
        let runtime = self.runtime.clone();
        let queried_table = table.clone();
        let kind_for_diff = kind.clone();
        let scope_label = if kind == DatabaseKind::Mysql {
            "databases"
        } else {
            "schemas"
        };
        let completion_scope = scope_label.to_owned();
        cx.spawn(async move |this, cx| {
            let completion_table = queried_table.clone();
            let result = runtime
                .run(async move {
                    let source = driver
                        .describe_table(&source_schema, &queried_table)
                        .await?;
                    let mut diffs = Vec::with_capacity(targets.len());
                    for target_schema in targets {
                        let target_tables = driver.list_tables(&target_schema).await?;
                        let target = if target_tables.iter().any(|name| name == &queried_table) {
                            Some(
                                driver
                                    .describe_table(&target_schema, &queried_table)
                                    .await?,
                            )
                        } else {
                            None
                        };
                        diffs.push(crate::db::schema_diff::compare_table_schemas(
                            &kind_for_diff,
                            &source_schema,
                            &target_schema,
                            &source,
                            target.as_ref(),
                        ));
                    }
                    anyhow::Ok(diffs)
                })
                .await;
            if latest_revision.load(Ordering::Relaxed) != revision {
                return;
            }
            match result {
                Ok(Ok(diffs)) => {
                    let count = diffs.len();
                    *diff_result.lock().unwrap() = Some(diffs);
                    *notice.lock().unwrap() =
                        format!("Compared {completion_table} across {count} {completion_scope}");
                }
                Ok(Err(error)) | Err(error) => {
                    *diff_result.lock().unwrap() = None;
                    *notice.lock().unwrap() = format!("Schema comparison failed: {error}");
                }
            }
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        *self.notice.lock().unwrap() = format!("Comparing {table} across {scope_label}…");
        cx.notify();
    }
    fn generate_er_diagram(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.active.clone() else {
            *self.notice.lock().unwrap() =
                "Connect to a database before generating its ER diagram".into();
            cx.notify();
            return;
        };
        let database = self
            .active_schema
            .clone()
            .or_else(|| active.config.schema.clone())
            .or_else(|| active.config.database.clone())
            .unwrap_or_else(|| "main".into());
        let revision = self
            .er_diagram_revision
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let latest_revision = self.er_diagram_revision.clone();
        let diagram_state = self.er_diagram.clone();
        let notice = self.notice.clone();
        let driver = active.driver.clone();
        let runtime = self.runtime.clone();
        *diagram_state.lock().unwrap() = None;
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    let names = driver.list_tables(&database).await?;
                    let mut schemas = Vec::with_capacity(names.len());
                    for name in names {
                        if let Ok(schema) = driver.describe_table(&database, &name).await {
                            schemas.push(schema);
                        }
                    }
                    anyhow::Ok(crate::db::erd::from_table_schemas(schemas, &database))
                })
                .await;
            if latest_revision.load(Ordering::Relaxed) != revision {
                return;
            }
            match result {
                Ok(Ok(diagram)) => {
                    let table_count = diagram.tables.len();
                    let relation_count = diagram.relationships.len();
                    *diagram_state.lock().unwrap() = Some(diagram);
                    *notice.lock().unwrap() = format!(
                        "ER diagram loaded: {table_count} tables, {relation_count} relationships"
                    );
                }
                Ok(Err(error)) | Err(error) => {
                    *diagram_state.lock().unwrap() = None;
                    *notice.lock().unwrap() = format!("ER diagram generation failed: {error}");
                }
            }
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        *self.notice.lock().unwrap() = "Reading table structures for the ER diagram…".into();
        cx.notify();
    }
    fn open_ddl_designer(&mut self, new_table: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.ddl_new_table = new_table;
        self.ddl_draft_open = true;
        self.ddl_columns.clear();
        self.ddl_column_changes.clear();
        self.ddl_drop_columns.clear();
        self.ddl_indexes.clear();
        self.ddl_drop_indexes.clear();
        if let Some(table_input) = &self.ddl_table_input {
            let table = if new_table {
                String::new()
            } else {
                self.selected_table
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_default()
            };
            table_input.update(cx, |input, cx| input.set_value(table, window, cx));
        }
        if let Some(column_input) = &self.ddl_column_input {
            column_input.update(cx, |input, cx| input.set_value(String::new(), window, cx));
        }
        if let Some(index_input) = &self.ddl_index_input {
            index_input.update(cx, |input, cx| input.set_value(String::new(), window, cx));
        }
        cx.notify();
        if !new_table {
            self.load_structure(cx);
        }
    }
    fn add_ddl_column(&mut self, cx: &mut Context<Self>) {
        let Some(input) = &self.ddl_column_input else {
            return;
        };
        let specification = input.read(cx).value().trim().to_owned();
        let Some((name, definition)) = parse_ddl_column_definition(&specification) else {
            *self.notice.lock().unwrap() =
                "Use: name TYPE [NOT NULL] [DEFAULT literal] [PRIMARY KEY] [UNIQUE]".into();
            cx.notify();
            return;
        };
        self.ddl_columns.push(format!("{name} {definition}"));
        *self.notice.lock().unwrap() = format!("Added column draft: {name}");
        cx.notify();
    }
    fn add_ddl_column_change(&mut self, cx: &mut Context<Self>) {
        let Some(input) = &self.ddl_column_input else {
            return;
        };
        let specification = input.read(cx).value().trim().to_owned();
        let parts = specification.split_whitespace().collect::<Vec<_>>();
        let valid_identifier = |value: &str| {
            !value.is_empty()
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        };
        if let Some(rest) = specification.strip_prefix("DEFAULT ") {
            if let Some(split) = rest.find(char::is_whitespace) {
                let name = &rest[..split];
                let value = rest[split..].trim();
                if valid_identifier(name) && valid_ddl_default_literal(value) {
                    if self.ddl_new_table {
                        *self.notice.lock().unwrap() =
                            "Column changes apply to existing tables only".into();
                    } else if self
                        .active
                        .as_ref()
                        .is_some_and(|active| active.config.kind == DatabaseKind::Sqlite)
                    {
                        *self.notice.lock().unwrap() =
                            "SQLite column default changes require rebuilding the table".into();
                    } else {
                        self.ddl_column_changes.push(DdlColumnChange::Default {
                            name: name.to_owned(),
                            value: Some(value.to_owned()),
                        });
                        cx.notify();
                        return;
                    }
                    cx.notify();
                    return;
                }
            }
        }
        match parts.as_slice() {
            ["RENAME", old_name, "TO", new_name]
                if valid_identifier(old_name) && valid_identifier(new_name) =>
            {
                if self.ddl_new_table {
                    *self.notice.lock().unwrap() =
                        "Column changes apply to existing tables only".into();
                    cx.notify();
                    return;
                }
                self.ddl_column_changes.push(DdlColumnChange::Rename {
                    old_name: (*old_name).to_owned(),
                    new_name: (*new_name).to_owned(),
                });
            }
            ["TYPE", name, data_type, rest @ ..]
                if valid_identifier(name)
                    && rest.iter().all(|part| {
                        part.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric()
                                || matches!(byte, b'_' | b'(' | b')' | b',')
                        })
                    }) =>
            {
                if self.ddl_new_table {
                    *self.notice.lock().unwrap() =
                        "Column changes apply to existing tables only".into();
                    cx.notify();
                    return;
                }
                let kind = self.active.as_ref().map(|active| &active.config.kind);
                if matches!(kind, Some(DatabaseKind::Sqlite)) {
                    *self.notice.lock().unwrap() = "SQLite column type changes require rebuilding the table; this designer does not generate a lossy migration".into();
                    cx.notify();
                    return;
                }
                if matches!(kind, Some(DatabaseKind::Mysql)) {
                    let table = self
                        .ddl_table_input
                        .as_ref()
                        .map(|input| input.read(cx).value().trim().to_owned())
                        .unwrap_or_default();
                    let schema_guard = self.schema.lock().unwrap();
                    let Some(column) = schema_guard
                        .as_ref()
                        .filter(|schema| schema.name == table)
                        .and_then(|schema| {
                            schema.columns.iter().find(|column| column.name == *name)
                        })
                    else {
                        *self.notice.lock().unwrap() =
                            "Load this table's structure before changing a MySQL column type"
                                .into();
                        cx.notify();
                        return;
                    };
                    if column.extra.to_ascii_lowercase().contains("generated") {
                        *self.notice.lock().unwrap() =
                            "Generated MySQL columns cannot be modified safely by this designer"
                                .into();
                        cx.notify();
                        return;
                    }
                }
                let data_type = std::iter::once(*data_type)
                    .chain(rest.iter().copied())
                    .collect::<Vec<_>>()
                    .join(" ");
                self.ddl_column_changes.push(DdlColumnChange::Type {
                    name: (*name).to_owned(),
                    data_type,
                });
            }
            ["NULLABLE", name, value]
                if valid_identifier(name)
                    && (value.eq_ignore_ascii_case("yes") || value.eq_ignore_ascii_case("no")) =>
            {
                if self.ddl_new_table {
                    *self.notice.lock().unwrap() =
                        "Column changes apply to existing tables only".into();
                    cx.notify();
                    return;
                }
                if self
                    .active
                    .as_ref()
                    .is_some_and(|active| active.config.kind == DatabaseKind::Sqlite)
                {
                    *self.notice.lock().unwrap() =
                        "SQLite column nullability changes require rebuilding the table".into();
                    cx.notify();
                    return;
                }
                self.ddl_column_changes.push(DdlColumnChange::Nullable {
                    name: (*name).to_owned(),
                    nullable: value.eq_ignore_ascii_case("yes"),
                });
            }
            ["DROP", "DEFAULT", name] if valid_identifier(name) => {
                if self.ddl_new_table {
                    *self.notice.lock().unwrap() =
                        "Column changes apply to existing tables only".into();
                    cx.notify();
                    return;
                }
                if self
                    .active
                    .as_ref()
                    .is_some_and(|active| active.config.kind == DatabaseKind::Sqlite)
                {
                    *self.notice.lock().unwrap() =
                        "SQLite column default changes require rebuilding the table".into();
                    cx.notify();
                    return;
                }
                self.ddl_column_changes.push(DdlColumnChange::Default {
                    name: (*name).to_owned(),
                    value: None,
                });
            }
            _ => {
                *self.notice.lock().unwrap() =
                    "Use RENAME old TO new, TYPE column TYPE, NULLABLE column yes|no, DEFAULT column literal, or DROP DEFAULT column".into();
                cx.notify();
                return;
            }
        }
        cx.notify();
    }
    fn mysql_column_ddl(
        &self,
        table: &str,
        name: &str,
        data_type: Option<&str>,
        nullable: Option<bool>,
        default: Option<Option<&str>>,
    ) -> Option<String> {
        let schema = self
            .schema
            .lock()
            .unwrap()
            .clone()
            .filter(|schema| schema.name == table)?;
        let column = schema.columns.iter().find(|column| column.name == name)?;
        if column.extra.to_ascii_lowercase().contains("generated") {
            return None;
        }
        let quote = |identifier: &str| format!("`{}`", identifier.replace('`', "``"));
        let data_type = data_type.unwrap_or(&column.data_type);
        let nullable = nullable.unwrap_or(column.nullable);
        let default = default
            .map(|value| value.map(str::to_owned))
            .unwrap_or_else(|| column.default_value.clone());
        let nullability = if nullable { " NULL" } else { " NOT NULL" };
        let default = default
            .map(|value| format!(" DEFAULT {value}"))
            .unwrap_or_default();
        let auto_increment = if column.extra.to_ascii_lowercase().contains("auto_increment") {
            " AUTO_INCREMENT"
        } else {
            ""
        };
        let on_update = column
            .extra
            .to_ascii_lowercase()
            .find("on update ")
            .map(|position| format!(" {}", &column.extra[position..]))
            .unwrap_or_default();
        let comment = column
            .comment
            .as_ref()
            .filter(|value| !value.is_empty())
            .map(|value| format!(" COMMENT '{}'", value.replace('\'', "''")))
            .unwrap_or_default();
        Some(format!(
            "ALTER TABLE {} MODIFY COLUMN {} {}{}{}{}{}{};",
            quote(table),
            quote(name),
            data_type,
            nullability,
            default,
            auto_increment,
            on_update,
            comment
        ))
    }

    fn ddl_preview(&self, cx: &Context<Self>) -> Option<String> {
        if self.ddl_columns.is_empty()
            && self.ddl_indexes.is_empty()
            && self.ddl_drop_indexes.is_empty()
            && self.ddl_column_changes.is_empty()
            && (self.ddl_new_table || self.ddl_drop_columns.is_empty())
        {
            return None;
        }
        let table = self
            .ddl_table_input
            .as_ref()?
            .read(cx)
            .value()
            .trim()
            .to_owned();
        if table.is_empty() {
            return None;
        }
        let kind = self
            .active
            .as_ref()
            .map(|active| active.config.kind.clone())?;
        let quote = |identifier: &str| match kind {
            DatabaseKind::Mysql => format!("`{}`", identifier.replace('`', "``")),
            DatabaseKind::SqlServer => format!("[{}]", identifier.replace(']', "]]")),
            _ => format!("\"{}\"", identifier.replace('"', "\"\"")),
        };
        if self.ddl_new_table {
            if self.ddl_columns.is_empty() {
                return None;
            }
            let columns = self
                .ddl_columns
                .iter()
                .map(|column| {
                    let (name, data_type) = column.split_once(' ')?;
                    Some(format!("  {} {}", quote(name), data_type))
                })
                .collect::<Option<Vec<_>>>()?
                .join(",\n");
            let create_table = format!("CREATE TABLE {} (\n{}\n);", quote(&table), columns);
            let indexes = self
                .ddl_indexes
                .iter()
                .map(|(name, columns, unique)| {
                    let columns = columns
                        .iter()
                        .map(|column| quote(column))
                        .collect::<Vec<_>>()
                        .join(", ");
                    Some(format!(
                        "CREATE {}INDEX {} ON {} ({});",
                        if *unique { "UNIQUE " } else { "" },
                        quote(name),
                        quote(&table),
                        columns
                    ))
                })
                .collect::<Option<Vec<_>>>()?;
            Some(
                std::iter::once(create_table)
                    .chain(indexes)
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        } else {
            let additions = self
                .ddl_columns
                .iter()
                .map(|column| {
                    let (name, data_type) = column.split_once(' ')?;
                    let add_column = if kind == DatabaseKind::SqlServer {
                        "ADD"
                    } else {
                        "ADD COLUMN"
                    };
                    Some(format!(
                        "ALTER TABLE {} {} {} {};",
                        quote(&table),
                        add_column,
                        quote(name),
                        data_type
                    ))
                })
                .collect::<Option<Vec<_>>>()?;
            let removals = self
                .ddl_drop_columns
                .iter()
                .map(|column| {
                    Some(format!(
                        "ALTER TABLE {} DROP COLUMN {};",
                        quote(&table),
                        quote(column)
                    ))
                })
                .collect::<Option<Vec<_>>>()?;
            let changes = self
                .ddl_column_changes
                .iter()
                .map(|change| match change {
                    DdlColumnChange::Rename { old_name, new_name } => Some(format!(
                        "ALTER TABLE {} RENAME COLUMN {} TO {};",
                        quote(&table),
                        quote(old_name),
                        quote(new_name)
                    )),
                    DdlColumnChange::Type { name, data_type } => match kind {
                        DatabaseKind::Postgres => Some(format!(
                            "ALTER TABLE {} ALTER COLUMN {} TYPE {};",
                            quote(&table),
                            quote(name),
                            data_type
                        )),
                        DatabaseKind::Mysql => {
                            self.mysql_column_ddl(&table, name, Some(data_type), None, None)
                        }
                        DatabaseKind::SqlServer => {
                            let schema = self.schema.lock().unwrap().clone()?;
                            if schema.name != table {
                                return None;
                            }
                            let column =
                                schema.columns.iter().find(|column| column.name == *name)?;
                            Some(format!(
                                "ALTER TABLE {} ALTER COLUMN {} {} {};",
                                quote(&table),
                                quote(name),
                                data_type,
                                if column.nullable { "NULL" } else { "NOT NULL" }
                            ))
                        }
                        DatabaseKind::Sqlite => None,
                        DatabaseKind::Clickhouse => None,
                        DatabaseKind::Redis | DatabaseKind::MongoDb => None,
                    },
                    DdlColumnChange::Nullable { name, nullable } => match kind {
                        DatabaseKind::Postgres => Some(format!(
                            "ALTER TABLE {} ALTER COLUMN {} {};",
                            quote(&table),
                            quote(name),
                            if *nullable {
                                "DROP NOT NULL"
                            } else {
                                "SET NOT NULL"
                            }
                        )),
                        DatabaseKind::Mysql => {
                            self.mysql_column_ddl(&table, name, None, Some(*nullable), None)
                        }
                        DatabaseKind::SqlServer => {
                            let schema = self.schema.lock().unwrap().clone()?;
                            if schema.name != table {
                                return None;
                            }
                            let column =
                                schema.columns.iter().find(|column| column.name == *name)?;
                            Some(format!(
                                "ALTER TABLE {} ALTER COLUMN {} {} {};",
                                quote(&table),
                                quote(name),
                                column.data_type,
                                if *nullable { "NULL" } else { "NOT NULL" }
                            ))
                        }
                        DatabaseKind::Sqlite => None,
                        DatabaseKind::Clickhouse => None,
                        DatabaseKind::Redis | DatabaseKind::MongoDb => None,
                    },
                    DdlColumnChange::Default { name, value } => match kind {
                        DatabaseKind::Postgres => Some(match value {
                            Some(value) => format!(
                                "ALTER TABLE {} ALTER COLUMN {} SET DEFAULT {};",
                                quote(&table),
                                quote(name),
                                value
                            ),
                            None => format!(
                                "ALTER TABLE {} ALTER COLUMN {} DROP DEFAULT;",
                                quote(&table),
                                quote(name)
                            ),
                        }),
                        DatabaseKind::Mysql => {
                            self.mysql_column_ddl(&table, name, None, None, Some(value.as_deref()))
                        }
                        DatabaseKind::Sqlite => None,
                        DatabaseKind::Clickhouse => None,
                        DatabaseKind::Redis | DatabaseKind::SqlServer | DatabaseKind::MongoDb => {
                            None
                        }
                    },
                })
                .collect::<Option<Vec<_>>>()?;
            let new_indexes = self
                .ddl_indexes
                .iter()
                .map(|(name, columns, unique)| {
                    let columns = columns
                        .iter()
                        .map(|column| quote(column))
                        .collect::<Vec<_>>()
                        .join(", ");
                    Some(format!(
                        "CREATE {}INDEX {} ON {} ({});",
                        if *unique { "UNIQUE " } else { "" },
                        quote(name),
                        quote(&table),
                        columns
                    ))
                })
                .collect::<Option<Vec<_>>>()?;
            let kind = self.active.as_ref()?.config.kind.clone();
            let dropped_indexes = self
                .ddl_drop_indexes
                .iter()
                .map(|name| {
                    Some(match kind {
                        DatabaseKind::Mysql | DatabaseKind::SqlServer => {
                            format!("DROP INDEX {} ON {};", quote(name), quote(&table))
                        }
                        _ => format!("DROP INDEX {};", quote(name)),
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            Some(
                additions
                    .into_iter()
                    .chain(removals)
                    .chain(changes)
                    .chain(new_indexes)
                    .chain(dropped_indexes)
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        }
    }
    fn add_ddl_index(&mut self, cx: &mut Context<Self>) {
        let Some(input) = &self.ddl_index_input else {
            return;
        };
        let mut specification = input.read(cx).value().trim().to_owned();
        let unique = specification.to_ascii_uppercase().starts_with("UNIQUE ");
        if unique {
            specification.drain(..7);
        }
        let Some((name, columns)) = specification.split_once('(') else {
            *self.notice.lock().unwrap() =
                "Enter index as: name (column1, column2); prefix UNIQUE for a unique index".into();
            cx.notify();
            return;
        };
        let name = name.trim();
        let columns = columns
            .strip_suffix(')')
            .unwrap_or(columns)
            .split(',')
            .map(str::trim)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let valid_identifier = |value: &str| {
            !value.is_empty()
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        };
        if !valid_identifier(name)
            || columns.is_empty()
            || columns.iter().any(|column| !valid_identifier(column))
        {
            *self.notice.lock().unwrap() =
                "Index names and columns must be simple identifiers".into();
            cx.notify();
            return;
        }
        self.ddl_indexes.push((name.to_owned(), columns, unique));
        cx.notify();
    }
    fn apply_ddl_draft(&mut self, cx: &mut Context<Self>) {
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock().unwrap() = "Wait for the current operation to finish".into();
            cx.notify();
            return;
        }
        let Some(sql) = self.ddl_preview(cx) else {
            *self.notice.lock().unwrap() =
                "Add a table name and at least one valid column first".into();
            cx.notify();
            return;
        };
        self.ddl_draft_open = false;
        self.ddl_pending_sql = Some(sql.clone());
        self.run_query(cx, false, Some(sql));
    }
    fn add_visual_condition(&mut self, cx: &mut Context<Self>) {
        if self.is_running
            || self.is_importing
            || self.export_cancel.is_some()
            || self.has_grid_drafts()
        {
            *self.notice.lock().unwrap() =
                "Finish the current operation and commit or discard grid changes before filtering"
                    .into();
            cx.notify();
            return;
        }
        let columns = self
            .results
            .lock()
            .unwrap()
            .get(self.selected_result)
            .map(|result| {
                result
                    .columns
                    .iter()
                    .map(|column| column.name.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let Some(column) = self
            .condition_column
            .clone()
            .filter(|value| columns.contains(value))
            .or_else(|| columns.first().cloned())
        else {
            return;
        };
        let operators = [
            "=",
            "!=",
            ">",
            "<",
            ">=",
            "<=",
            "LIKE",
            "IN",
            "IS NULL",
            "IS NOT NULL",
        ];
        let operator = operators[self.condition_operator % operators.len()];
        let kind = self
            .active
            .as_ref()
            .map(|active| active.config.kind.clone())
            .unwrap_or(DatabaseKind::Sqlite);
        let identifier = quote_filter_identifier(&kind, &column);
        let value = self
            .condition_value_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let escaped = value.replace('\'', "''");
        let condition = match operator {
            "IS NULL" | "IS NOT NULL" => format!("{identifier} {operator}"),
            "IN" => {
                let values = value
                    .split(',')
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(|value| format!("'{}'", value.replace('\'', "''")))
                    .collect::<Vec<_>>();
                if values.is_empty() {
                    return;
                }
                format!("{identifier} IN ({})", values.join(", "))
            }
            _ if value.is_empty() => return,
            "LIKE" => format!("{identifier} LIKE '%{escaped}%'"),
            _ => format!("{identifier} {operator} '{escaped}'"),
        };
        self.visual_conditions.push(condition);
        self.page_offset = 0;
        self.grid_total_rows = None;
        self.apply_filter(cx);
    }

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock().unwrap() =
                "Wait for the current database operation to finish before filtering".into();
            cx.notify();
            return;
        }
        if self.has_grid_drafts() {
            *self.notice.lock().unwrap() =
                "Commit or discard staged row changes before changing the grid query".into();
            cx.notify();
            return;
        }
        let (Some(active), Some(table), Some(filter)) = (
            self.active.clone(),
            self.selected_table.lock().unwrap().clone(),
            self.filter_input
                .as_ref()
                .map(|i| i.read(cx).value().to_string()),
        ) else {
            *self.notice.lock().unwrap() = "Select a table before applying a filter".into();
            return;
        };
        let Some(raw_filter) = strip_where_keyword(&filter) else {
            *self.notice.lock().unwrap() = "Enter a condition after WHERE".into();
            cx.notify();
            return;
        };
        let raw_filter = raw_filter.to_owned();
        let visual_filter = self.visual_conditions.join(" AND ");
        let where_clause = match (raw_filter.is_empty(), visual_filter.is_empty()) {
            (true, true) => String::new(),
            (false, true) => raw_filter,
            (true, false) => visual_filter,
            (false, false) => format!("({raw_filter}) AND ({visual_filter})"),
        };
        if let Err(error) =
            crate::db::sql_splitter::validate_where_fragment(&where_clause, &active.config.kind)
        {
            *self.notice.lock().unwrap() = format!("Invalid WHERE filter: {error}");
            cx.notify();
            return;
        }
        self.grid_query = false;
        self.editing_cell = None;
        *self.selected_grid_row.lock().unwrap() = None;
        *self.selected_grid_anchor.lock().unwrap() = None;
        *self.selected_grid_range.lock().unwrap() = None;
        *self.selected_row.lock().unwrap() = None;
        *self.inspector.lock().unwrap() = None;
        let results = self.results.clone();
        let notice = self.notice.clone();
        let offset = self.page_offset;
        let page_size = self.page_size;
        let estimate_count = self.estimated_count;
        let order_by = self.order_by.clone();
        let connection = active.config.name.clone();
        let kind = active.config.kind.clone();
        let driver = active.driver.clone();
        let database = match kind.clone() {
            DatabaseKind::Sqlite => "main".to_string(),
            DatabaseKind::Postgres => active.config.schema.clone().unwrap_or_default(),
            DatabaseKind::Mysql => active.config.database.clone().unwrap_or_default(),
            DatabaseKind::Clickhouse => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "default".into()),
            DatabaseKind::Redis => active.config.database.clone().unwrap_or_else(|| "0".into()),
            DatabaseKind::SqlServer => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "master".into()),
            DatabaseKind::MongoDb => active
                .config
                .database
                .clone()
                .unwrap_or_else(|| "test".into()),
        };
        let history_database = history_database_name(&active.config);
        let needs_schema = self
            .schema
            .lock()
            .unwrap()
            .as_ref()
            .is_none_or(|schema| schema.name != table);
        let completion_provider = self.completion_provider.clone();
        let state = self.state.clone();
        let runtime = self.runtime.clone();
        let request_revision = self
            .grid_request_revision
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let latest_request_revision = self.grid_request_revision.clone();
        cx.spawn(async move |this, cx| {
            let request = crate::db::PageQueryRequest {
                table: table.clone(),
                schema: None,
                limit: if estimate_count {
                    page_size.saturating_add(1)
                } else {
                    page_size
                },
                offset,
                order_by,
                where_clause: if where_clause.is_empty() {
                    None
                } else {
                    Some(where_clause.clone())
                },
            };
            let page_sql = crate::db::page_query_sql(&kind, &request);
            let count_sql =
                crate::db::count_query_sql(&kind, &table, request.where_clause.as_deref());
            let count_filter = request.where_clause.clone();
            let table_name = table.clone();
            let database_result = runtime
                .run(async move {
                    let schema_future = async {
                        if needs_schema {
                            driver.describe_table(&database, &table_name).await.ok()
                        } else {
                            None
                        }
                    };
                    let page_future = async {
                        let started = std::time::Instant::now();
                        let mut result = driver.query_page(request).await;
                        let mut has_more = false;
                        if estimate_count {
                            if let Ok(result) = &mut result {
                                has_more = result.rows.len() > page_size as usize;
                                if has_more {
                                    result.rows = Arc::new(
                                        result
                                            .rows
                                            .iter()
                                            .take(page_size as usize)
                                            .cloned()
                                            .collect(),
                                    );
                                }
                            }
                        }
                        (result, has_more, started.elapsed().as_millis() as u64)
                    };
                    let ((page, page_has_more, page_elapsed), completion_schema) =
                        tokio::join!(page_future, schema_future);
                    let count_started = std::time::Instant::now();
                    let total = if page.is_ok() {
                        Some(if estimate_count {
                            if count_filter.is_some() {
                                Ok(None)
                            } else {
                                match driver.estimate_rows(&table_name).await {
                                    Ok(Some(count)) => Ok(Some((count, true))),
                                    Ok(None) | Err(_) => Ok(None),
                                }
                            }
                        } else {
                            driver
                                .count_rows(&table_name, count_filter.as_deref())
                                .await
                                .map(|count| Some((count, false)))
                        })
                    } else {
                        None
                    };
                    let count_elapsed = count_started.elapsed().as_millis() as u64;
                    (
                        page,
                        total,
                        completion_schema,
                        page_elapsed,
                        count_elapsed,
                        page_has_more,
                    )
                })
                .await;
            let loaded_schema = database_result
                .as_ref()
                .ok()
                .and_then(|result| result.2.clone());
            if latest_request_revision.load(Ordering::Relaxed) != request_revision {
                return;
            }
            if let Ok((_, _, Some(schema), _, _, _)) = &database_result {
                completion_provider.cache_schema(
                    &schema.name,
                    &schema
                        .columns
                        .iter()
                        .map(|column| column.name.clone())
                        .collect::<Vec<_>>(),
                );
            }
            let mut loaded_grid = false;
            let mut exact_total_rows = None;
            let mut grid_has_more = false;
            match database_result {
                Ok((Ok(result), Some(total), _, page_elapsed, count_elapsed, page_has_more)) => {
                    loaded_grid = true;
                    let count = result.rows.len();
                    let _ = state
                        .record_query_with_database_async(
                            &runtime,
                            &connection,
                            &history_database,
                            &page_sql,
                            page_elapsed,
                            count as u64,
                            "success",
                        )
                        .await;
                    match total {
                        Ok(Some((total, estimated))) => {
                            if !estimated {
                                exact_total_rows = Some(total);
                                grid_has_more = offset.saturating_add(count as u64) < total;
                            } else {
                                grid_has_more = page_has_more;
                            }
                            if !estimated {
                                let _ = state
                                    .record_query_with_database_async(
                                        &runtime,
                                        &connection,
                                        &history_database,
                                        &count_sql,
                                        count_elapsed,
                                        total,
                                        "success",
                                    )
                                    .await;
                            }
                            *notice.lock().unwrap() = format!(
                                "{table} · rows {}–{} of {}{total}",
                                if count == 0 { 0 } else { offset + 1 },
                                offset + count as u64,
                                if estimated { "≈" } else { "" }
                            );
                        }
                        Ok(None) => {
                            *notice.lock().unwrap() = format!(
                                "{table} · rows {}–{} loaded; estimated total unavailable",
                                if count == 0 { 0 } else { offset + 1 },
                                offset + count as u64
                            );
                        }
                        Err(error) => {
                            let _ = state
                                .record_query_detail_with_database_async(
                                    &runtime,
                                    &connection,
                                    &history_database,
                                    &count_sql,
                                    count_elapsed,
                                    0,
                                    "error",
                                    Some(&error.to_string()),
                                )
                                .await;
                            *notice.lock().unwrap() =
                                format!("{table} · {count} rows loaded; count failed: {error}");
                        }
                    }
                    *results.lock().unwrap() = vec![result];
                }
                Ok((Err(e), _, _, page_elapsed, _, _)) => {
                    let _ = state
                        .record_query_detail_with_database_async(
                            &runtime,
                            &connection,
                            &history_database,
                            &page_sql,
                            page_elapsed,
                            0,
                            "error",
                            Some(&e.to_string()),
                        )
                        .await;
                    *notice.lock().unwrap() = format!("Filter query failed: {e}");
                }
                Ok((Ok(result), None, _, page_elapsed, _, page_has_more)) => {
                    *results.lock().unwrap() = vec![result];
                    grid_has_more = page_has_more;
                    let _ = state
                        .record_query_with_database_async(
                            &runtime,
                            &connection,
                            &history_database,
                            &page_sql,
                            page_elapsed,
                            0,
                            "success",
                        )
                        .await;
                    *notice.lock().unwrap() = "Could not count filtered rows".into();
                    loaded_grid = true;
                }
                Err(error) => {
                    *notice.lock().unwrap() = format!("Filter query failed: {error}");
                }
            };
            let _ = this.update(cx, |s, cx| {
                if let Some(schema) = loaded_schema {
                    if s.selected_table.lock().unwrap().as_deref() == Some(schema.name.as_str()) {
                        *s.schema.lock().unwrap() = Some(schema);
                    }
                }
                if let Some(index) = s
                    .query_tabs
                    .iter()
                    .position(|tab| Arc::ptr_eq(&tab.results, &results))
                {
                    s.invalidate_plugin_rows();
                    s.query_tabs[index].selected_result = 0;
                    if let Some(context) = &mut s.query_tabs[index].grid_context {
                        context.session.loaded = loaded_grid;
                        context.session.page_offset = offset;
                        context.session.grid_total_rows = exact_total_rows;
                        context.session.grid_has_more = grid_has_more;
                        context.session.estimated_count = estimate_count;
                    }
                    if index == s.active_tab_index {
                        s.selected_result = 0;
                        s.grid_query = loaded_grid;
                        s.grid_total_rows = exact_total_rows;
                        s.grid_has_more = grid_has_more;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn change_page(&mut self, delta: i8, cx: &mut Context<Self>) {
        if !self.grid_query {
            *self.notice.lock().unwrap() = "Load a table before paging".into();
            cx.notify();
            return;
        }
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock().unwrap() =
                "Wait for the current database operation to finish before paging".into();
            cx.notify();
            return;
        }
        if self.has_grid_drafts() {
            *self.notice.lock().unwrap() =
                "Commit or discard staged row changes before paging".into();
            cx.notify();
            return;
        }
        if delta > 0 && !self.grid_has_more {
            *self.notice.lock().unwrap() = "Already on the last page".into();
            cx.notify();
            return;
        }
        if delta < 0 {
            self.page_offset = self.page_offset.saturating_sub(self.page_size as u64)
        } else {
            self.page_offset = self.page_offset.saturating_add(self.page_size as u64)
        }
        self.apply_filter(cx)
    }
    fn record_grid_undo(&mut self) {
        self.grid_undo_history.push(GridDraftSnapshot {
            edits: self.staged_row_edits.clone(),
            deletions: self.staged_row_deletions.clone(),
            inserts: self.staged_row_inserts.clone(),
        });
        if self.grid_undo_history.len() > 100 {
            self.grid_undo_history.remove(0);
        }
    }
    fn undo_grid_changes(&mut self, cx: &mut Context<Self>) {
        let Some(snapshot) = self.grid_undo_history.pop() else {
            *self.notice.lock().unwrap() = "There are no grid changes to undo".into();
            cx.notify();
            return;
        };
        self.staged_row_edits = snapshot.edits;
        self.staged_row_deletions = snapshot.deletions;
        self.staged_row_inserts = snapshot.inserts;
        self.grid_sql_preview = None;
        self.editing_cell = None;
        *self.selected_grid_row.lock().unwrap() = None;
        *self.selected_row.lock().unwrap() = None;
        *self.notice.lock().unwrap() = "Last staged grid change undone".into();
        cx.notify();
    }
    fn stage_grid_cell_edit(&mut self, cx: &mut Context<Self>) {
        if self.grid_is_read_only() {
            *self.notice.lock().unwrap() = "Editing is disabled for this grid".into();
            cx.notify();
            return;
        }
        let (Some((row_index, column_index)), Some((columns, row))) =
            (self.editing_cell, self.selected_row.lock().unwrap().clone())
        else {
            return;
        };
        let Some(input) = self.grid_edit_input.as_ref() else {
            return;
        };
        let value = input.read(cx).value().to_string();
        let Some(original_value) = row.get(column_index) else {
            return;
        };
        let updated_value = match parse_grid_value(&value, original_value) {
            Ok(value) => value,
            Err(error) => {
                *self.notice.lock().unwrap() = format!("Invalid cell value: {error}");
                cx.notify();
                return;
            }
        };
        if let Some(insert_index) = self
            .staged_row_inserts
            .iter()
            .enumerate()
            .find_map(|(index, _)| (row_index == usize::MAX - index).then_some(index))
        {
            self.record_grid_undo();
            if let Some(insert) = self.staged_row_inserts.get_mut(insert_index) {
                insert.values[column_index] = updated_value;
                insert.explicit_values[column_index] = true;
            }
            self.grid_sql_preview = None;
            self.editing_cell = None;
            *self.notice.lock().unwrap() = "New row draft updated".into();
            cx.notify();
            return;
        }
        self.record_grid_undo();
        let previous = self.staged_row_edits.get(&row_index).cloned();
        let original = previous
            .as_ref()
            .map_or_else(|| row.clone(), |staged| staged.original.clone());
        let mut updated = previous.map_or_else(|| row.clone(), |staged| staged.updated);
        updated[column_index] = updated_value;
        self.staged_row_deletions.remove(&row_index);
        self.staged_row_edits.insert(
            row_index,
            StagedRowEdit {
                columns,
                original,
                updated,
            },
        );
        self.grid_sql_preview = None;
        self.editing_cell = None;
        *self.notice.lock().unwrap() = "Cell change staged".into();
        cx.notify();
    }
    fn restore_grid_cell_original(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((row_index, column_index)) = self.editing_cell else {
            return;
        };
        if self.staged_row_edits.contains_key(&row_index)
            || self
                .staged_row_inserts
                .iter()
                .enumerate()
                .any(|(index, _)| row_index == usize::MAX - index)
        {
            self.record_grid_undo();
        }
        if let Some(insert_index) = self
            .staged_row_inserts
            .iter()
            .enumerate()
            .find_map(|(index, _)| (row_index == usize::MAX - index).then_some(index))
        {
            if let Some(insert) = self.staged_row_inserts.get_mut(insert_index) {
                insert.values[column_index] = DbValue::Null;
                insert.explicit_values[column_index] = false;
            }
            if let Some(input) = &self.grid_edit_input {
                input.update(cx, |state, cx| state.set_value("NULL", window, cx));
            }
        } else if let Some(staged) = self.staged_row_edits.get_mut(&row_index) {
            staged.updated[column_index] = staged.original[column_index].clone();
            let original = staged.original.clone();
            let updated = staged.updated.clone();
            if original == updated {
                self.staged_row_edits.remove(&row_index);
            }
            if let Some(input) = &self.grid_edit_input {
                let value = original[column_index].display();
                input.update(cx, |state, cx| state.set_value(value, window, cx));
            }
        } else if let (Some((_, row)), Some(input)) = (
            self.selected_row.lock().unwrap().clone(),
            self.grid_edit_input.as_ref(),
        ) {
            if let Some(value) = row.get(column_index) {
                let value = value.display();
                input.update(cx, |state, cx| state.set_value(value, window, cx));
            }
        }
        *self.notice.lock().unwrap() = "Cell restored to its original value".into();
        self.grid_sql_preview = None;
        cx.notify();
    }
    fn cancel_grid_cell_edit(&mut self, cx: &mut Context<Self>) {
        self.editing_cell = None;
        cx.notify();
    }
    fn stage_grid_row_delete(&mut self, cx: &mut Context<Self>) {
        if self.grid_is_read_only() {
            *self.notice.lock().unwrap() = "Editing is disabled for this grid".into();
            cx.notify();
            return;
        }
        let Some(row_index) = *self.selected_grid_row.lock().unwrap() else {
            *self.notice.lock().unwrap() = "Select a table row first".into();
            cx.notify();
            return;
        };
        let Some((columns, row)) = self.selected_row.lock().unwrap().clone() else {
            return;
        };
        self.record_grid_undo();
        if let Some(insert_index) = self
            .staged_row_inserts
            .iter()
            .enumerate()
            .find_map(|(index, _)| (row_index == usize::MAX - index).then_some(index))
        {
            self.staged_row_inserts.remove(insert_index);
            self.grid_sql_preview = None;
            *self.selected_grid_row.lock().unwrap() = None;
            *self.selected_row.lock().unwrap() = None;
            *self.notice.lock().unwrap() = "New row draft removed".into();
            cx.notify();
            return;
        }
        let original = self
            .staged_row_edits
            .get(&row_index)
            .map_or(row, |staged| staged.original.clone());
        self.staged_row_edits.remove(&row_index);
        self.staged_row_deletions
            .insert(row_index, (columns, original));
        self.grid_sql_preview = None;
        self.editing_cell = None;
        *self.notice.lock().unwrap() = "Row deletion staged".into();
        cx.notify();
    }
    fn duplicate_grid_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.grid_query || self.grid_is_read_only() {
            *self.notice.lock().unwrap() = "Select a table row before duplicating it".into();
            cx.notify();
            return;
        }
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.config.read_only)
        {
            *self.notice.lock().unwrap() = "This connection is read-only".into();
            cx.notify();
            return;
        }
        if self.editing_cell.is_some() {
            *self.notice.lock().unwrap() =
                "Stage or cancel the current cell edit before duplicating the row".into();
            cx.notify();
            return;
        }
        let Some(row_index) = *self.selected_grid_row.lock().unwrap() else {
            *self.notice.lock().unwrap() = "Select a table row before duplicating it".into();
            cx.notify();
            return;
        };
        let Some((columns, selected_values)) = self.selected_row.lock().unwrap().clone() else {
            return;
        };
        if self.staged_row_deletions.contains_key(&row_index) {
            *self.notice.lock().unwrap() = "Undelete the selected row before duplicating it".into();
            cx.notify();
            return;
        }
        let mut values = self
            .staged_row_edits
            .get(&row_index)
            .map(|staged| staged.updated.clone())
            .or_else(|| {
                self.staged_row_inserts
                    .iter()
                    .enumerate()
                    .find(|(index, _)| row_index == usize::MAX - *index)
                    .map(|(_, insert)| insert.values.clone())
            })
            .unwrap_or(selected_values);
        let schema = self.schema.lock().unwrap().clone();
        let kind = self
            .active
            .as_ref()
            .map(|active| active.config.kind.clone())
            .unwrap_or(DatabaseKind::Sqlite);
        let explicit_values = columns
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let generated = schema
                    .as_ref()
                    .and_then(|schema| schema.columns.iter().find(|column| column.name == *name))
                    .is_some_and(|column| import::is_generated_column(&kind, column));
                if generated {
                    if let Some(value) = values.get_mut(index) {
                        *value = DbValue::Null;
                    }
                    false
                } else {
                    true
                }
            })
            .collect::<Vec<_>>();
        self.record_grid_undo();
        self.staged_row_inserts.push(StagedRowInsert {
            columns: columns.clone(),
            values: values.clone(),
            explicit_values,
        });
        self.grid_sql_preview = None;
        let insert_index = self.staged_row_inserts.len() - 1;
        let row_key = usize::MAX - insert_index;
        *self.selected_grid_row.lock().unwrap() = Some(row_key);
        *self.selected_row.lock().unwrap() = Some((columns, values));
        *self.selected_grid_anchor.lock().unwrap() = None;
        *self.selected_grid_range.lock().unwrap() = None;
        self.editing_cell = None;
        *self.notice.lock().unwrap() =
            "Duplicate row staged as a new row; review key values before committing".into();
        if let Some(input) = &self.grid_edit_input {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
        cx.notify();
    }
    fn clear_grid_changes(&mut self, cx: &mut Context<Self>) {
        self.staged_row_edits.clear();
        self.staged_row_deletions.clear();
        self.staged_row_inserts.clear();
        self.grid_undo_history.clear();
        self.grid_sql_preview = None;
        self.editing_cell = None;
        *self.selected_grid_row.lock().unwrap() = None;
        *self.selected_row.lock().unwrap() = None;
        *self.notice.lock().unwrap() = "Staged grid changes discarded".into();
        cx.notify();
    }
    fn has_grid_drafts(&self) -> bool {
        !self.staged_row_edits.is_empty()
            || !self.staged_row_deletions.is_empty()
            || !self.staged_row_inserts.is_empty()
    }
    fn grid_is_read_only(&self) -> bool {
        self.selected_table_is_view
            || self.active.as_ref().is_none_or(|active| {
                active.config.read_only || !active.driver.supports_transactions()
            })
    }
    fn add_grid_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.grid_query || self.grid_is_read_only() {
            *self.notice.lock().unwrap() = "Open an editable table grid before adding a row".into();
            cx.notify();
            return;
        }
        let columns = self
            .results
            .lock()
            .unwrap()
            .get(self.selected_result)
            .map(|result| {
                result
                    .columns
                    .iter()
                    .map(|column| column.name.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if columns.is_empty() {
            *self.notice.lock().unwrap() = "The selected table has no editable columns".into();
            cx.notify();
            return;
        }
        let values = vec![DbValue::Null; columns.len()];
        self.record_grid_undo();
        self.staged_row_inserts.push(StagedRowInsert {
            columns: columns.clone(),
            values: values.clone(),
            explicit_values: vec![false; values.len()],
        });
        self.grid_sql_preview = None;
        let insert_index = self.staged_row_inserts.len() - 1;
        let row_key = usize::MAX - insert_index;
        *self.selected_grid_anchor.lock().unwrap() = None;
        *self.selected_grid_range.lock().unwrap() = None;
        *self.selected_grid_row.lock().unwrap() = Some(row_key);
        *self.selected_row.lock().unwrap() = Some((columns, values));
        self.editing_cell = Some((row_key, 0));
        if let Some(input) = &self.grid_edit_input {
            input.update(cx, |state, cx| state.set_value("NULL", window, cx));
            let focus = input.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
        *self.notice.lock().unwrap() =
            "New row draft added; edit cells, then stage each value".into();
        cx.notify();
    }
    fn grid_change_statements(
        &self,
        kind: &DatabaseKind,
        table: &str,
        schema: &TableSchema,
    ) -> anyhow::Result<Vec<String>> {
        if schema.name != table {
            anyhow::bail!("The loaded table structure does not match the selected table");
        }
        let mut statements = Vec::new();
        for staged in self.staged_row_edits.values() {
            statements.push(import::build_update_row_statement(
                kind,
                table,
                &staged.columns,
                &staged.original,
                &staged.updated,
                schema,
            )?);
        }
        for (columns, original) in self.staged_row_deletions.values() {
            statements.push(import::build_delete_row_statement(
                kind, table, columns, original, schema,
            )?);
        }
        for staged in &self.staged_row_inserts {
            let mut columns = Vec::new();
            let mut values = Vec::new();
            for ((name, value), explicitly_set) in staged
                .columns
                .iter()
                .zip(&staged.values)
                .zip(&staged.explicit_values)
            {
                let column = schema
                    .columns
                    .iter()
                    .find(|column| column.name == *name)
                    .ok_or_else(|| anyhow::anyhow!("Unknown destination column {name}"))?;
                let explicitly_set = *explicitly_set;
                let generated_integer_key =
                    column.primary_key && column.data_type.to_ascii_lowercase().contains("int");
                let generated_column = import::is_generated_column(kind, column);
                if explicitly_set && import::is_non_importable_column(kind, column) {
                    anyhow::bail!(
                        "Generated, hidden, or database-managed column {name} cannot be set directly"
                    );
                }
                if !explicitly_set
                    && matches!(value, DbValue::Null)
                    && (column.default_value.is_some() || generated_integer_key || generated_column)
                {
                    continue;
                }
                columns.push(name.clone());
                values.push(value.clone());
            }
            if columns.is_empty() {
                statements.push(import::build_default_insert_statement(kind, table));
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
            anyhow::bail!("There are no staged grid changes");
        }
        Ok(statements)
    }
    fn preview_grid_changes(&mut self, cx: &mut Context<Self>) {
        let (Some(active), Some(table), Some(schema)) = (
            self.active.as_ref(),
            self.selected_table.lock().unwrap().clone(),
            self.schema.lock().unwrap().clone(),
        ) else {
            *self.notice.lock().unwrap() = "Load the table structure before staging edits".into();
            cx.notify();
            return;
        };
        match self.grid_change_statements(&active.config.kind, &table, &schema) {
            Ok(statements) => {
                let sql = statements.join(";\n") + ";";
                *self.output.lock().unwrap() = sql.clone();
                self.grid_sql_preview = Some(sql);
                *self.notice.lock().unwrap() = format!(
                    "Previewing {} staged statements in the SQL output",
                    statements.len()
                );
            }
            Err(error) => *self.notice.lock().unwrap() = error.to_string(),
        }
        cx.notify();
    }
    fn commit_grid_changes(&mut self, cx: &mut Context<Self>) {
        let (Some(active), Some(table), Some(schema)) = (
            self.active.clone(),
            self.selected_table.lock().unwrap().clone(),
            self.schema.lock().unwrap().clone(),
        ) else {
            *self.notice.lock().unwrap() =
                "Load the table structure before committing edits".into();
            cx.notify();
            return;
        };
        if self.grid_is_read_only() {
            *self.notice.lock().unwrap() = "Editing is disabled for this grid".into();
            cx.notify();
            return;
        }
        let statements = match self.grid_change_statements(&active.config.kind, &table, &schema) {
            Ok(statements) => statements,
            Err(error) => {
                *self.notice.lock().unwrap() = error.to_string();
                cx.notify();
                return;
            }
        };
        if self.grid_sql_preview.is_none() {
            *self.notice.lock().unwrap() = "Preview the staged SQL before committing".into();
            cx.notify();
            return;
        }
        if self.is_running || self.is_importing || self.export_cancel.is_some() {
            *self.notice.lock().unwrap() = "Wait for the current operation to finish".into();
            cx.notify();
            return;
        }
        let driver = active.driver.clone();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let history = self.state.clone();
        let connection_name = active.config.name.clone();
        let history_database = history_database_name(&active.config);
        let logged_sql = statements.join(";\n");
        let started = std::time::Instant::now();
        let count = statements.len();
        self.is_importing = true;
        *notice.lock().unwrap() = format!("Committing {count} staged changes…");
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move { driver.execute_transaction(&statements).await })
                .await;
            let elapsed = started.elapsed().as_millis() as u64;
            match result {
                Ok(Ok(affected)) => {
                    let _ = history
                        .record_query_with_database_async(
                            &runtime,
                            &connection_name,
                            &history_database,
                            &logged_sql,
                            elapsed,
                            affected,
                            "success",
                        )
                        .await;
                    *notice.lock().unwrap() = format!("Committed {affected} grid changes");
                    let _ = this.update(cx, |state, cx| {
                        state.is_importing = false;
                        state.staged_row_edits.clear();
                        state.staged_row_deletions.clear();
                        state.staged_row_inserts.clear();
                        state.grid_undo_history.clear();
                        state.grid_sql_preview = None;
                        state.apply_filter(cx);
                    });
                }
                Ok(Err(error)) | Err(error) => {
                    let error_detail = format!("{error:#}");
                    let rollback_failed = error.chain().any(|cause| {
                        cause
                            .to_string()
                            .contains("transaction rollback also failed")
                    });
                    let commit_uncertain = error
                        .chain()
                        .any(|cause| cause.to_string().contains("transaction commit failed"));
                    let _ = history
                        .record_query_detail_with_database_async(
                            &runtime,
                            &connection_name,
                            &history_database,
                            &logged_sql,
                            elapsed,
                            0,
                            "error",
                            Some(&error_detail),
                        )
                        .await;
                    *notice.lock().unwrap() = if rollback_failed {
                        format!(
                            "Grid transaction failed and rollback could not be confirmed; drafts retained: {error_detail}"
                        )
                    } else if commit_uncertain {
                        format!(
                            "Grid transaction failed and commit outcome is uncertain; drafts retained: {error_detail}"
                        )
                    } else {
                        format!("Grid transaction failed; drafts retained: {error_detail}")
                    };
                    let _ = this.update(cx, |state, cx| {
                        state.is_importing = false;
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }
    fn add_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add_connection_with_name(None, false, None, window, cx);
    }
    fn fill_connection_form_from_uri(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(uri_input) = self.uri_input.as_ref() else {
            return;
        };
        let uri = uri_input.read(cx).value().trim().to_owned();
        if uri.is_empty() {
            *self.notice.lock().unwrap() = "Paste a SQLite, PostgreSQL, or MySQL URI first".into();
            cx.notify();
            return;
        }
        let parsed_url = match url::Url::parse(&uri) {
            Ok(url) => url,
            Err(error) => {
                *self.notice.lock().unwrap() = format!("Invalid connection URI: {error}");
                cx.notify();
                return;
            }
        };
        let config = match ConnectionConfig::from_uri("", &uri) {
            Ok(config)
                if matches!(
                    config.kind,
                    DatabaseKind::Sqlite | DatabaseKind::Postgres | DatabaseKind::Mysql
                ) =>
            {
                config
            }
            Ok(_) => {
                *self.notice.lock().unwrap() =
                    "Form fill currently supports SQLite, PostgreSQL, and MySQL URIs".into();
                cx.notify();
                return;
            }
            Err(error) => {
                *self.notice.lock().unwrap() = format!("Invalid connection URI: {error}");
                cx.notify();
                return;
            }
        };
        let is_sqlite = config.kind == DatabaseKind::Sqlite;
        let host = config.host.clone().unwrap_or_default();
        if !is_sqlite && host.is_empty() {
            *self.notice.lock().unwrap() = "Connection URI does not contain a host".into();
            cx.notify();
            return;
        }
        let port = config.port.unwrap_or(match config.kind {
            DatabaseKind::Postgres => 5432,
            _ => 3306,
        });
        let connection_name = if is_sqlite {
            config
                .sqlite_path
                .as_deref()
                .filter(|path| *path != ":memory:")
                .map(std::path::Path::new)
                .and_then(std::path::Path::file_name)
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "SQLite in memory".into())
        } else {
            host.clone()
        };
        let password = parsed_url
            .password()
            .map(|password| {
                percent_encoding::percent_decode_str(password)
                    .decode_utf8_lossy()
                    .into_owned()
            })
            .unwrap_or_default();
        self.connection_form_kind = match config.kind {
            DatabaseKind::Sqlite => 0,
            DatabaseKind::Postgres => 1,
            _ => 2,
        };
        self.connection_form_read_only = false;
        self.editing_connection_id = None;
        self.connection_ssl_mode = match config.ssl_mode.to_ascii_lowercase().as_str() {
            "require" | "required" => 1,
            "verify-ca" | "verify_ca" => 2,
            "verify-full" | "verify_identity" | "verify-identity" => 3,
            "disable" | "disabled" => 4,
            "no-verify" | "insecure" => 5,
            _ => 0,
        };
        let mut set = |input: &Option<Entity<InputState>>, value: String| {
            if let Some(input) = input {
                input.update(cx, |state, cx| state.set_value(value, window, cx));
            }
        };
        set(&self.connection_name_input, connection_name);
        set(&self.connection_host_input, host);
        set(
            &self.connection_port_input,
            if is_sqlite {
                String::new()
            } else {
                port.to_string()
            },
        );
        set(
            &self.connection_user_input,
            config.username.clone().unwrap_or_default(),
        );
        set(&self.connection_password_input, password);
        set(
            &self.connection_database_input,
            config.database.clone().unwrap_or_default(),
        );
        set(
            &self.connection_path_input,
            config.sqlite_path.clone().unwrap_or_default(),
        );
        set(
            &self.connection_ssl_ca_input,
            config.ssl_ca.clone().unwrap_or_default(),
        );
        set(
            &self.connection_ssl_cert_input,
            config.ssl_cert.clone().unwrap_or_default(),
        );
        set(
            &self.connection_ssl_key_input,
            config.ssl_key.clone().unwrap_or_default(),
        );
        uri_input.update(cx, |state, cx| state.set_value(String::new(), window, cx));
        self.connection_form_open = true;
        self.sidebar_visible = true;
        *self.notice.lock().unwrap() =
            "Connection URI parsed into the form. Save to store its password in Keychain.".into();
        cx.notify();
    }
    fn edit_connection(
        &mut self,
        config: &ConnectionConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editing_connection_id = Some(config.id.clone());
        self.connection_form_kind = match config.kind {
            DatabaseKind::Sqlite => 0,
            DatabaseKind::Postgres => 1,
            DatabaseKind::Mysql => 2,
            DatabaseKind::Clickhouse => 3,
            DatabaseKind::Redis => 4,
            DatabaseKind::SqlServer => 5,
            DatabaseKind::MongoDb => 6,
        };
        self.connection_form_read_only = config.read_only;
        self.connection_ssl_mode = match config.ssl_mode.to_ascii_lowercase().as_str() {
            "require" | "required" => 1,
            "verify-ca" | "verify_ca" => 2,
            "verify-full" | "verify_identity" | "verify-identity" => 3,
            "disable" | "disabled" => 4,
            "no-verify" | "insecure" => 5,
            _ => 0,
        };
        let mut set = |input: &Option<Entity<InputState>>, value: String| {
            if let Some(input) = input {
                input.update(cx, |state, cx| state.set_value(value, window, cx));
            }
        };
        set(&self.connection_name_input, config.name.clone());
        set(
            &self.connection_host_input,
            config.host.clone().unwrap_or_default(),
        );
        set(
            &self.connection_port_input,
            config.port.map(|port| port.to_string()).unwrap_or_default(),
        );
        set(
            &self.connection_user_input,
            config.username.clone().unwrap_or_default(),
        );
        set(
            &self.connection_database_input,
            config.database.clone().unwrap_or_default(),
        );
        set(
            &self.connection_path_input,
            config.sqlite_path.clone().unwrap_or_default(),
        );
        set(&self.connection_password_input, String::new());
        set(
            &self.connection_ssl_ca_input,
            config.ssl_ca.clone().unwrap_or_default(),
        );
        set(
            &self.connection_ssl_cert_input,
            config.ssl_cert.clone().unwrap_or_default(),
        );
        set(
            &self.connection_ssl_key_input,
            config.ssl_key.clone().unwrap_or_default(),
        );
        self.connection_form_open = true;
        self.sidebar_visible = true;
        cx.notify();
    }
    fn add_connection_from_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let read = |input: &Option<Entity<InputState>>| {
            input
                .as_ref()
                .map(|input| input.read(cx).value().to_string())
                .unwrap_or_default()
                .trim()
                .to_owned()
        };
        let name = read(&self.connection_name_input);
        let name = if name.is_empty() {
            format!("Connection {}", self.configs.len())
        } else {
            name
        };
        let uri = if self.connection_form_kind == 0 {
            let path = read(&self.connection_path_input);
            if path.is_empty() {
                *self.notice.lock().unwrap() = "Choose a SQLite file path or enter :memory:".into();
                return;
            }
            if path == ":memory:" {
                "sqlite::memory:".to_owned()
            } else if path.starts_with('/') {
                format!("sqlite://{}", path.replace('%', "%25"))
            } else {
                format!("sqlite:{}", path.replace('%', "%25"))
            }
        } else {
            let host = read(&self.connection_host_input);
            if host.is_empty() {
                *self.notice.lock().unwrap() = "Enter a database host".into();
                return;
            }
            let scheme = match self.connection_form_kind {
                1 => "postgres",
                2 => "mysql",
                3 if self.connection_ssl_mode == 0 || self.connection_ssl_mode == 4 => "clickhouse",
                3 => "clickhouses",
                4 if self.connection_ssl_mode == 0 || self.connection_ssl_mode == 4 => "redis",
                4 => "rediss",
                5 => "sqlserver",
                _ => "mongodb",
            };
            let mut url = match url::Url::parse(&format!("{scheme}://localhost")) {
                Ok(url) => url,
                Err(error) => {
                    *self.notice.lock().unwrap() = format!("Invalid connection settings: {error}");
                    return;
                }
            };
            if let Err(error) = url.set_host(Some(&host)) {
                *self.notice.lock().unwrap() = format!("Invalid database host: {error}");
                return;
            }
            let port = read(&self.connection_port_input);
            if !port.is_empty() {
                match port.parse::<u16>() {
                    Ok(port) => {
                        if url.set_port(Some(port)).is_err() {
                            *self.notice.lock().unwrap() = "Invalid port for this host".into();
                            return;
                        }
                    }
                    Err(error) => {
                        *self.notice.lock().unwrap() = format!("Invalid port: {error}");
                        return;
                    }
                }
            }
            let username = read(&self.connection_user_input);
            if !username.is_empty() {
                if url.set_username(&username).is_err() {
                    *self.notice.lock().unwrap() = "Invalid username".into();
                    return;
                }
            }
            let password = read(&self.connection_password_input);
            if !password.is_empty() {
                if url.set_password(Some(&password)).is_err() {
                    *self.notice.lock().unwrap() = "Invalid password".into();
                    return;
                }
            }
            let database = read(&self.connection_database_input);
            url.set_path(&database);
            let ssl_mode = [
                "prefer",
                "require",
                "verify-ca",
                "verify-full",
                "disable",
                "no-verify",
            ][self.connection_ssl_mode.min(5) as usize];
            {
                let mut query = url.query_pairs_mut();
                if self.connection_form_kind == 6 {
                    query.append_pair(
                        "tls",
                        if self.connection_ssl_mode == 4 {
                            "false"
                        } else {
                            "true"
                        },
                    );
                    if self.connection_ssl_mode == 5 {
                        query.append_pair("tlsInsecure", "true");
                    }
                    for (key, input) in [
                        ("tlsCAFile", &self.connection_ssl_ca_input),
                        ("tlsCertificateKeyFile", &self.connection_ssl_cert_input),
                    ] {
                        let value = read(input);
                        if !value.is_empty() {
                            query.append_pair(key, &value);
                        }
                    }
                } else {
                    query.append_pair("sslmode", ssl_mode);
                    for (key, input) in [
                        ("sslrootcert", &self.connection_ssl_ca_input),
                        ("sslcert", &self.connection_ssl_cert_input),
                        ("sslkey", &self.connection_ssl_key_input),
                    ] {
                        let value = read(input);
                        if !value.is_empty() {
                            query.append_pair(key, &value);
                        }
                    }
                }
            }
            url.to_string()
        };
        if let Some(password) = &self.connection_password_input {
            password.update(cx, |state, cx| state.set_value("", window, cx));
        }
        self.uri_input
            .as_ref()
            .unwrap()
            .update(cx, |state, cx| state.set_value(uri, window, cx));
        self.connection_form_open = false;
        self.add_connection_with_name(
            Some(name),
            self.connection_form_read_only,
            self.editing_connection_id.clone(),
            window,
            cx,
        );
    }
    fn add_connection_with_name(
        &mut self,
        requested_name: Option<String>,
        requested_read_only: bool,
        editing_connection_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if editing_connection_id
            .as_ref()
            .is_some_and(|id| !self.configs.iter().any(|item| &item.id == id))
        {
            *self.notice.lock().unwrap() =
                "This connection was removed before the edit could be saved".into();
            cx.notify();
            return;
        }
        let Some(input) = self.uri_input.clone() else {
            return;
        };
        let uri = input.read(cx).value().to_string();
        let uri = uri.trim();
        if uri.is_empty() {
            *self.notice.lock().unwrap() = "Paste a database URI first".into();
            return;
        }
        let name = requested_name.unwrap_or_else(|| {
            if uri.starts_with("sqlite:") || uri == ":memory:" {
                format!("SQLite {}", self.configs.len())
            } else {
                url::Url::parse(uri)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_owned))
                    .unwrap_or_else(|| format!("Connection {}", self.configs.len()))
            }
        });
        match ConnectionConfig::from_uri(name, uri) {
            Ok(mut config) => {
                config.read_only = requested_read_only;
                input.update(cx, |state, cx| state.set_value("", window, cx));
                if let Some(existing) = editing_connection_id
                    .as_deref()
                    .and_then(|id| self.configs.iter().find(|item| item.id == id))
                {
                    config.id = existing.id.clone();
                    config.environment = existing.environment.clone();
                    config.folder = existing.folder.clone();
                    config.safe_mode = existing.safe_mode;
                    config.is_demo = existing.is_demo;
                    config.ssh_tunnel = existing.ssh_tunnel.clone();
                    // The edit form does not expose PostgreSQL's selected schema.
                    // Preserve it when rebuilding the rest of the connection from
                    // the form so editing credentials cannot silently reset search_path.
                    config.schema = existing.schema.clone();
                    if config.kind == DatabaseKind::MongoDb
                        && existing.kind == DatabaseKind::MongoDb
                    {
                        if existing.uri_scheme.as_deref() == Some("mongodb+srv") {
                            config.uri_scheme = existing.uri_scheme.clone();
                        }
                        let mut merged = url::form_urlencoded::parse(
                            existing
                                .uri_options
                                .as_deref()
                                .unwrap_or_default()
                                .as_bytes(),
                        )
                        .map(|(key, value)| (key.into_owned(), value.into_owned()))
                        .collect::<std::collections::BTreeMap<_, _>>();
                        for (key, value) in url::form_urlencoded::parse(
                            config.uri_options.as_deref().unwrap_or_default().as_bytes(),
                        ) {
                            merged.insert(key.into_owned(), value.into_owned());
                        }
                        config.uri_options = (!merged.is_empty()).then(|| {
                            let mut query = url::form_urlencoded::Serializer::new(String::new());
                            query.extend_pairs(merged.iter());
                            query.finish()
                        });
                    }
                } else {
                    let stamp = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos();
                    let base_id = format!("{}-{stamp}", config.id);
                    config.id = base_id.clone();
                    let mut suffix = 1_u32;
                    while self.configs.iter().any(|item| item.id == config.id) {
                        config.id = format!("{base_id}-{suffix}");
                        suffix += 1;
                    }
                }
                let mut updated = self.configs.clone();
                if let Some(existing) = updated.iter_mut().find(|item| item.id == config.id) {
                    *existing = config.clone();
                } else {
                    updated.push(config.clone());
                }
                let config_id = config.id.clone();
                let uri = uri.to_owned();
                let revision = self
                    .connection_persist_revision
                    .fetch_add(1, Ordering::Relaxed)
                    + 1;
                let latest_revision = self.connection_persist_revision.clone();
                let runtime = self.runtime.clone();
                let notice = self.notice.clone();
                let is_editing = editing_connection_id.is_some();
                cx.spawn(async move |this, cx| {
                    let result = runtime
                        .run_blocking(move || -> anyhow::Result<Vec<ConnectionConfig>> {
                            let _credential_guard = keyring::credential_write_lock();
                            let connection_password = url::Url::parse(&uri)
                                .ok()
                                .and_then(|url| url.password().map(str::to_owned));
                            let ssh_updates = url::Url::parse(&uri)
                                .ok()
                                .map(|url| {
                                    [
                                        ("password", & ["sshpassword", "ssh-password"][..]),
                                        ("passphrase", & ["sshpassphrase", "ssh-passphrase"][..]),
                                    ]
                                    .into_iter()
                                    .filter_map(|(credential, aliases)| {
                                        url.query_pairs()
                                            .find(|(key, _)| aliases.contains(&key.as_ref()))
                                            .map(|(_, secret)| (credential.to_owned(), secret.into_owned()))
                                    })
                                    .collect::<Vec<_>>()
                                })
                                .unwrap_or_default();
                            let previous_password = if editing_connection_id.is_some()
                                && connection_password.is_some()
                            {
                                keyring::get_password_if_present(&config_id)
                                    .context("Cannot safely update the Keychain credential")?
                            } else {
                                None
                            };
                            let previous_ssh = if editing_connection_id.is_some() {
                                ssh_updates
                                    .iter()
                                    .map(|(credential, _)| {
                                        Ok((
                                            credential.clone(),
                                            keyring::get_ssh_secret_if_present(
                                                &config_id,
                                                credential,
                                            )
                                            .with_context(|| {
                                                format!("Cannot safely update the saved SSH {credential}")
                                            })?,
                                        ))
                                    })
                                    .collect::<anyhow::Result<Vec<_>>>()?
                            } else {
                                Vec::new()
                            };
                            let restore_password = || -> anyhow::Result<()> {
                                if let Some(password) = previous_password.as_deref() {
                                    keyring::set_password(&config_id, password)?;
                                } else {
                                    keyring::delete_password(&config_id)?;
                                }
                                Ok(())
                            };
                            let restore_ssh = |credential: &str| -> anyhow::Result<()> {
                                match previous_ssh
                                    .iter()
                                    .find(|(saved_credential, _)| saved_credential == credential)
                                    .and_then(|(_, secret)| secret.as_deref())
                                {
                                    Some(secret) => {
                                        keyring::set_ssh_secret(&config_id, credential, secret)?;
                                    }
                                    None => {
                                        keyring::delete_ssh_secret(&config_id, credential)?;
                                    }
                                }
                                Ok(())
                            };
                            let rollback_secrets = |password_changed: bool,
                                                   ssh_credentials: &[String]| {
                                let mut failures = Vec::new();
                                if password_changed
                                    && let Err(error) = restore_password()
                                {
                                    failures.push(format!("database password: {error}"));
                                }
                                for credential in ssh_credentials {
                                    if let Err(error) = restore_ssh(credential) {
                                        failures.push(format!("SSH {credential}: {error}"));
                                    }
                                }
                                failures
                            };
                            let mut password_changed = false;
                            let mut stored_ssh: Vec<String> = Vec::new();
                            let store_result = (|| -> anyhow::Result<()> {
                                if let Some(encoded_password) = connection_password.as_deref() {
                                    if encoded_password.is_empty() {
                                        if previous_password.is_some() {
                                            password_changed = true;
                                            keyring::delete_password(&config_id).map_err(
                                                |error| anyhow::anyhow!("Could not clear password from system Keychain: {error}"),
                                            )?;
                                        }
                                    } else {
                                        let password = percent_encoding::percent_decode_str(
                                            encoded_password,
                                        )
                                        .decode_utf8_lossy();
                                        password_changed = true;
                                        keyring::set_password(&config_id, &password).map_err(
                                            |error| anyhow::anyhow!("Could not store password in system Keychain: {error}"),
                                        )?;
                                    }
                                }
                                for (credential, secret) in &ssh_updates {
                                    stored_ssh.push(credential.clone());
                                    keyring::set_ssh_secret(&config_id, credential, secret)
                                        .map_err(|error| anyhow::anyhow!("Could not store SSH credential in system Keychain: {error}"))?;
                                }
                                Ok(())
                            })();
                            if let Err(error) = store_result {
                                let rollback_failures = rollback_secrets(password_changed, &stored_ssh);
                                if !rollback_failures.is_empty() {
                                    anyhow::bail!("{error:#}; credential rollback failed: {}", rollback_failures.join(", "));
                                }
                                return Err(error);
                            }
                            let saved = updated.iter().filter(|item| !item.is_demo).cloned().collect::<Vec<_>>();
                            match connection::save_connections_if_current_locked(&saved, revision, &latest_revision) {
                                Ok(true) => Ok(updated),
                                Ok(false) => {
                                    let error = anyhow::anyhow!("Connection list changed while saving; please retry");
                                    let rollback_failures = rollback_secrets(password_changed, &stored_ssh);
                                    if rollback_failures.is_empty() {
                                        Err(error)
                                    } else {
                                        Err(error.context(format!("credential rollback failed: {}", rollback_failures.join(", "))))
                                    }
                                }
                                Err(error) => {
                                    let rollback_failures = rollback_secrets(password_changed, &stored_ssh);
                                    if rollback_failures.is_empty() {
                                        Err(error)
                                    } else {
                                        Err(error.context(format!("credential rollback failed: {}", rollback_failures.join(", "))))
                                    }
                                }
                            }
                        })
                        .await;
                    match result {
                        Ok(updated) => {
                            let _ = this.update(cx, |workspace, cx| {
                                workspace.configs = updated;
                                workspace.editing_connection_id = None;
                                *notice.lock().unwrap() = if is_editing {
                                    "Connection updated. Click it to reconnect.".into()
                                } else {
                                    "Connection saved. Click it to connect.".into()
                                };
                                cx.notify();
                            });
                        }
                        Err(error) => {
                            *notice.lock().unwrap() = format!("Could not save connection: {error}");
                            let _ = this.update(cx, |_, cx| cx.notify());
                        }
                    }
                }).detach();
            }
            Err(e) => *self.notice.lock().unwrap() = format!("Invalid URI: {e}"),
        }
    }
    fn render_data_grid_dock(&self, viewport_width: f32, cx: &mut Context<Self>) -> Div {
        let owner = cx.entity();
        let filter = self
            .filter_input
            .as_ref()
            .map(Input::new)
            .map(|input| input.into_any_element())
            .unwrap_or_else(|| div().into_any_element());
        let apply_owner = owner.clone();
        let apply = div()
            .id("dock-grid-apply-filter")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x315cba))
            .text_xs()
            .cursor_pointer()
            .child("Apply filter")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                apply_owner.update(app, |workspace, cx| {
                    workspace.page_offset = 0;
                    workspace.grid_total_rows = None;
                    workspace.apply_filter(cx);
                });
            });
        let previous_owner = owner.clone();
        let previous = div()
            .id("dock-grid-previous-page")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("‹ Previous")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                previous_owner.update(app, |workspace, cx| workspace.change_page(-1, cx));
            });
        let next_owner = owner.clone();
        let next = div()
            .id("dock-grid-next-page")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Next ›")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                next_owner.update(app, |workspace, cx| workspace.change_page(1, cx));
            });
        let page_sizes = [100_u32, 200, 500, 1000].map(|size| {
            let owner = owner.clone();
            div()
                .id(format!("dock-grid-page-size-{size}"))
                .px_2()
                .py_1()
                .rounded_md()
                .bg(if self.page_size == size {
                    theme_rgb(0x315cba)
                } else {
                    theme_rgb(0x252a33)
                })
                .text_xs()
                .cursor_pointer()
                .child(size.to_string())
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    owner.update(app, |workspace, cx| {
                        if workspace.is_running
                            || workspace.is_importing
                            || workspace.export_cancel.is_some()
                            || workspace.has_grid_drafts()
                        {
                            *workspace.notice.lock().unwrap() =
                                "Finish the current operation and commit or discard grid changes first"
                                    .into();
                            cx.notify();
                            return;
                        }
                        workspace.page_size = size;
                        workspace.page_offset = 0;
                        workspace.apply_filter(cx);
                    });
                })
        });
        let estimate_owner = owner.clone();
        let estimate_button = div()
            .id("dock-grid-estimated-count")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(if self.estimated_count {
                theme_rgb(0x315cba)
            } else {
                theme_rgb(0x252a33)
            })
            .text_xs()
            .cursor_pointer()
            .child(if self.estimated_count {
                "≈ Estimate"
            } else {
                "Exact count"
            })
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                estimate_owner.update(app, |workspace, cx| {
                    if workspace.is_running
                        || workspace.is_importing
                        || workspace.export_cancel.is_some()
                        || workspace.has_grid_drafts()
                    {
                        *workspace.notice.lock().unwrap() =
                            "Finish the current operation and commit or discard grid changes first"
                                .into();
                        cx.notify();
                        return;
                    }
                    workspace.estimated_count = !workspace.estimated_count;
                    workspace.page_offset = 0;
                    workspace.apply_filter(cx);
                });
            });
        let result_exports = [
            ("Result CSV", "csv"),
            ("Result JSON", "json"),
            ("Result NDJSON", "ndjson"),
            ("Result SQL", "sql"),
            ("Result Excel", "xlsx"),
        ]
        .map(|(label, format)| {
            let owner = owner.clone();
            div()
                .id(format!("dock-export-result-{format}"))
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x252a33))
                .text_xs()
                .cursor_pointer()
                .child(label)
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    owner.update(app, |workspace, cx| workspace.export_current(format, cx));
                })
        });
        let table_exports = [
            ("Table CSV", export::StreamFormat::Csv),
            ("Table JSON", export::StreamFormat::Json),
            ("Table NDJSON", export::StreamFormat::Ndjson),
            ("Table SQL", export::StreamFormat::Sql),
        ]
        .map(|(label, format)| {
            let owner = owner.clone();
            let id = match format {
                export::StreamFormat::Csv => "csv",
                export::StreamFormat::Json => "json",
                export::StreamFormat::Ndjson => "ndjson",
                export::StreamFormat::Sql => "sql",
            };
            div()
                .id(format!("dock-export-table-{id}"))
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x252a33))
                .text_xs()
                .cursor_pointer()
                .child(label)
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    owner.update(app, |workspace, cx| workspace.export_table(format, cx));
                })
        });
        let table_xlsx_owner = owner.clone();
        let table_xlsx = div()
            .id("dock-export-table-xlsx")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Table Excel")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                table_xlsx_owner.update(app, |workspace, cx| workspace.export_table_xlsx(cx));
            });
        let dump_mode = match self.sql_dump_mode {
            export::SqlDumpMode::StructureOnly => "Dump: structure",
            export::SqlDumpMode::DataOnly => "Dump: data",
            export::SqlDumpMode::StructureAndData => "Dump: structure + data",
        };
        let dump_mode_owner = owner.clone();
        let dump_mode_button = div()
            .id("dock-dump-mode")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child(dump_mode)
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                dump_mode_owner.update(app, |workspace, cx| {
                    workspace.sql_dump_mode = match workspace.sql_dump_mode {
                        export::SqlDumpMode::StructureOnly => export::SqlDumpMode::DataOnly,
                        export::SqlDumpMode::DataOnly => export::SqlDumpMode::StructureAndData,
                        export::SqlDumpMode::StructureAndData => export::SqlDumpMode::StructureOnly,
                    };
                    cx.notify();
                });
            });
        let dump_owner = owner.clone();
        let dump_database = div()
            .id("dock-export-database-sql")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Dump database SQL")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                dump_owner.update(app, |workspace, cx| workspace.export_database_dump(cx));
            });
        let add_owner = owner.clone();
        let add_row = div()
            .id("dock-grid-add-row")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("+ Add row")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                add_owner.update(app, |workspace, cx| workspace.add_grid_row(window, cx));
            });
        let delete_owner = owner.clone();
        let delete_row = div()
            .id("dock-grid-delete-row")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x7a3e32))
            .text_xs()
            .cursor_pointer()
            .child("− Delete selected")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                delete_owner.update(app, |workspace, cx| workspace.stage_grid_row_delete(cx));
            });
        let stage_cell_owner = owner.clone();
        let stage_cell = div()
            .id("dock-grid-stage-cell")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Stage cell edit")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                stage_cell_owner.update(app, |workspace, cx| workspace.stage_grid_cell_edit(cx));
            });
        let restore_cell_owner = owner.clone();
        let restore_cell = div()
            .id("dock-grid-restore-cell")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Restore original")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                restore_cell_owner.update(app, |workspace, cx| {
                    workspace.restore_grid_cell_original(window, cx)
                });
            });
        let cancel_cell_owner = owner.clone();
        let cancel_cell = div()
            .id("dock-grid-cancel-cell")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Cancel cell edit")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                cancel_cell_owner.update(app, |workspace, cx| workspace.cancel_grid_cell_edit(cx));
            });
        let duplicate_owner = owner.clone();
        let duplicate_row = div()
            .id("dock-grid-duplicate-row")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Duplicate selected row")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                duplicate_owner.update(app, |workspace, cx| {
                    workspace.duplicate_grid_row(window, cx)
                });
            });
        let undo_owner = owner.clone();
        let undo = div()
            .id("dock-grid-undo")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Undo")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                undo_owner.update(app, |workspace, cx| workspace.undo_grid_changes(cx));
            });
        let preview_owner = owner.clone();
        let preview = div()
            .id("dock-grid-preview-sql")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Preview SQL")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                preview_owner.update(app, |workspace, cx| workspace.preview_grid_changes(cx));
            });
        let commit_owner = owner.clone();
        let commit = div()
            .id("dock-grid-commit")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x315cba))
            .text_xs()
            .cursor_pointer()
            .child("Commit changes")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                commit_owner.update(app, |workspace, cx| workspace.commit_grid_changes(cx));
            });
        let discard_owner = owner.clone();
        let discard = div()
            .id("dock-grid-discard")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Discard drafts")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                discard_owner.update(app, |workspace, cx| workspace.clear_grid_changes(cx));
            });
        let truncate_owner = owner.clone();
        let truncate = div()
            .id("dock-grid-truncate-table")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x7a3e32))
            .text_xs()
            .cursor_pointer()
            .child("Truncate table")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                truncate_owner.update(app, |workspace, cx| {
                    workspace.execute_table_action(false, cx)
                });
            });
        let drop_owner = owner.clone();
        let drop_table = div()
            .id("dock-grid-drop-table")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x7a3e32))
            .text_xs()
            .cursor_pointer()
            .child("Drop table")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                drop_owner.update(app, |workspace, cx| {
                    workspace.execute_table_action(true, cx)
                });
            });
        let import_owner = owner.clone();
        let import_button = div()
            .id("dock-grid-import")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Import CSV / JSON")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                let receiver = app.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Import data into selected table".into()),
                });
                let _ = import_owner.update(app, |_, cx| {
                    cx.spawn(async move |this, cx| match receiver.await {
                        Ok(Ok(Some(paths))) => {
                            if let Some(path) = paths.into_iter().next() {
                                let _ = this.update(cx, |workspace, cx| {
                                    workspace.load_import_preview(path, cx)
                                });
                            }
                        }
                        Ok(Err(error)) => {
                            let _ = this.update(cx, |workspace, cx| {
                                *workspace.notice.lock().unwrap() =
                                    format!("Could not open data file picker: {error}");
                                cx.notify();
                            });
                        }
                        Err(error) => {
                            let _ = this.update(cx, |workspace, cx| {
                                *workspace.notice.lock().unwrap() =
                                    format!("Data file picker failed: {error}");
                                cx.notify();
                            });
                        }
                        Ok(Ok(None)) => {}
                    })
                    .detach()
                });
            });
        let restore_owner = owner.clone();
        let restore_button = div()
            .id("dock-grid-restore-sql")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Restore SQL")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                let receiver = app.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Restore SQL dump".into()),
                });
                let _ = restore_owner.update(app, |_, cx| {
                    cx.spawn(async move |this, cx| match receiver.await {
                        Ok(Ok(Some(paths))) => {
                            if let Some(path) = paths.into_iter().next() {
                                let _ = this.update(cx, |workspace, cx| {
                                    workspace.restore_sql_file(path, cx)
                                });
                            }
                        }
                        Ok(Err(error)) => {
                            let _ = this.update(cx, |workspace, cx| {
                                *workspace.notice.lock().unwrap() =
                                    format!("Could not open SQL file picker: {error}");
                                cx.notify();
                            });
                        }
                        Err(error) => {
                            let _ = this.update(cx, |workspace, cx| {
                                *workspace.notice.lock().unwrap() =
                                    format!("SQL file picker failed: {error}");
                                cx.notify();
                            });
                        }
                        Ok(Ok(None)) => {}
                    })
                    .detach()
                });
            });
        let create_import_owner = owner.clone();
        let import_new_table = div()
            .id("dock-grid-import-new-table")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Import as new table")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                let receiver = app.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Create table from CSV / JSON sample".into()),
                });
                let _ = create_import_owner.update(app, |_, cx| {
                    cx.spawn(async move |this, cx| match receiver.await {
                        Ok(Ok(Some(paths))) => {
                            if let Some(path) = paths.into_iter().next() {
                                let _ = this.update(cx, |workspace, cx| {
                                    workspace.create_import_table(path, cx)
                                });
                            }
                        }
                        Ok(Err(error)) => {
                            let _ = this.update(cx, |workspace, cx| {
                                *workspace.notice.lock().unwrap() =
                                    format!("Could not open data file picker: {error}");
                                cx.notify();
                            });
                        }
                        Err(error) => {
                            let _ = this.update(cx, |workspace, cx| {
                                *workspace.notice.lock().unwrap() =
                                    format!("Data file picker failed: {error}");
                                cx.notify();
                            });
                        }
                        Ok(Ok(None)) => {}
                    })
                    .detach()
                });
            });
        let ddl_designer = self.render_ddl_designer_dock(cx);
        let import_preview = self
            .render_import_preview_dock(cx)
            .map(IntoElement::into_any_element)
            .unwrap_or_else(|| div().h(px(0.)).into_any_element());
        let table = self
            .selected_table
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| "Data Grid".into());
        let results = self.render_results(viewport_width, cx);
        let copy_table = if self.grid_query {
            self.selected_table.lock().unwrap().clone()
        } else {
            None
        }
        .unwrap_or_else(|| "exported_data".into());
        let copy_kind = self
            .active
            .as_ref()
            .map(|active| active.config.kind.clone())
            .unwrap_or(DatabaseKind::Sqlite);
        let copy_schema = self
            .grid_query
            .then(|| self.schema.lock().unwrap().clone())
            .flatten();
        let copy_namespace = self.active.as_ref().and_then(|active| {
            (active.config.kind == DatabaseKind::Postgres)
                .then(|| active.config.schema.clone())
                .flatten()
        });
        let copy_buttons = [
            ("tsv", "Copy TSV"),
            ("csv", "Copy CSV"),
            ("json", "Copy JSON"),
            ("markdown", "Copy Markdown"),
            ("sql", "Copy SQL"),
        ]
        .map(|(format, label)| {
            let copy_owner = owner.clone();
            let kind = copy_kind.clone();
            let table = copy_table.clone();
            let schema = copy_schema.clone();
            let namespace = copy_namespace.clone();
            let notice = self.notice.clone();
            div()
                .id(format!("dock-copy-grid-{format}"))
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x252a33))
                .text_xs()
                .cursor_pointer()
                .child(label)
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    // Selected ranges can be large; clone their values only on explicit copy.
                    match copy_owner.update(app, |workspace, _| workspace.selected_rows_for_copy())
                    {
                        Some((columns, rows)) => {
                            let copied = if table == "exported_data" {
                                format_rows_copy(format, &columns, &rows, &kind)
                            } else {
                                format_rows_copy_into_with_schema(
                                    format,
                                    &columns,
                                    &rows,
                                    &kind,
                                    &table,
                                    namespace.as_deref(),
                                    schema.as_ref(),
                                )
                            };
                            match copied {
                                Ok(text) => {
                                    app.write_to_clipboard(text.into());
                                    let row_count = rows.len();
                                    let _ = copy_owner.update(app, |_, cx| {
                                        *notice.lock().unwrap() =
                                            format!("{row_count} selected rows copied as {format}");
                                        cx.notify();
                                    });
                                }
                                Err(error) => {
                                    let _ = copy_owner.update(app, |_, cx| {
                                        *notice.lock().unwrap() = format!("Copy failed: {error}");
                                        cx.notify();
                                    });
                                }
                            }
                        }
                        None => {
                            let _ = copy_owner.update(app, |_, cx| {
                                *notice.lock().unwrap() =
                                    "Select one or more result cells first".into();
                                cx.notify();
                            });
                        }
                    }
                })
        });
        let condition_columns = self
            .results
            .lock()
            .unwrap()
            .get(self.selected_result)
            .map(|result| {
                result
                    .columns
                    .iter()
                    .map(|column| column.name.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let condition_column = self
            .condition_column
            .as_ref()
            .filter(|name| condition_columns.contains(name))
            .cloned()
            .or_else(|| condition_columns.first().cloned())
            .unwrap_or_else(|| "Column".into());
        let column_owner = owner.clone();
        let choose_column = div()
            .id("dock-grid-condition-column")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child(format!("{condition_column} ▾"))
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                column_owner.update(app, |workspace, cx| {
                    let columns = workspace
                        .results
                        .lock()
                        .unwrap()
                        .get(workspace.selected_result)
                        .map(|result| {
                            result
                                .columns
                                .iter()
                                .map(|column| column.name.clone())
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    if !columns.is_empty() {
                        let next = workspace
                            .condition_column
                            .as_ref()
                            .and_then(|current| columns.iter().position(|column| column == current))
                            .map(|index| (index + 1) % columns.len())
                            .unwrap_or(0);
                        workspace.condition_column = Some(columns[next].clone());
                    }
                    cx.notify();
                });
            });
        let operator = [
            "=",
            "!=",
            ">",
            "<",
            ">=",
            "<=",
            "LIKE",
            "IN",
            "IS NULL",
            "IS NOT NULL",
        ][self.condition_operator % 10];
        let operator_owner = owner.clone();
        let choose_operator = div()
            .id("dock-grid-condition-operator")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child(format!("{operator} ▾"))
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                operator_owner.update(app, |workspace, cx| {
                    workspace.condition_operator = (workspace.condition_operator + 1) % 10;
                    cx.notify();
                });
            });
        let condition_input = self
            .condition_value_input
            .as_ref()
            .map(Input::new)
            .map(|input| input.into_any_element())
            .unwrap_or_else(|| div().into_any_element());
        let add_condition_owner = owner.clone();
        let add_condition = div()
            .id("dock-grid-add-condition")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x315cba))
            .text_xs()
            .cursor_pointer()
            .child("Add AND")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                add_condition_owner.update(app, |workspace, cx| workspace.add_visual_condition(cx));
            });
        let clear_condition_owner = owner.clone();
        let clear_conditions = div()
            .id("dock-grid-clear-conditions")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child(format!("Clear ({})", self.visual_conditions.len()))
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                clear_condition_owner.update(app, |workspace, cx| {
                    if workspace.is_running
                        || workspace.is_importing
                        || workspace.export_cancel.is_some()
                        || workspace.has_grid_drafts()
                    {
                        *workspace.notice.lock().unwrap() =
                            "Finish the current operation and commit or discard grid changes before filtering"
                                .into();
                        cx.notify();
                        return;
                    }
                    workspace.visual_conditions.clear();
                    workspace.page_offset = 0;
                    workspace.grid_total_rows = None;
                    workspace.apply_filter(cx);
                });
            });
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_sm().font_semibold().child(table))
                    .child(div().w(px(240.)).h(px(30.)).child(filter))
                    .child(apply)
                    .child(previous)
                    .child(next)
                    .children(page_sizes)
                    .child(estimate_button),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .children(result_exports)
                    .children(table_exports)
                    .child(table_xlsx),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(dump_mode_button)
                    .child(dump_database),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(choose_column)
                    .child(choose_operator)
                    .child(div().w(px(180.)).h(px(28.)).child(condition_input))
                    .child(add_condition)
                    .child(clear_conditions),
            )
            .child(div().text_xs().text_color(theme_rgb(0x9ca3af)).child(
                if self.visual_conditions.is_empty() {
                    "No visual conditions".to_owned()
                } else {
                    self.visual_conditions.join(" AND ")
                },
            ))
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(add_row)
                    .child(delete_row)
                    .child(stage_cell)
                    .child(restore_cell)
                    .child(cancel_cell)
                    .child(duplicate_row)
                    .child(undo)
                    .child(preview)
                    .child(commit)
                    .child(discard),
            )
            .child(div().flex().gap_1().children([
                truncate,
                drop_table,
                import_button,
                import_new_table,
                restore_button,
            ]))
            .child(div().flex().gap_1().children(copy_buttons))
            .child(ddl_designer)
            .child(import_preview)
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_hidden()
                    .child(results),
            )
    }

    fn selected_rows_for_copy(&self) -> Option<(Vec<String>, Vec<Vec<DbValue>>)> {
        let selected_row = self.selected_row.lock().unwrap().clone();
        let range = *self.selected_grid_range.lock().unwrap();
        let selected = range.and_then(|(start, end, col_start, col_end)| {
            let results = self.results.lock().unwrap();
            let result = results.get(self.selected_result.min(results.len().saturating_sub(1)))?;
            let offset = self.page_offset as usize;
            let first = start.saturating_sub(offset);
            let last = end
                .saturating_sub(offset)
                .min(result.rows.len().saturating_sub(1));
            let first_column = col_start.min(col_end);
            let last_column = col_start
                .max(col_end)
                .min(result.columns.len().saturating_sub(1));
            if first >= result.rows.len() || first > last || first_column > last_column {
                return None;
            }
            let visible_columns = (first_column..=last_column)
                .filter(|index| !self.hidden_columns.contains(&result.columns[*index].name))
                .collect::<Vec<_>>();
            if visible_columns.is_empty() {
                return None;
            }
            let rows = (first..=last)
                .filter_map(|local| {
                    let absolute = offset.saturating_add(local);
                    if self.staged_row_deletions.contains_key(&absolute) {
                        return None;
                    }
                    let values = self
                        .staged_row_edits
                        .get(&absolute)
                        .map(|staged| staged.updated.clone())
                        .unwrap_or_else(|| result.rows[local].clone());
                    Some(
                        visible_columns
                            .iter()
                            .filter_map(|column| values.get(*column).cloned())
                            .collect::<Vec<_>>(),
                    )
                })
                .collect::<Vec<_>>();
            (!rows.is_empty()).then(|| {
                (
                    visible_columns
                        .iter()
                        .map(|index| result.columns[*index].name.clone())
                        .collect(),
                    rows,
                )
            })
        });
        selected.or_else(|| selected_row.map(|(columns, row)| (columns, vec![row])))
    }

    fn render_import_preview_dock(&self, cx: &mut Context<Self>) -> Option<Div> {
        let preview = self.import_preview.clone()?;
        let owner = cx.entity();
        let sql_server = self
            .active
            .as_ref()
            .is_some_and(|active| active.config.kind == DatabaseKind::SqlServer);
        let strategy = match (sql_server, self.import_conflict) {
            (_, import::ConflictStrategy::Abort) => "Abort on conflict",
            (true, import::ConflictStrategy::Ignore) => "Ignore PK conflicts",
            (true, import::ConflictStrategy::Replace) => "Replace PK conflicts",
            (false, import::ConflictStrategy::Ignore) => "Ignore conflicts",
            (false, import::ConflictStrategy::Replace) => "Replace conflicts",
        };
        let strategy_owner = owner.clone();
        let strategy_button = div()
            .id("dock-import-conflict")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child(strategy)
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                strategy_owner.update(app, |workspace, cx| {
                    workspace.import_conflict = match workspace.import_conflict {
                        import::ConflictStrategy::Abort => import::ConflictStrategy::Ignore,
                        import::ConflictStrategy::Ignore => import::ConflictStrategy::Replace,
                        import::ConflictStrategy::Replace => import::ConflictStrategy::Abort,
                    };
                    cx.notify();
                });
            });
        let encoding_owner = owner.clone();
        let encoding = match self.import_encoding {
            import::TextEncoding::Utf8 => "UTF-8",
            import::TextEncoding::Gbk => "GBK",
        };
        let encoding_button = div()
            .id("dock-import-encoding")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child(format!("Encoding: {encoding}"))
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                encoding_owner.update(app, |workspace, cx| {
                    workspace.import_encoding = match workspace.import_encoding {
                        import::TextEncoding::Utf8 => import::TextEncoding::Gbk,
                        import::TextEncoding::Gbk => import::TextEncoding::Utf8,
                    };
                    let path = workspace
                        .import_preview
                        .as_ref()
                        .map(|preview| preview.path.clone());
                    if let Some(path) = path {
                        workspace.import_preview = None;
                        workspace.load_import_preview(path, cx);
                    }
                });
            });
        let target_columns = preview
            .schema
            .columns
            .iter()
            .map(|column| column.name.clone())
            .collect::<Vec<_>>();
        let mapping_controls =
            preview
                .source_data
                .columns
                .iter()
                .enumerate()
                .map(|(source_index, source_column)| {
                    let owner = owner.clone();
                    let columns = target_columns.clone();
                    let mapping = preview
                        .mapping
                        .get(source_index)
                        .and_then(Clone::clone)
                        .unwrap_or_else(|| "Skip".into());
                    div()
                        .id(format!("dock-import-map-{source_index}"))
                        .py_1()
                        .text_xs()
                        .text_color(theme_rgb(0xb6c0d1))
                        .cursor_pointer()
                        .child(format!("{source_column} → {mapping}"))
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            owner.update(app, |workspace, cx| {
                                let Some(preview) = &mut workspace.import_preview else {
                                    return;
                                };
                                let current = preview.mapping[source_index]
                                    .as_ref()
                                    .and_then(|name| {
                                        columns.iter().position(|column| column == name)
                                    })
                                    .unwrap_or(columns.len());
                                let next = (current + 1) % (columns.len() + 1);
                                let selected = columns.get(next).cloned();
                                if let Some(target) = &selected {
                                    for (index, item) in preview.mapping.iter_mut().enumerate() {
                                        if index != source_index && item.as_ref() == Some(target) {
                                            *item = None;
                                        }
                                    }
                                }
                                preview.mapping[source_index] = selected;
                                cx.notify();
                            });
                        })
                });
        let mapped = preview
            .mapping
            .iter()
            .filter(|mapping| mapping.is_some())
            .count();
        let commit_owner = owner.clone();
        let commit = div()
            .id("dock-import-commit")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x315cba))
            .text_xs()
            .cursor_pointer()
            .child(format!("Import {} rows", preview.source_data.rows.len()))
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                commit_owner.update(app, |workspace, cx| workspace.commit_import(cx));
            });
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .rounded_md()
                .bg(theme_rgb(0x20242c))
                .child(div().text_xs().font_semibold().child("Import Preview"))
                .child(div().text_xs().child(format!(
                        "{} → {} · {} rows",
                        preview
                            .path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy(),
                        preview.table,
                        preview.source_data.rows.len()
                    )))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme_rgb(0x9ca3af))
                        .child(format!(
                            "{mapped} of {} columns mapped · click a row to change it",
                            preview.source_data.columns.len()
                        )),
                )
                .children(mapping_controls)
                .children(preview.source_data.rows.iter().take(4).map(|row| {
                    div().text_xs().text_color(theme_rgb(0x9ca3af)).child(
                        row.iter()
                            .map(DbValue::display)
                            .collect::<Vec<_>>()
                            .join(" · "),
                    )
                }))
                .child(
                    div()
                        .flex()
                        .gap_1()
                        .child(encoding_button)
                        .child(strategy_button)
                        .child(commit),
                ),
        )
    }

    fn render_ddl_designer_dock(&self, cx: &mut Context<Self>) -> Div {
        let owner = cx.entity();
        if !self.ddl_draft_open {
            let new_owner = owner.clone();
            let new_table = div()
                .id("dock-ddl-new-table")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x252a33))
                .text_xs()
                .cursor_pointer()
                .child("Design new table")
                .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                    new_owner.update(app, |workspace, cx| {
                        workspace.open_ddl_designer(true, window, cx)
                    });
                });
            let edit_owner = owner;
            let edit_table = div()
                .id("dock-ddl-edit-table")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x252a33))
                .text_xs()
                .cursor_pointer()
                .child("Design table change")
                .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                    edit_owner.update(app, |workspace, cx| {
                        workspace.open_ddl_designer(false, window, cx)
                    });
                });
            return div().flex().gap_1().child(new_table).child(edit_table);
        }
        let table_input = self
            .ddl_table_input
            .as_ref()
            .map(Input::new)
            .map(|input| input.into_any_element())
            .unwrap_or_else(|| div().into_any_element());
        let column_input = self
            .ddl_column_input
            .as_ref()
            .map(Input::new)
            .map(|input| input.into_any_element())
            .unwrap_or_else(|| div().into_any_element());
        let index_input = self
            .ddl_index_input
            .as_ref()
            .map(Input::new)
            .map(|input| input.into_any_element())
            .unwrap_or_else(|| div().into_any_element());
        let ddl_target = self
            .ddl_table_input
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        let (ddl_schema_columns, ddl_schema_indexes) = if self.ddl_new_table {
            (Vec::new(), Vec::new())
        } else {
            self.schema
                .lock()
                .unwrap()
                .as_ref()
                .filter(|schema| schema.name == ddl_target)
                .map(|schema| {
                    (
                        schema
                            .columns
                            .iter()
                            .map(|column| column.name.clone())
                            .collect::<Vec<_>>(),
                        schema
                            .indexes
                            .iter()
                            .map(|index| index.name.clone())
                            .collect::<Vec<_>>(),
                    )
                })
                .unwrap_or_default()
        };
        let drop_column_controls = ddl_schema_columns
            .into_iter()
            .map(|column| {
                let owner = owner.clone();
                let marked = self.ddl_drop_columns.contains(&column);
                div()
                    .id(format!("dock-ddl-drop-column-{column}"))
                    .px_1()
                    .py_1()
                    .rounded_sm()
                    .bg(if marked {
                        theme_rgb(0x7a3e32)
                    } else {
                        theme_rgb(0x252a33)
                    })
                    .text_xs()
                    .cursor_pointer()
                    .child(if marked {
                        format!("Keep column: {column}")
                    } else {
                        format!("Stage drop: {column}")
                    })
                    .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                        owner.update(app, |workspace, cx| {
                            if let Some(index) = workspace
                                .ddl_drop_columns
                                .iter()
                                .position(|name| name == &column)
                            {
                                workspace.ddl_drop_columns.remove(index);
                            } else {
                                workspace.ddl_drop_columns.push(column.clone());
                            }
                            cx.notify();
                        });
                    })
            })
            .collect::<Vec<_>>();
        let drop_index_controls = ddl_schema_indexes
            .into_iter()
            .map(|index| {
                let owner = owner.clone();
                let marked = self.ddl_drop_indexes.contains(&index);
                div()
                    .id(format!("dock-ddl-drop-index-{index}"))
                    .px_1()
                    .py_1()
                    .rounded_sm()
                    .bg(if marked {
                        theme_rgb(0x7a3e32)
                    } else {
                        theme_rgb(0x252a33)
                    })
                    .text_xs()
                    .cursor_pointer()
                    .child(if marked {
                        format!("Keep index: {index}")
                    } else {
                        format!("Stage drop index: {index}")
                    })
                    .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                        owner.update(app, |workspace, cx| {
                            if let Some(position) = workspace
                                .ddl_drop_indexes
                                .iter()
                                .position(|name| name == &index)
                            {
                                workspace.ddl_drop_indexes.remove(position);
                            } else {
                                workspace.ddl_drop_indexes.push(index.clone());
                            }
                            cx.notify();
                        });
                    })
            })
            .collect::<Vec<_>>();
        let add_owner = owner.clone();
        let add_column = div()
            .id("dock-ddl-add-column")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Add column / change")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                add_owner.update(app, |workspace, cx| {
                    if workspace.ddl_new_table {
                        workspace.add_ddl_column(cx)
                    } else {
                        workspace.add_ddl_column_change(cx)
                    }
                });
            });
        let index_owner = owner.clone();
        let add_index = div()
            .id("dock-ddl-add-index")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Add index draft")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                index_owner.update(app, |workspace, cx| workspace.add_ddl_index(cx));
            });
        let apply_owner = owner.clone();
        let apply = div()
            .id("dock-ddl-apply")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x315cba))
            .text_xs()
            .cursor_pointer()
            .child("Preview / apply DDL")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                apply_owner.update(app, |workspace, cx| workspace.apply_ddl_draft(cx));
            });
        let cancel_owner = owner;
        let cancel = div()
            .id("dock-ddl-cancel")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x7a3e32))
            .text_xs()
            .cursor_pointer()
            .child("Cancel draft")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                cancel_owner.update(app, |workspace, cx| {
                    workspace.ddl_draft_open = false;
                    workspace.ddl_pending_sql = None;
                    cx.notify();
                });
            });
        let preview = self
            .ddl_preview(cx)
            .unwrap_or_else(|| "Complete table and column fields to generate SQL".into());
        div()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .rounded_md()
            .bg(theme_rgb(0x20242c))
            .child(
                div()
                    .text_xs()
                    .font_semibold()
                    .child(if self.ddl_new_table {
                        "New table draft"
                    } else {
                        "Table alteration draft"
                    }),
            )
            .child(div().text_xs().child("Table name"))
            .child(div().h(px(28.)).child(table_input))
            .child(div().text_xs().child(if self.ddl_new_table {
                "Column: name TYPE [NOT NULL] [DEFAULT literal] [PRIMARY KEY] [UNIQUE]"
            } else {
                "Change: RENAME old TO new · TYPE column TYPE · NULLABLE column yes|no · DEFAULT column literal · DROP DEFAULT column"
            }))
            .child(div().h(px(28.)).child(column_input))
            .child(add_column)
            .child(div().text_xs().child("Index: name (column1, column2)"))
            .child(div().h(px(28.)).child(index_input))
            .child(add_index)
            .children(drop_column_controls)
            .children(drop_index_controls)
            .children(self.ddl_columns.iter().map(|column| {
                div()
                    .text_xs()
                    .text_color(theme_rgb(0xb6c0d1))
                    .child(format!("+ {column}"))
            }))
            .children(self.ddl_column_changes.iter().map(|change| {
                let description = match change {
                    DdlColumnChange::Rename { old_name, new_name } => {
                        format!("Rename {old_name} → {new_name}")
                    }
                    DdlColumnChange::Type { name, data_type } => {
                        format!("Change {name} type → {data_type}")
                    }
                    DdlColumnChange::Nullable { name, nullable } => {
                        format!("Set {name} {}", if *nullable { "nullable" } else { "not nullable" })
                    }
                    DdlColumnChange::Default { name, value } => format!(
                        "Set {name} default → {}",
                        value.as_deref().unwrap_or("(none)")
                    ),
                };
                div()
                    .text_xs()
                    .text_color(theme_rgb(0xb6c0d1))
                    .child(description)
            }))
            .children(self.ddl_indexes.iter().map(|(name, columns, unique)| {
                div()
                    .text_xs()
                    .text_color(theme_rgb(0xb6c0d1))
                    .child(format!(
                        "+ {}index {name} ({})",
                        if *unique { "UNIQUE " } else { "" },
                        columns.join(", ")
                    ))
            }))
            .children(self.ddl_drop_columns.iter().map(|column| {
                div()
                    .text_xs()
                    .text_color(theme_rgb(0xe58c7f))
                    .child(format!("− column {column}"))
            }))
            .children(self.ddl_drop_indexes.iter().map(|index| {
                div()
                    .text_xs()
                    .text_color(theme_rgb(0xe58c7f))
                    .child(format!("− index {index}"))
            }))
            .child(
                div()
                    .max_h(px(100.))
                    .overflow_hidden()
                    .text_xs()
                    .font_family("monospace")
                    .child(preview),
            )
            .child(div().flex().gap_1().child(apply).child(cancel))
    }

    fn select_center_view(&mut self, view: u8, window: &mut Window, cx: &mut Context<Self>) {
        let Some(area) = self.dock_area.clone() else {
            return;
        };
        let panel_id = match view {
            0 => self
                .query_tabs
                .get(self.active_tab_index)
                .map(|tab| PanelId::from(tab.panel.entity_id())),
            1 => self
                .data_grid_panel
                .as_ref()
                .map(|panel| PanelId::from(panel.entity_id())),
            _ => self
                .structure_dock_panel
                .as_ref()
                .map(|panel| PanelId::from(panel.entity_id())),
        };
        let Some(panel_id) = panel_id else { return };
        window.defer(cx, move |window, app| {
            area.update(app, |area, cx| area.select_panel(panel_id, window, cx));
        });
    }

    fn render_structure_dock(&self, cx: &mut Context<Self>) -> Div {
        if self.structure_tab == 4 {
            let diagram = self.er_diagram.lock().unwrap().clone();
            let owner = cx.entity();
            let generate = div()
                .id("structure-generate-er-diagram")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x315cba))
                .text_xs()
                .cursor_pointer()
                .child("Generate / refresh")
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    let _ = owner.update(app, |workspace, cx| workspace.generate_er_diagram(cx));
                });
            let body = if let Some(diagram) = diagram {
                let entities = diagram.tables.into_iter().map(|table| {
                    let table_name = table.name.clone();
                    let entity_owner = cx.entity();
                    div().flex().flex_col().gap_1().p_2().m_1().w(px(230.))
                        .border_1().border_color(theme_rgb(0x35404d)).rounded_md().bg(theme_rgb(0x1a2028))
                        .child(div().flex().justify_between().items_center()
                            .child(div().text_sm().font_semibold().child(table.name.clone()))
                            .child(div().id(format!("erd-open-{}", table.name)).text_xs().text_color(theme_rgb(0x74a7ff)).cursor_pointer().child("Open")
                                .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                                    let _ = entity_owner.update(app, |workspace, cx| workspace.open_sidebar_table(&table_name, true, window, cx));
                                })))
                        .children(table.columns.into_iter().filter(|column| column.primary_key || table.foreign_keys.iter().any(|fk| fk.column == column.name)).map(|column| {
                            div().text_xs().text_color(theme_rgb(0xb6c0d1)).child(format!("{} {}{}", column.name, column.data_type, if column.primary_key { " · PK" } else { "" }))
                        }))
                });
                let relationships = diagram.relationships.into_iter().map(|relation| {
                    let from_table = relation.from_table.clone();
                    let from_owner = cx.entity();
                    let to_table = relation.to_table.clone();
                    let to_owner = cx.entity();
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .child(
                            div()
                                .id(format!(
                                    "erd-source-{}-{}",
                                    relation.from_table, relation.from_column
                                ))
                                .text_color(theme_rgb(0x74a7ff))
                                .cursor_pointer()
                                .child(format!("{}.{}", relation.from_table, relation.from_column))
                                .on_click(
                                    move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                                        let _ = from_owner.update(app, |workspace, cx| {
                                            workspace.open_sidebar_table(
                                                &from_table,
                                                true,
                                                window,
                                                cx,
                                            )
                                        });
                                    },
                                ),
                        )
                        .child(div().text_color(theme_rgb(0x8fb4ff)).child("──▶"))
                        .child(
                            div()
                                .id(format!(
                                    "erd-target-{}-{}",
                                    relation.to_table, relation.to_column
                                ))
                                .text_color(theme_rgb(0x74a7ff))
                                .cursor_pointer()
                                .child(format!("{}.{}", relation.to_table, relation.to_column))
                                .on_click(
                                    move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                                        let _ = to_owner.update(app, |workspace, cx| {
                                            workspace
                                                .open_sidebar_table(&to_table, true, window, cx)
                                        });
                                    },
                                ),
                        )
                });
                div().flex().flex_col().gap_2()
                    .child(div().text_xs().text_color(theme_rgb(0x9ca3af)).child("Tables are listed as entity cards; arrows follow declared foreign keys. Click either column endpoint or Open to browse its table."))
                    .child(div().flex().flex_wrap().children(entities))
                    .child(div().flex().flex_col().gap_1().mt_2().children(relationships))
            } else {
                div().text_sm().text_color(theme_rgb(0x9ca3af)).child("Generate an ER diagram from the active database's tables and declared foreign keys.")
            };
            return div()
                .size_full()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().text_sm().font_semibold().child("ER Diagram"))
                        .child(generate),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_y_scrollbar()
                        .child(body),
                );
        }
        let Some(schema) = self.schema.lock().unwrap().clone() else {
            let owner = cx.entity();
            let generate = div()
                .id("structure-generate-er-diagram-empty")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x315cba))
                .text_xs()
                .cursor_pointer()
                .child("Generate ER Diagram")
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    let _ = owner.update(app, |workspace, cx| {
                        workspace.structure_tab = 4;
                        workspace.generate_er_diagram(cx);
                    });
                });
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_start()
                .gap_2()
                .p_4()
                .text_sm()
                .text_color(theme_rgb(0x9ca3af))
                .child("Choose a table and load its structure, or generate a database ER diagram.")
                .child(generate);
        };
        let ddl = schema.ddl.clone();
        let copy_owner = cx.entity();
        let copy_ddl = div()
            .id("dock-structure-copy-ddl")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Copy CREATE TABLE")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                app.write_to_clipboard(ddl.clone().into());
                copy_owner.update(app, |workspace, cx| {
                    *workspace.notice.lock().unwrap() = "CREATE TABLE DDL copied".into();
                    cx.notify();
                });
            });
        let can_compare_schemas = !self.selected_table_is_view
            && self.selected_table.lock().unwrap().is_some()
            && self
                .active
                .as_ref()
                .is_some_and(|active| match &active.config.kind {
                    DatabaseKind::Postgres => self.schemas.len() >= 2,
                    DatabaseKind::Mysql => self.databases.len() >= 2,
                    DatabaseKind::Sqlite => false,
                    DatabaseKind::Clickhouse => false,
                    DatabaseKind::Redis | DatabaseKind::SqlServer | DatabaseKind::MongoDb => false,
                });
        let compare_owner = cx.entity();
        let compare_schemas = div()
            .id("dock-structure-compare-schemas")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x315cba))
            .text_xs()
            .cursor_pointer()
            .child("Compare across schemas / databases")
            .when(!can_compare_schemas, |button| button.opacity(0.45))
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                let _ = compare_owner.update(app, |workspace, cx| {
                    workspace.compare_table_across_schemas(cx)
                });
            });
        let schema_diffs = self.schema_diffs.lock().unwrap().clone();
        let diff_panel = schema_diffs
            .map(|diffs| {
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_2()
                    .border_1()
                    .border_color(theme_rgb(0x35404d))
                    .bg(theme_rgb(0x1a2028))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme_rgb(0x9ca3af))
                                .child("Review the preview before applying it. Destructive drops, primary-key changes, and foreign-key changes are left for manual review."),
                        )
                    .children(diffs.into_iter().map(|diff| {
                        let sync_sql = diff.sync_sql.clone();
                        let has_sync_sql = !sync_sql.is_empty();
                        let clipboard_sql = sync_sql.clone();
                        let copy_owner = cx.entity();
                        let apply_sql = sync_sql.clone();
                        let apply_owner = cx.entity();
                        let apply_sync = div()
                            .id(format!("schema-diff-apply-{}", diff.target_schema))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(theme_rgb(0x315cba))
                            .text_xs()
                            .cursor_pointer()
                            .child("Apply sync SQL")
                            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                                let _ = apply_owner.update(app, |workspace, cx| {
                                    workspace.run_query(cx, false, Some(apply_sql.clone()));
                                });
                            });
                        let copy_sync = div()
                            .id(format!("schema-diff-copy-{}", diff.target_schema))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(theme_rgb(0x252a33))
                            .text_xs()
                            .cursor_pointer()
                            .child("Copy sync SQL preview")
                            .when(!has_sync_sql, |button| button.opacity(0.45))
                            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                                if clipboard_sql.is_empty() {
                                    return;
                                }
                                app.write_to_clipboard(clipboard_sql.clone().into());
                                let _ = copy_owner.update(app, |workspace, cx| {
                                    *workspace.notice.lock().unwrap() =
                                        "Schema sync SQL preview copied".into();
                                    cx.notify();
                                });
                            });
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_sm().font_semibold().child(format!(
                                "{}.{} → {}",
                                diff.source_schema, diff.table, diff.target_schema
                            )))
                            .children(diff.changes.iter().map(|change| {
                                div()
                                    .text_xs()
                                    .text_color(theme_rgb(0xd5dbe5))
                                    .child(change.clone())
                            }))
                            .when(has_sync_sql, |panel| {
                                panel
                                    .child(div().flex().gap_1().child(copy_sync).child(apply_sync))
                                    .child(
                                        div()
                                            .max_h(px(160.))
                                            .overflow_y_scrollbar()
                                            .text_xs()
                                            .font_family("monospace")
                                            .text_color(theme_rgb(0xb6c0d1))
                                            .child(sync_sql),
                                    )
                            })
                    }))
            })
            .unwrap_or_else(|| div().h(px(0.)));
        let tabs = ["Columns", "Indexes", "Foreign keys", "DDL", "ER Diagram"]
            .into_iter()
            .enumerate()
            .map(|(index, label)| {
                let owner = cx.entity();
                div()
                    .id(format!("dock-structure-tab-{index}"))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .text_xs()
                    .cursor_pointer()
                    .bg(if self.structure_tab == index {
                        theme_rgb(0x315cba)
                    } else {
                        theme_rgb(0x252a33)
                    })
                    .child(label)
                    .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                        owner.update(app, |workspace, cx| {
                            workspace.structure_tab = index;
                            cx.notify();
                        });
                    })
            });
        let content = match self.structure_tab {
            0 => div()
                .children(schema.columns.iter().map(|column| {
                    div()
                        .py_1()
                        .text_xs()
                        .text_color(theme_rgb(0xb6c0d1))
                        .child(format!(
                            "{} {}{}{}{}{}{}",
                            column.name,
                            column.data_type,
                            if column.primary_key { " · PK" } else { "" },
                            if column.nullable {
                                " · NULL"
                            } else {
                                " · NOT NULL"
                            },
                            column
                                .default_value
                                .as_ref()
                                .map(|value| format!(" · DEFAULT {value}"))
                                .unwrap_or_default(),
                            if column.extra.is_empty() {
                                String::new()
                            } else {
                                format!(" · {}", column.extra)
                            },
                            column
                                .comment
                                .as_ref()
                                .filter(|comment| !comment.is_empty())
                                .map(|comment| format!(" · {comment}"))
                                .unwrap_or_default()
                        ))
                }))
                .into_any_element(),
            1 => div()
                .children(schema.indexes.iter().map(|index| {
                    div()
                        .py_1()
                        .text_xs()
                        .text_color(theme_rgb(0xb6c0d1))
                        .child(format!(
                            "{} · {} · {} · {}",
                            index.name,
                            if index.unique { "UNIQUE" } else { "INDEX" },
                            index.index_type,
                            index.columns.join(", ")
                        ))
                }))
                .into_any_element(),
            2 => div()
                .children(schema.foreign_keys.iter().map(|fk| {
                    div()
                        .py_1()
                        .text_xs()
                        .text_color(theme_rgb(0xb6c0d1))
                        .child(format!(
                            "{}: {} → {}.{} · UPDATE {} · DELETE {}",
                            fk.name,
                            fk.column,
                            fk.referenced_schema
                                .as_ref()
                                .map(|schema| format!("{schema}.{}", fk.referenced_table))
                                .unwrap_or_else(|| fk.referenced_table.clone()),
                            fk.referenced_column,
                            fk.on_update,
                            fk.on_delete
                        ))
                }))
                .into_any_element(),
            _ => div()
                .flex_1()
                .overflow_y_scrollbar()
                .text_xs()
                .font_family("monospace")
                .child(schema.ddl)
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(div().text_sm().font_semibold().child(schema.name))
                    .child(compare_schemas),
            )
            .child(div().flex().gap_1().children(tabs))
            .child(diff_panel)
            .when(self.structure_tab == 3, |panel| panel.child(copy_ddl))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scrollbar()
                    .child(content),
            )
    }

    fn render_find_replace_dock(&self, cx: &mut Context<Self>) -> Div {
        if !self.find_replace_open {
            return div().h(px(0.));
        }
        let owner = cx.entity();
        let find_input = self
            .find_input
            .as_ref()
            .map(Input::new)
            .map(|input| input.into_any_element())
            .unwrap_or_else(|| div().into_any_element());
        let replace_input = self
            .replace_input
            .as_ref()
            .map(Input::new)
            .map(|input| input.into_any_element())
            .unwrap_or_else(|| div().into_any_element());
        let next_owner = owner.clone();
        let next = div()
            .id("dock-find-next")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Find next")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                next_owner.update(app, |workspace, cx| workspace.find_next(window, cx));
            });
        let select_matches_owner = owner.clone();
        let select_matches = div()
            .id("dock-find-select-all-matches")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Select all matches")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                select_matches_owner.update(app, |workspace, cx| {
                    workspace.select_all_matches(window, cx)
                });
            });
        let replace_owner = owner.clone();
        let replace = div()
            .id("dock-replace-current")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Replace")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                replace_owner.update(app, |workspace, cx| workspace.replace_current(window, cx));
            });
        let replace_all_owner = owner.clone();
        let replace_all = div()
            .id("dock-replace-all")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Replace all")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                replace_all_owner.update(app, |workspace, cx| workspace.replace_all(window, cx));
            });
        let regex_owner = owner.clone();
        let regex = div()
            .id("dock-find-regex")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(if self.find_regex {
                theme_rgb(0x315cba)
            } else {
                theme_rgb(0x252a33)
            })
            .text_xs()
            .cursor_pointer()
            .child("Regex")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                regex_owner.update(app, |workspace, cx| {
                    workspace.find_regex = !workspace.find_regex;
                    cx.notify();
                });
            });
        let case_owner = owner;
        let case = div()
            .id("dock-find-case-sensitive")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(if self.find_case_sensitive {
                theme_rgb(0x315cba)
            } else {
                theme_rgb(0x252a33)
            })
            .text_xs()
            .cursor_pointer()
            .child("Case sensitive")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                case_owner.update(app, |workspace, cx| {
                    workspace.find_case_sensitive = !workspace.find_case_sensitive;
                    cx.notify();
                });
            });
        div()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(div().flex_1().h(px(28.)).child(find_input))
                    .child(next)
                    .child(select_matches)
                    .child(regex)
                    .child(case),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(div().flex_1().h(px(28.)).child(replace_input))
                    .child(replace)
                    .child(replace_all),
            )
    }

    fn render_sql_console(
        &self,
        editor: Entity<EditorState>,
        font_family: String,
        font_size: u8,
        viewport_width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let resize_drag = PanelHeightResizeDrag {
            initial_height: self.result_panel_height,
            start_y: Arc::new(Mutex::new(None)),
            local_offset_y: Arc::new(Mutex::new(None)),
        };
        let resize_owner = cx.entity();
        let resize_handle = div()
            .id("sql-results-resize-handle")
            .h(px(6.))
            .w_full()
            .flex_shrink_0()
            .cursor_row_resize()
            .bg(theme_rgb(0x20242c))
            .on_drag(resize_drag, move |drag, offset, _, cx| {
                *drag.local_offset_y.lock().unwrap() = Some(f32::from(offset.y));
                cx.new(|_| Empty)
            })
            .on_drag_move(
                move |event: &DragMoveEvent<PanelHeightResizeDrag>, _, app| {
                    let drag = event.drag(app);
                    let start = {
                        let mut start = drag.start_y.lock().unwrap();
                        *start.get_or_insert_with(|| {
                            f32::from(event.bounds.origin.y)
                                + drag.local_offset_y.lock().unwrap().unwrap_or(0.)
                        })
                    };
                    let height = (drag.initial_height - f32::from(event.event.position.y) + start)
                        .clamp(160., 760.);
                    resize_owner.update(app, |workspace, cx| {
                        workspace.result_panel_height = height;
                        workspace.save_display_settings(
                            workspace.follow_system_theme,
                            "Layout preference could not be saved",
                            cx,
                        );
                        cx.notify();
                    });
                },
            );
        let results = self.render_results(viewport_width, cx);
        let owner = cx.entity();
        let new_owner = owner.clone();
        let new_query = div()
            .id("dock-sql-new-query")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("+ Query")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                new_owner.update(app, |workspace, cx| workspace.new_query_tab(window, cx));
            });
        let run_owner = owner.clone();
        let run = div()
            .id("dock-sql-run-current")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x315cba))
            .text_xs()
            .cursor_pointer()
            .child("▶ Run current")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                run_owner.update(app, |workspace, cx| workspace.run_current_query(window, cx));
            });
        let all_owner = owner.clone();
        let run_all = div()
            .id("dock-sql-run-all")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Run all")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                all_owner.update(app, |workspace, cx| workspace.run_all_query(cx));
            });
        let stop_owner = owner.clone();
        let stop = div()
            .id("dock-sql-stop")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x7a3e32))
            .text_xs()
            .cursor_pointer()
            .child("■ Stop")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                stop_owner.update(app, |workspace, _| workspace.cancel_query());
            });
        let find_owner = owner.clone();
        let find_toggle = div()
            .id("dock-sql-toggle-find")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child(if self.find_replace_open {
                "Hide Find/Replace"
            } else {
                "Find/Replace"
            })
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                find_owner.update(app, |workspace, cx| {
                    workspace.find_replace_open = !workspace.find_replace_open;
                    cx.notify();
                });
            });
        let case_owner = owner.clone();
        let formatter_case = div()
            .id("dock-sql-keyword-case")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child(if self.formatter_lowercase_keywords {
                "Keywords lower"
            } else {
                "Keywords UPPER"
            })
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                case_owner.update(app, |workspace, cx| workspace.cycle_formatter_case(cx));
            });
        let indent_owner = owner.clone();
        let formatter_indent = div()
            .id("dock-sql-indent")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child(format!("Indent {}", self.formatter_indent_width))
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                indent_owner.update(app, |workspace, cx| workspace.cycle_formatter_indent(cx));
            });
        let explain_owner = owner.clone();
        let explain = div()
            .id("dock-sql-explain")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Explain")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                explain_owner.update(app, |workspace, cx| workspace.run_explain(false, cx));
            });
        let analyze_owner = owner.clone();
        let analyze = div()
            .id("dock-sql-explain-analyze")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x7a3e32))
            .text_xs()
            .cursor_pointer()
            .child("Analyze")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                analyze_owner.update(app, |workspace, cx| workspace.run_explain(true, cx));
            });
        let ai_owner = owner.clone();
        let ai_review = div()
            .id("dock-sql-ai-review")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x315c68))
            .text_xs()
            .cursor_pointer()
            .child("AI Review")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                ai_owner.update(app, |workspace, cx| workspace.ask_ai_sql(cx));
            });
        let vim_owner = owner.clone();
        let vim_toggle = div()
            .id("dock-vim-mode")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(if self.vim_mode_enabled {
                theme_rgb(0x315c68)
            } else {
                theme_rgb(0x252a33)
            })
            .text_xs()
            .cursor_pointer()
            .child(if self.vim_mode_enabled {
                if self.vim_insert_mode {
                    "Vim: Insert"
                } else {
                    "Vim: Normal"
                }
            } else {
                "Vim: Off"
            })
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                vim_owner.update(app, |workspace, cx| {
                    workspace.vim_mode_enabled = !workspace.vim_mode_enabled;
                    workspace.vim_insert_mode = false;
                    if let Err(error) =
                        crate::config::settings::set_vim_mode_enabled(workspace.vim_mode_enabled)
                    {
                        *workspace.notice.lock().unwrap() =
                            format!("Could not save Vim mode: {error}");
                    }
                    cx.notify();
                });
            });
        let find_replace = self.render_find_replace_dock(cx);
        let format_owner = owner.clone();
        let format = div()
            .id("dock-sql-format")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Format SQL")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                format_owner.update(app, |workspace, cx| {
                    workspace.format_active_query(window, cx)
                });
            });
        let bracket_owner = owner.clone();
        let match_bracket = div()
            .id("dock-sql-match-bracket")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Match Bracket")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                bracket_owner.update(app, |workspace, cx| {
                    workspace.highlight_matching_bracket(cx)
                });
            });
        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .gap_1()
                    .p_2()
                    .child(new_query)
                    .child(run)
                    .child(run_all)
                    .child(stop)
                    .child(format)
                    .child(match_bracket)
                    .child(find_toggle)
                    .child(formatter_case)
                    .child(formatter_indent)
                    .child(explain)
                    .child(analyze)
                    .child(ai_review)
                    .child(vim_toggle),
            )
            .child(find_replace)
            .child({
                let vim_owner = owner.clone();
                let bracket_owner = owner.clone();
                let bracket_mouse_owner = owner.clone();
                let vim_editor = editor.clone();
                let vim_enabled = self.vim_mode_enabled;
                let vim_insert = self.vim_insert_mode;
                div()
                    .flex_1()
                    .min_h(px(100.))
                    .overflow_hidden()
                    .capture_key_down(
                        move |event: &KeyDownEvent, window: &mut Window, app: &mut App| {
                            if !vim_enabled {
                                return;
                            }
                            let raw_key = event.keystroke.key.as_str();
                            let modifiers = event.keystroke.modifiers;
                            let shifted_command = modifiers.shift
                                && !modifiers.control
                                && !modifiers.alt
                                && !modifiers.platform
                                && !modifiers.function;
                            let key = if shifted_command {
                                event.keystroke.key_char.as_deref().unwrap_or(raw_key)
                            } else {
                                raw_key
                            };
                            let plain = !modifiers.modified() || shifted_command;
                            if vim_insert {
                                if key == "escape" {
                                    vim_owner.update(app, |workspace, cx| {
                                        workspace.vim_insert_mode = false;
                                        cx.notify();
                                    });
                                    app.stop_propagation();
                                }
                                return;
                            }
                            if !plain {
                                return;
                            }
                            let mut handled = true;
                            let mut enter_insert = false;
                            vim_editor.update(app, |editor, cx| {
                                let position = editor.cursor_position();
                                let line = position.line as usize;
                                let column = position.character as usize;
                                let text = editor.value().to_string();
                                let lines = text
                                    .split('\n')
                                    .map(|line| line.trim_end_matches('\r').to_owned())
                                    .collect::<Vec<_>>();
                                let line_count = lines.len();
                                let line_units = |row: usize| {
                                    lines[row.min(line_count - 1)].encode_utf16().count()
                                };
                                let line_end = line_units(line).saturating_sub(1);
                                let next = match key {
                                    "h" => Some((line, column.saturating_sub(1))),
                                    "l" => Some((line, (column + 1).min(line_end))),
                                    "j" => {
                                        Some(((line + 1).min(line_count.saturating_sub(1)), column))
                                    }
                                    "k" => Some((line.saturating_sub(1), column)),
                                    "0" => Some((line, 0)),
                                    "$" => Some((line, line_end)),
                                    _ => None,
                                };
                                if let Some((row, col)) = next {
                                    let row_chars = line_units(row).saturating_sub(1);
                                    editor.set_cursor_position(
                                        gpui_kit::component::input::Position {
                                            line: row as u32,
                                            character: col.min(row_chars) as u32,
                                        },
                                        window,
                                        cx,
                                    );
                                } else if matches!(key, "i" | "a" | "o" | "A" | "O" | "I") {
                                    let row_chars = line_units(line);
                                    match key {
                                        "a" => editor.set_cursor_position(
                                            gpui_kit::component::input::Position::new(
                                                line as u32,
                                                (column + 1).min(row_chars) as u32,
                                            ),
                                            window,
                                            cx,
                                        ),
                                        "A" => editor.set_cursor_position(
                                            gpui_kit::component::input::Position::new(
                                                line as u32,
                                                row_chars as u32,
                                            ),
                                            window,
                                            cx,
                                        ),
                                        "o" => {
                                            editor.set_cursor_position(
                                                gpui_kit::component::input::Position::new(
                                                    line as u32,
                                                    row_chars as u32,
                                                ),
                                                window,
                                                cx,
                                            );
                                            editor.insert("\n", window, cx);
                                        }
                                        "O" => {
                                            editor.set_cursor_position(
                                                gpui_kit::component::input::Position::new(
                                                    line as u32,
                                                    0,
                                                ),
                                                window,
                                                cx,
                                            );
                                            editor.insert("\n", window, cx);
                                            editor.set_cursor_position(
                                                gpui_kit::component::input::Position::new(
                                                    line as u32,
                                                    0,
                                                ),
                                                window,
                                                cx,
                                            );
                                        }
                                        "I" => editor.set_cursor_position(
                                            gpui_kit::component::input::Position::new(
                                                line as u32,
                                                0,
                                            ),
                                            window,
                                            cx,
                                        ),
                                        _ => {}
                                    }
                                    enter_insert = true;
                                } else if key == "x" {
                                    let text = editor.value().to_string();
                                    let cursor = editor.cursor();
                                    if cursor < text.len() {
                                        let char_len = text[cursor..]
                                            .chars()
                                            .next()
                                            .map(char::len_utf8)
                                            .unwrap_or(0);
                                        if char_len > 0 {
                                            let mut updated = text;
                                            updated.replace_range(cursor..cursor + char_len, "");
                                            editor.replace_all(updated, window, cx);
                                            editor.set_cursor_position(
                                                gpui_kit::component::input::Position::new(
                                                    line as u32,
                                                    column as u32,
                                                ),
                                                window,
                                                cx,
                                            );
                                        }
                                    }
                                } else if key == "escape" {
                                    // Escape stays in normal mode.
                                } else if matches!(key, "up" | "down" | "left" | "right") {
                                    // Let the editor handle native arrow movement.
                                    handled = false;
                                } else {
                                    handled = key.len() == 1 || key == "enter" || key == "tab";
                                }
                            });
                            if enter_insert {
                                vim_owner.update(app, |workspace, cx| {
                                    workspace.vim_insert_mode = true;
                                    cx.notify();
                                });
                            }
                            if handled {
                                app.stop_propagation();
                            }
                        },
                    )
                    .child(
                        Editor::new(&editor)
                            .font_family(font_family.as_str())
                            .text_size(px(font_size as f32)),
                    )
                    .on_key_up(move |_: &KeyUpEvent, _: &mut Window, app: &mut App| {
                        bracket_owner.update(app, |workspace, cx| {
                            workspace.update_bracket_highlight(cx);
                        });
                    })
                    .on_mouse_up(
                        MouseButton::Left,
                        move |_: &MouseUpEvent, _: &mut Window, app: &mut App| {
                            bracket_mouse_owner.update(app, |workspace, cx| {
                                workspace.update_bracket_highlight(cx);
                            });
                        },
                    )
            })
            .child(resize_handle)
            .child(
                div()
                    .h(px(self.result_panel_height))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .border_t_1()
                    .border_color(theme_rgb(0x30343d))
                    .p_2()
                    .child(results),
            )
    }

    fn render_results(&self, viewport_width: f32, cx: &mut Context<Self>) -> Div {
        if let Some(response) = self.ai_response.lock().unwrap().clone() {
            let entity = cx.entity();
            let apply_enabled = crate::ai::extract_sql_suggestion(&response).is_some();
            let apply_owner = entity.clone();
            let close_owner = entity;
            let apply = div()
                .id("ai-apply-suggestion")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x315c68))
                .text_xs()
                .cursor_pointer()
                .child("Apply SQL to editor")
                .when(!apply_enabled, |button| button.opacity(0.45))
                .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                    apply_owner.update(app, |workspace, cx| {
                        workspace.apply_ai_suggestion(window, cx)
                    });
                });
            let close = div()
                .id("ai-close-response")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x252a33))
                .text_xs()
                .cursor_pointer()
                .child("Close")
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    close_owner.update(app, |workspace, cx| workspace.close_ai_response(cx));
                });
            return div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().text_sm().font_semibold().child("AI SQL suggestion"))
                        .child(apply)
                        .child(close),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_y_scrollbar()
                        .p_2()
                        .bg(theme_rgb(0x171a20))
                        .font_family("monospace")
                        .text_xs()
                        .child(response),
                );
        }
        if let Some(plan) = self.plan_text.lock().unwrap().clone() {
            let lines = plan.lines().map(|line| {
                let expensive = crate::db::explain::is_expensive_scan(line);
                div()
                    .text_xs()
                    .font_family("monospace")
                    .text_color(if expensive {
                        theme_rgb(0xc64b48)
                    } else {
                        theme_rgb(0xb6c0d1)
                    })
                    .child(line.to_owned())
            });
            return div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_sm().font_semibold().child("Execution Plan"))
                .child(
                    div()
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .children(lines),
                );
        }
        let results = self.results.lock().unwrap();
        if results.is_empty() {
            return div()
                .text_sm()
                .text_color(theme_rgb(0x9ca3af))
                .child("Results will appear here");
        };
        let entity = cx.entity();
        let selected_index = self.selected_result.min(results.len() - 1);
        let selected = &results[selected_index];
        let tabs = results.iter().enumerate().map(|(index, result)| {
            let owner = entity.clone();
            let is_selected = selected_index == index;
            let label = if result.columns.is_empty() {
                format!("Messages · {} affected", result.affected_rows)
            } else {
                format!("Result {} · {} rows", index + 1, result.rows.len())
            };
            div()
                .id(format!("result-tab-{index}"))
                .px_2()
                .py_1()
                .rounded_md()
                .bg(if is_selected {
                    theme_rgb(0x315cba)
                } else {
                    theme_rgb(0x252a33)
                })
                .text_xs()
                .cursor_pointer()
                .child(label)
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    owner.update(app, |s, cx| {
                        s.selected_result = index;
                        if let Some(tab) = s.query_tabs.get_mut(s.active_tab_index) {
                            tab.selected_result = index;
                        }
                        s.frozen_columns.clear();
                        s.grid_horizontal_scroll.set_offset(point(px(0.), px(0.)));
                        s.grid_vertical_scroll
                            .scroll_to_item(0, ScrollStrategy::Top);
                        *s.selected_grid_anchor.lock().unwrap() = None;
                        *s.selected_grid_range.lock().unwrap() = None;
                        cx.notify();
                    });
                })
        });
        let contents = if selected.columns.is_empty() {
            div()
                .flex_1()
                .p_3()
                .text_sm()
                .text_color(theme_rgb(0xb6c0d1))
                .child(format!("{} rows affected", selected.affected_rows))
                .into_any_element()
        } else {
            let grid_focus_handle = {
                let mut focus_handle = self.grid_focus_handle.borrow_mut();
                focus_handle
                    .get_or_insert_with(|| cx.focus_handle())
                    .clone()
            };
            let grid_key_owner = entity.clone();
            let hidden_columns = self.hidden_columns.clone();
            let header_widths = self.column_widths.clone();
            let frozen_columns = self.frozen_columns.clone();
            let horizontal_scroll_x = -f32::from(self.grid_horizontal_scroll.offset().x);
            let (visible_column_indices, leading_column_spacer, trailing_column_spacer) =
                visible_grid_columns(
                    &selected.columns,
                    &hidden_columns,
                    &header_widths,
                    &frozen_columns,
                    horizontal_scroll_x,
                    viewport_width,
                );
            let grid_content_width = selected
                .columns
                .iter()
                .filter(|column| !hidden_columns.contains(&column.name))
                .map(|column| {
                    header_widths
                        .get(&column.name)
                        .copied()
                        .unwrap_or(160.)
                        .max(1.)
                })
                .sum::<f32>();
            let resize_owner = entity.clone();
            let header_cells = selected
                .columns
                .iter()
                .enumerate()
                .filter(|(index, column_info)| {
                    !hidden_columns.contains(&column_info.name)
                        && (frozen_columns.contains(&column_info.name)
                            || visible_column_indices.contains(index))
                })
                .map(|(_, column_info)| {
                    let column = column_info.name.clone();
                    let is_frozen = frozen_columns.contains(&column);
                    let owner = entity.clone();
                    let sort = self
                        .order_by
                        .iter()
                        .position(|(name, _)| name == &column)
                        .map(|index| (index, self.order_by[index].1));
                    let label = format!(
                        "{}{}",
                        column,
                        if let Some((index, descending)) = sort {
                            format!(" {}{}", if descending { "↓" } else { "↑" }, index + 1)
                        } else {
                            String::new()
                        }
                    );
                    let width = header_widths.get(&column).copied().unwrap_or(160.);
                    let start_x = Arc::new(Mutex::new(None));
                    let local_offset_x = Arc::new(Mutex::new(None));
                    let drag = ColumnResizeDrag {
                        column: column.clone(),
                        initial_width: width,
                        start_x: start_x.clone(),
                        local_offset_x: local_offset_x.clone(),
                    };
                    let resize_owner = resize_owner.clone();
                    let freeze_owner = entity.clone();
                    let freeze_column = column.clone();
                    let freeze_button = div()
                        .id(format!("freeze-column-{column}"))
                        .px_1()
                        .text_xs()
                        .text_color(if is_frozen {
                            theme_rgb(0x7fc89b)
                        } else {
                            theme_rgb(0x788294)
                        })
                        .cursor_pointer()
                        .child(if is_frozen { "◆" } else { "◇" })
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            let _ = freeze_owner.update(app, |state, cx| {
                                if !state.frozen_columns.remove(&freeze_column) {
                                    state.frozen_columns.insert(freeze_column.clone());
                                }
                                cx.notify();
                            });
                            app.stop_propagation();
                        });
                    let resize_handle = div()
                        .id(format!("resize-column-{column}"))
                        .w(px(8.))
                        .h(px(22.))
                        .ml_1()
                        .cursor_col_resize()
                        .on_drag(drag, move |drag, offset, _, cx| {
                            *drag.local_offset_x.lock().unwrap() = Some(f32::from(offset.x));
                            cx.new(|_| Empty)
                        })
                        .on_drag_move(move |event: &DragMoveEvent<ColumnResizeDrag>, _, app| {
                            let drag = event.drag(app);
                            let start = {
                                let mut start = drag.start_x.lock().unwrap();
                                *start.get_or_insert_with(|| {
                                    f32::from(event.bounds.origin.x)
                                        + drag.local_offset_x.lock().unwrap().unwrap_or(0.)
                                })
                            };
                            let width = (drag.initial_width + f32::from(event.event.position.x)
                                - start)
                                .clamp(60., 600.);
                            let column = drag.column.clone();
                            resize_owner.update(app, |state, cx| {
                                state.column_widths.insert(column, width);
                                cx.notify();
                            });
                        })
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(div().w(px(2.)).h(px(16.)).bg(theme_rgb(0x454b57)));
                    let header = div()
                        .id(format!("sort-{column}"))
                        .w(px(width))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .p_2()
                        .text_xs()
                        .font_semibold()
                        .cursor_pointer()
                        .child(label)
                        .child(freeze_button)
                        .child(div().flex_1())
                        .child(resize_handle)
                        .on_click(move |event: &ClickEvent, _: &mut Window, app: &mut App| {
                            let shift = event.modifiers().shift;
                            owner.update(app, |s, cx| {
                                if s.is_running
                                    || s.is_importing
                                    || s.export_cancel.is_some()
                                    || s.has_grid_drafts()
                                {
                                    *s.notice.lock().unwrap() =
                                        "Finish the current operation and commit or discard grid changes before sorting"
                                            .into();
                                    cx.notify();
                                    return;
                                }
                                if shift {
                                    if let Some(index) =
                                        s.order_by.iter().position(|(name, _)| name == &column)
                                    {
                                        if s.order_by[index].1 {
                                            s.order_by.remove(index);
                                        } else {
                                            s.order_by[index].1 = true;
                                        }
                                    } else {
                                        s.order_by.push((column.clone(), false));
                                    }
                                } else {
                                    match s.order_by.as_slice() {
                                        [(name, false)] if name == &column => {
                                            s.order_by[0].1 = true
                                        }
                                        [(name, true)] if name == &column => s.order_by.clear(),
                                        _ => s.order_by = vec![(column.clone(), false)],
                                    }
                                }
                                s.page_offset = 0;
                                s.apply_filter(cx);
                            });
                        });
                    (column_info.name.clone(), header)
                })
                .collect::<Vec<_>>();
            let mut scrollable_headers = Vec::new();
            let mut frozen_headers = Vec::new();
            for (column, header) in header_cells {
                if frozen_columns.contains(&column) {
                    let width = header_widths.get(&column).copied().unwrap_or(160.);
                    frozen_headers.push((header, width));
                } else {
                    scrollable_headers.push(header);
                }
            }
            let frozen_width = frozen_headers.iter().map(|(_, width)| width).sum::<f32>();
            let has_frozen_headers = !frozen_headers.is_empty();
            let mut frozen_header_left = horizontal_scroll_x;
            let frozen_header_cells = frozen_headers
                .into_iter()
                .map(|(cell, width)| {
                    let positioned = cell.absolute().left(px(frozen_header_left)).top(px(0.));
                    frozen_header_left += width;
                    positioned
                })
                .collect::<Vec<_>>();
            let headers = div()
                .relative()
                .flex()
                .w(px(grid_content_width))
                .bg(theme_rgb(0x252a33))
                .when(has_frozen_headers, |header| {
                    header.child(div().w(px(frozen_width)).h(px(36.)).flex_shrink_0())
                })
                .child(
                    div()
                        .w(px(leading_column_spacer))
                        .h(px(36.))
                        .flex_shrink_0(),
                )
                .children(scrollable_headers)
                .child(
                    div()
                        .w(px(trailing_column_spacer))
                        .h(px(36.))
                        .flex_shrink_0(),
                )
                .children(frozen_header_cells);
            let row_data = selected.rows.clone();
            let database_row_count = row_data.len();
            let staged_row_inserts = self.staged_row_inserts.clone();
            let selected_columns = Arc::new(
                selected
                    .columns
                    .iter()
                    .map(|column| column.name.clone())
                    .collect::<Vec<_>>(),
            );
            let cell_formatters = self.plugin_formatters.lock().unwrap().clone();
            let rendered_columns = selected
                .columns
                .iter()
                .enumerate()
                .filter_map(|(index, column)| {
                    let is_frozen = frozen_columns.contains(&column.name);
                    (!hidden_columns.contains(&column.name)
                        && (is_frozen || visible_column_indices.contains(&index)))
                    .then(|| {
                        (
                            index,
                            is_frozen,
                            self.column_widths
                                .get(&column.name)
                                .copied()
                                .unwrap_or(160.),
                            cell_formatters
                                .iter()
                                .enumerate()
                                .rev()
                                .find(|(_, formatter)| {
                                    formatter
                                        .column
                                        .as_deref()
                                        .is_none_or(|name| name == column.name)
                                })
                                .map(|(index, _)| index),
                        )
                    })
                })
                .collect::<Vec<_>>();
            let leading_spacer_for_rows = leading_column_spacer;
            let trailing_spacer_for_rows = trailing_column_spacer;
            let horizontal_scroll_for_rows = horizontal_scroll_x;
            let inspector = self.inspector.clone();
            let selected_row = self.selected_row.clone();
            let selected_grid_row = self.selected_grid_row.clone();
            let grid_anchor = self.selected_grid_anchor.clone();
            let grid_range = self.selected_grid_range.clone();
            let selected_range = *grid_range.lock().unwrap();
            let row_entity = entity.clone();
            let staged_row_edits = self.staged_row_edits.clone();
            let staged_row_deletions = self
                .staged_row_deletions
                .keys()
                .copied()
                .collect::<std::collections::HashSet<_>>();
            let row_offset = self.page_offset as usize;
            let grid_query = self.grid_query;
            let read_only = self
                .active
                .as_ref()
                .is_some_and(|active| active.config.read_only);
            let editing_cell = self.editing_cell;
            let grid_edit_input = self.grid_edit_input.as_ref().unwrap().clone();
            let grid_row_height = self.grid_row_height;
            let row_focus_handle = grid_focus_handle.clone();
            let rows = uniform_list(
                "result-row-list",
                database_row_count + staged_row_inserts.len(),
                move |visible_range, _, _| {
                    visible_range
                        .map(|row_index| {
                            let row_click_focus = row_focus_handle.clone();
                            let selected_grid_row = selected_grid_row.clone();
                            let grid_anchor = grid_anchor.clone();
                            let grid_range = grid_range.clone();
                            let (absolute_row, row_selection, row_is_deleted, row_is_inserted, changed_columns) = if row_index < database_row_count {
                                let key = row_offset.saturating_add(row_index);
                                let staged = staged_row_edits.get(&key);
                                let changed_columns = staged
                                    .map(|staged| {
                                        staged
                                            .original
                                            .iter()
                                            .zip(&staged.updated)
                                            .enumerate()
                                            .filter_map(|(index, (original, updated))| {
                                                (original != updated).then_some(index)
                                            })
                                            .collect::<std::collections::HashSet<_>>()
                                    })
                                    .unwrap_or_default();
                                (
                                    key,
                                    staged.map_or_else(
                                        || GridRowSelection::Query {
                                            rows: row_data.clone(),
                                            index: row_index,
                                        },
                                        |staged| {
                                            GridRowSelection::Owned(Arc::new(
                                                staged.updated.clone(),
                                            ))
                                        },
                                    ),
                                    staged_row_deletions.contains(&key),
                                    false,
                                    changed_columns,
                                )
                            } else {
                                let insert_index = row_index - database_row_count;
                                (
                                    usize::MAX - insert_index,
                                    GridRowSelection::Owned(Arc::new(
                                        staged_row_inserts[insert_index].values.clone(),
                                    )),
                                    false,
                                    true,
                                    std::collections::HashSet::new(),
                                )
                            };
                            let row_columns = selected_columns.clone();
                            let mut scrollable_cells = Vec::new();
                            let mut frozen_cells = Vec::new();
                            let row_values = row_selection.values();
                            for (col_index, is_frozen, column_width, formatter) in
                                rendered_columns.iter().copied()
                            {
                                let Some(value) = row_values.get(col_index) else {
                                    continue;
                                };
                                let cell_click_focus = row_click_focus.clone();
                                let label = formatter
                                    .and_then(|index| cell_formatters.get(index))
                                    .map(|formatter| {
                                        crate::plugin_api::format_grid_cell_with_formatter(
                                            value, formatter,
                                        )
                                    })
                                    .unwrap_or_else(|| grid_cell_label(value));
                                let inspector = inspector.clone();
                                let selected_row = selected_row.clone();
                                let selected_grid_row = selected_grid_row.clone();
                                let grid_anchor = grid_anchor.clone();
                                let grid_range = grid_range.clone();
                                let row_selection_for_click = row_selection.clone();
                                let row_columns_for_click = row_columns.clone();
                                let entity = row_entity.clone();
                                let edit_input = grid_edit_input.clone();
                                let is_editing = editing_cell == Some((absolute_row, col_index));
                                let allow_edit = grid_query && !read_only;
            let row_is_selected = selected_range.is_some_and(|(row_start, row_end, col_start, col_end)| absolute_row >= row_start && absolute_row <= row_end && col_index >= col_start && col_index <= col_end);
                                let cell = div()
                                    .id(format!("cell-{selected_index}-{absolute_row}-{col_index}"))
                                    .h(px(grid_row_height as f32))
                                    .w(px(column_width))
                                    .flex_shrink_0()
                                    .px_2()
                                    .py(px(((grid_row_height as f32 - 14.).max(0.)) / 2.))
                                    .overflow_hidden()
                                    .border_b_1()
                                    .border_color(theme_rgb(0x252a33))
                                    .text_xs()
                                    .text_color(theme_rgb(0xe5e7eb))
                                    .when(
                                        matches!(value, DbValue::Int(_) | DbValue::Float(_)),
                                        |cell| cell.text_right(),
                                    )
                                    .when(matches!(value, DbValue::Bool(_)), |cell| {
                                        cell.text_color(theme_rgb(0x7dd3a8))
                                    })
                                    .when(matches!(value, DbValue::Json(_)), |cell| {
                                        cell.text_color(theme_rgb(0x8bb8ff))
                                    })
                                    .when(row_is_inserted, |cell| cell.bg(theme_rgb(0x234638)))
                                    .when(changed_columns.contains(&col_index), |cell| cell.bg(theme_rgb(0x594d26)))
                                    .when(row_is_deleted, |cell| {
                                        cell.bg(theme_rgb(0x63352e))
                                            .line_through()
                                            .text_decoration_color(theme_rgb(0xe58c7f))
                                    })
                                    .when(
                                        row_is_selected
                                            && !row_is_inserted
                                            && !changed_columns.contains(&col_index)
                                            && !row_is_deleted,
                                        |cell| cell.bg(theme_rgb(0x293b58)),
                                    )
                                    .cursor_pointer()
                                    .child(if is_editing {
                                        div().child(Input::new(&edit_input))
                                    } else if matches!(&value, DbValue::Null) {
                                        div().flex().items_center().child(
                                            div()
                                                .px_1()
                                                .rounded_sm()
                                                .bg(theme_rgb(0x303642))
                                                .italic()
                                                .text_color(theme_rgb(0x9ca3af))
                                                .child("NULL"),
                                        )
                                    } else {
                                        div().child(label)
                                    })
                                    .on_click(
                                        move |event: &ClickEvent, window: &mut Window, app: &mut App| {
                                            *selected_row.lock().unwrap() =
                                                Some((row_columns_for_click.as_ref().clone(), row_selection_for_click.values().to_vec()));
                                            let value = &row_selection_for_click.values()[col_index];
                                            *selected_grid_row.lock().unwrap() = Some(absolute_row);
                                            let shift = event.modifiers().shift;
                                            if absolute_row == usize::MAX || absolute_row > usize::MAX / 2 {
                                                *grid_anchor.lock().unwrap() = None;
                                                *grid_range.lock().unwrap() = None;
                                            } else if shift {
                                                let anchor = grid_anchor.lock().unwrap().unwrap_or((absolute_row, col_index));
                                                *grid_range.lock().unwrap() = Some((anchor.0.min(absolute_row), anchor.0.max(absolute_row), anchor.1.min(col_index), anchor.1.max(col_index)));
                                            } else {
                                                *grid_anchor.lock().unwrap() = Some((absolute_row, col_index));
                                                *grid_range.lock().unwrap() = Some((absolute_row, absolute_row, col_index, col_index));
                                            }
                                            let kind = match value {
                                                DbValue::Null => "NULL",
                                                DbValue::Bool(_) => "Boolean",
                                                DbValue::Int(_) => "Integer",
                                                DbValue::Float(_) => "Float",
                                                DbValue::Text(_) => "Text",
                                                DbValue::Json(_) => "JSON",
                                                DbValue::Bytes(_) => "Binary",
                                                DbValue::DateTime(_) => "Date/time",
                                            };
                                            *inspector.lock().unwrap() = Some((
                                                row_columns_for_click[col_index].clone(),
                                                kind.into(),
                                                inspector_value(value),
                                                value.display(),
                                                inspector_image(value),
                                            ));
                                            let open_editor = allow_edit && event.click_count() >= 2;
                                            if open_editor {
                                                let edit_value = value.display();
                                                edit_input.update(app, |input, cx| input.set_value(edit_value, window, cx));
                                                let focus = edit_input.read(app).focus_handle(app);
                                                window.focus(&focus, app);
                                            } else {
                                                window.focus(&cell_click_focus, app);
                                            }
                                            entity.update(app, |state, cx| {
                                                if open_editor {
                                                    state.editing_cell = Some((absolute_row, col_index));
                                                }
                                                cx.notify();
                                            });
                                        },
                                    );
                                if is_frozen {
                                    frozen_cells.push((column_width, cell));
                                } else {
                                    scrollable_cells.push(cell);
                                }
                            }
                            let mut row = div()
                                .h(px(grid_row_height as f32))
                                .relative()
                                .flex()
                                .min_w(px(grid_content_width));
                            if !frozen_cells.is_empty() {
                                let frozen_width = frozen_cells
                                    .iter()
                                    .map(|(width, _)| width)
                                    .sum::<f32>();
                                row = row.child(
                                    div()
                                        .w(px(frozen_width))
                                        .h(px(grid_row_height as f32))
                                        .flex_shrink_0(),
                                );
                            }
                            row = row
                                .child(div().w(px(leading_spacer_for_rows)).flex_shrink_0())
                                .children(scrollable_cells)
                                .child(div().w(px(trailing_spacer_for_rows)).flex_shrink_0());
                            let mut frozen_left = horizontal_scroll_for_rows;
                            for (width, cell) in frozen_cells {
                                row = row.child(
                                    cell.absolute().left(px(frozen_left)).top(px(0.)),
                                );
                                frozen_left += width;
                            }
                            row
                        })
                        .collect::<Vec<_>>()
                },
            )
            .flex_grow_1()
            .w(px(grid_content_width))
            .min_h_0()
            .with_sizing_behavior(ListSizingBehavior::Infer)
            .track_scroll(&self.grid_vertical_scroll);
            let scroll_owner = entity.clone();
            div()
                .flex_1()
                .size_full()
                .min_h_0()
                .flex()
                .flex_col()
                .track_focus(&grid_focus_handle)
                .on_key_down(move |event: &KeyDownEvent, _window, app| {
                    let modifiers = event.keystroke.modifiers;
                    if !(modifiers.platform || modifiers.control) || modifiers.shift {
                        return;
                    }
                    let key = event.keystroke.key.to_lowercase();
                    if key == "z" {
                        grid_key_owner.update(app, |state, cx| {
                            if state.editing_cell.is_some() {
                                return;
                            }
                            state.undo_grid_changes(cx);
                        });
                    }
                })
                .id("result-grid-scroll")
                .overflow_x_scroll()
                .track_scroll(&self.grid_horizontal_scroll)
                .on_scroll(move |event, _, app| {
                    // The vertical uniform list updates its own visible rows. Only a
                    // horizontal offset change affects the column window computed by
                    // Workspace::render_results and needs to invalidate the workspace.
                    if f32::from(event.delta.pixel_delta(px(1.)).x).abs() < f32::EPSILON {
                        return;
                    }
                    let _ = scroll_owner.update(app, |_, cx| cx.notify());
                })
                .horizontal_scrollbar(&self.grid_horizontal_scroll)
                .child(headers)
                .child(
                    gpui_kit::base::h_flex()
                        .id("result-grid-body")
                        .flex_grow_1()
                        .w(px(grid_content_width))
                        .min_h_0()
                        .child(rows),
                )
                .into_any_element()
        };
        let scroll_left_owner = entity.clone();
        let scroll_right_owner = entity.clone();
        let scroll_left = div()
            .id("result-grid-scroll-left")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("‹ Columns")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                scroll_left_owner.update(app, |state, cx| {
                    let x = f32::from(state.grid_horizontal_scroll.offset().x);
                    state
                        .grid_horizontal_scroll
                        .set_offset(point(px(x + 480.), px(0.)));
                    cx.notify();
                });
            });
        let scroll_right = div()
            .id("result-grid-scroll-right")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("Columns ›")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                scroll_right_owner.update(app, |state, cx| {
                    let x = f32::from(state.grid_horizontal_scroll.offset().x);
                    state
                        .grid_horizontal_scroll
                        .set_offset(point(px(x - 480.), px(0.)));
                    cx.notify();
                });
            });
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .gap_2()
                    .children(tabs)
                    .child(scroll_left)
                    .child(scroll_right),
            )
            .child(contents)
    }
}
impl Render for Workspace {
    #[allow(unused_variables, unused_mut)]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.follow_system_theme {
            self.light_theme = matches!(
                window.appearance(),
                WindowAppearance::Light | WindowAppearance::VibrantLight
            );
            LIGHT_THEME.store(self.light_theme, Ordering::Relaxed);
        }
        if self.input.is_none() {
            let provider = self.completion_provider.clone();
            let saved_objects = self
                .dock_layout_state
                .as_ref()
                .map(saved_object_tabs)
                .unwrap_or_default();
            let mut drafts = std::mem::take(&mut self.restored_drafts);
            let welcome = drafts.is_empty() && saved_objects.is_empty();
            if welcome {
                drafts.push(String::new());
            }
            self.query_tabs.clear();
            for (index, draft) in drafts.into_iter().enumerate() {
                let provider = provider.clone();
                let state = cx.new(|cx| {
                    let mut state = EditorState::new(window, cx)
                        .searchable(true)
                        .default_value(draft);
                    state.lsp_mut().completion_provider = Some(provider);
                    state
                });
                let is_welcome = welcome && index == 0;
                if !is_welcome {
                    let editor = state.clone();
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(250))
                            .await;
                        let _ = this.update(cx, |_, cx| {
                            editor.update(cx, |editor, cx| editor.set_highlighter("sql", cx));
                        });
                    })
                    .detach();
                }
                let title = if is_welcome {
                    "Welcome".to_owned()
                } else {
                    format!("Query {}", index + 1)
                };
                let panel = self.create_query_panel(title.clone(), state.clone(), None, None, cx);
                let results = Arc::new(Mutex::new(Vec::new()));
                let output = Arc::new(Mutex::new(String::new()));
                let plan_text = Arc::new(Mutex::new(None));
                self.query_tabs.push(QueryTab {
                    title,
                    is_welcome,
                    grid_context: None,
                    structure_context: None,
                    state,
                    panel,
                    results,
                    output,
                    plan_text,
                    selected_result: 0,
                });
            }
            for (title, grid_context, structure_context) in saved_objects {
                if self.query_tabs.iter().any(|tab| tab.title == title) {
                    continue;
                }
                let provider = provider.clone();
                let language = self
                    .active
                    .as_ref()
                    .map(|active| crate::sql_highlighting::language_for(&active.config.kind))
                    .unwrap_or("sql")
                    .to_owned();
                let state = cx.new(|cx| {
                    let mut state = EditorState::new(window, cx)
                        .language(language)
                        .searchable(true)
                        .default_value("");
                    state.lsp_mut().completion_provider = Some(provider);
                    state
                });
                let panel = self.create_query_panel(
                    title.clone(),
                    state.clone(),
                    grid_context.clone(),
                    structure_context.clone(),
                    cx,
                );
                self.query_tabs.push(QueryTab {
                    title,
                    is_welcome: false,
                    grid_context,
                    structure_context,
                    state,
                    panel,
                    results: Arc::new(Mutex::new(Vec::new())),
                    output: Arc::new(Mutex::new(String::new())),
                    plan_text: Arc::new(Mutex::new(None)),
                    selected_result: 0,
                });
            }
            self.next_tab_number = self.query_tabs.iter().filter(|tab| !tab.is_welcome).count();
            self.activate_query_tab(0);
            if let Some(config) = self.perf_scroll_config.take() {
                let row_count = config.rows;
                let column_count = config.columns;
                let interval = config.interval;
                let duration = config.duration;
                *self.results.lock().unwrap() = vec![crate::perf_harness::synthetic_result(
                    row_count,
                    column_count,
                )];
                self.selected_result = 0;
                self.perf_scroll_row = 0;
                *self.output.lock().unwrap() =
                    format!("Synthetic performance fixture · {row_count} × {column_count}");
                *self.notice.lock().unwrap() = format!(
                    "Auto-scrolling {row_count} × {column_count} rows for {} s",
                    duration.as_secs()
                );
                eprintln!("TABULA_PERF_SCROLL_FIXTURE rows={row_count} columns={column_count}");
                let scroll_started = std::time::Instant::now();
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(1))
                        .await;
                    let started_at = std::time::Instant::now();
                    let mut iterations = 0usize;
                    while started_at.elapsed() < duration {
                        cx.background_executor().timer(interval).await;
                        let Ok(next_row) = this.update(cx, |workspace, _cx| {
                            let next_row = (workspace.perf_scroll_row + 1) % row_count;
                            workspace.perf_scroll_row = next_row;
                            workspace
                                .grid_vertical_scroll
                                .scroll_to_item_strict(next_row, ScrollStrategy::Top);
                            next_row
                        }) else {
                            break;
                        };
                        let _ = next_row;
                        iterations += 1;
                    }
                    eprintln!(
                        "TABULA_PERF_SCROLL_COMPLETE iterations={iterations} elapsed_ms={:.1}",
                        scroll_started.elapsed().as_secs_f64() * 1000.0
                    );
                })
                .detach();
            }
        }
        if !self.opened_plugins.is_empty() {
            self.refresh_plugin_rows();
        }
        if self.dock_area.is_none() && !self.query_tabs.is_empty() {
            let workspace = cx.entity().downgrade();
            let sidebar_panel = cx.new(|cx| SidebarDockPanel {
                workspace: workspace.clone(),
                focus_handle: cx.focus_handle(),
                object_scroll: UniformListScrollHandle::new(),
            });
            self.sidebar_panel = Some(sidebar_panel.clone());
            let data_grid_panel = cx.new(|cx| WorkspaceViewDockPanel {
                view: WorkspaceDockView::DataGrid,
                workspace: workspace.clone(),
                focus_handle: cx.focus_handle(),
            });
            self.data_grid_panel = Some(data_grid_panel.clone());
            let structure_dock_panel = cx.new(|cx| WorkspaceViewDockPanel {
                view: WorkspaceDockView::Structure,
                workspace: workspace.clone(),
                focus_handle: cx.focus_handle(),
            });
            self.structure_dock_panel = Some(structure_dock_panel.clone());
            let raw_log_panel = cx.new(|cx| RawLogDockPanel {
                state: self.state.clone(),
                focus_handle: cx.focus_handle(),
                watch_started: false,
            });
            self.raw_log_panel = Some(raw_log_panel.clone());
            let inspector_edit_input = cx.new(|cx| InputState::new(window, cx));
            let inspector_panel = cx.new(|cx| CellInspectorDockPanel {
                inspector: self.inspector.clone(),
                workspace: workspace.clone(),
                edit_input: inspector_edit_input,
                focus_handle: cx.focus_handle(),
                last_seen: None,
                last_edit_source: None,
                watch_started: false,
                show_raw: false,
                collapsed_json: BTreeSet::new(),
            });
            self.inspector_panel = Some(inspector_panel.clone());
            let dock_area = cx.new(|cx| {
                let skin = DockSkin::new(cx);
                DockArea::new("tabula-sql-editors", Some(1), window, cx).with_renderer(skin)
            });
            let sql_panels = self
                .query_tabs
                .iter()
                .map(|tab| (tab.title.clone(), tab.panel.clone()))
                .collect::<HashMap<_, _>>();
            let fallback_sql_panel = self.query_tabs[0].panel.clone();
            let sidebar_panel_for_restore = sidebar_panel.clone();
            let raw_panel_for_restore = raw_log_panel.clone();
            let inspector_panel_for_restore = inspector_panel.clone();
            let data_grid_panel_for_restore = data_grid_panel.clone();
            let structure_panel_for_restore = structure_dock_panel.clone();
            register_panel(cx, "sql_editor", move |context, _, _| {
                let title = match &context.state().info {
                    PanelInfo::Panel(info) => info
                        .get("title")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default(),
                    _ => "",
                };
                let panel = sql_panels
                    .get(title)
                    .cloned()
                    .unwrap_or_else(|| fallback_sql_panel.clone());
                panel_handle(panel)
            });
            register_panel(cx, "workspace_sidebar", move |_, _, _| {
                panel_handle(sidebar_panel_for_restore.clone())
            });
            register_panel(cx, "raw_query_log", move |_, _, _| {
                panel_handle(raw_panel_for_restore.clone())
            });
            register_panel(cx, "cell_inspector", move |_, _, _| {
                panel_handle(inspector_panel_for_restore.clone())
            });
            register_panel(cx, "workspace_data_grid", move |_, _, _| {
                panel_handle(data_grid_panel_for_restore.clone())
            });
            register_panel(cx, "workspace_structure", move |_, _, _| {
                panel_handle(structure_panel_for_restore.clone())
            });
            let default_layout = self
                .query_tabs
                .iter()
                .fold(DockLayout::tabs(), |layout, tab| {
                    layout.panel_view(panel_handle(tab.panel.clone()), cx)
                })
                .panel_view(panel_handle(data_grid_panel.clone()), cx)
                .panel_view(panel_handle(structure_dock_panel.clone()), cx)
                .active_index(self.active_tab_index);
            let fallback_layout = self
                .dock_layout_state
                .as_ref()
                .and_then(|saved| restore_dock_center_layout(&saved.center, &self.query_tabs))
                .unwrap_or(default_layout);
            let saved_layout = self.dock_layout_state.clone();
            let restored = saved_layout.as_ref().is_some_and(|saved| {
                !dock_state_has_duplicate_sql_editor_titles(saved)
                    && dock_area
                        .update(cx, |area, cx| area.load(saved.clone(), window, cx))
                        .is_ok()
            });
            if !restored {
                dock_area.update(cx, |area, cx| {
                    area.set_center(fallback_layout, window, cx);
                    area.set_dock(
                        DockPlacement::Left,
                        DockLayout::tabs().panel_view(panel_handle(sidebar_panel.clone()), cx),
                        window,
                        cx,
                    );
                    area.set_dock(
                        DockPlacement::Bottom,
                        DockLayout::tabs().panel_view(panel_handle(raw_log_panel), cx),
                        window,
                        cx,
                    );
                    area.set_dock(
                        DockPlacement::Right,
                        DockLayout::tabs().panel_view(panel_handle(inspector_panel), cx),
                        window,
                        cx,
                    );
                });
            }
            if restored
                && !saved_layout
                    .as_ref()
                    .is_some_and(|state| dock_state_contains_panel(state, "workspace_sidebar"))
            {
                dock_area.update(cx, |area, cx| {
                    area.set_dock(
                        DockPlacement::Left,
                        DockLayout::tabs().panel_view(panel_handle(sidebar_panel.clone()), cx),
                        window,
                        cx,
                    );
                });
            }
            if restored
                && !saved_layout
                    .as_ref()
                    .is_some_and(|state| dock_state_contains_panel(state, "workspace_data_grid"))
            {
                dock_area.update(cx, |area, cx| {
                    area.add_panel_view(
                        panel_handle(data_grid_panel.clone()),
                        DockPlacement::Center,
                        None,
                        window,
                        cx,
                    );
                });
            }
            if restored
                && !saved_layout
                    .as_ref()
                    .is_some_and(|state| dock_state_contains_panel(state, "workspace_structure"))
            {
                dock_area.update(cx, |area, cx| {
                    area.add_panel_view(
                        panel_handle(structure_dock_panel.clone()),
                        DockPlacement::Center,
                        None,
                        window,
                        cx,
                    );
                });
            }
            self.dock_area = Some(dock_area);
        }
        if self.dock_layout_subscription.is_none()
            && let Some(area) = self.dock_area.clone()
        {
            let runtime = self.runtime.clone();
            let revision = self.dock_layout_revision.clone();
            let notice = self.notice.clone();
            self.dock_layout_subscription = Some(cx.subscribe(
                &area,
                move |_, dock_area, event: &DockEvent, cx| {
                    if !matches!(event, DockEvent::LayoutChanged) {
                        return;
                    }
                    let layout = dock_area.read(cx).dump(cx);
                    let Ok(layout) = serde_json::to_string(&layout) else {
                        return;
                    };
                    let current_revision = revision.fetch_add(1, Ordering::Relaxed) + 1;
                    let latest_revision = revision.clone();
                    let runtime = runtime.clone();
                    let notice = notice.clone();
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(300))
                            .await;
                        if latest_revision.load(Ordering::Relaxed) != current_revision {
                            return;
                        }
                        let result = runtime
                            .run_blocking(move || {
                                crate::config::settings::save_dock_layout_if_current(
                                    &layout,
                                    current_revision,
                                    &latest_revision,
                                )
                            })
                            .await;
                        if let Err(error) = result {
                            *notice.lock().unwrap() =
                                format!("Could not save dock layout: {error}");
                            let _ = this.update(cx, |_, cx| cx.notify());
                        }
                    })
                    .detach();
                },
            ));
        }
        if self.uri_input.is_none() {
            self.uri_input = Some(cx.new(|cx| InputState::new(window, cx)));
        }
        if self.connection_name_input.is_none() {
            self.connection_name_input = Some(cx.new(|cx| InputState::new(window, cx)));
            self.connection_host_input = Some(cx.new(|cx| InputState::new(window, cx)));
            self.connection_port_input = Some(cx.new(|cx| InputState::new(window, cx)));
            self.connection_user_input = Some(cx.new(|cx| InputState::new(window, cx)));
            self.connection_password_input =
                Some(cx.new(|cx| InputState::new(window, cx).masked(true)));
            self.connection_database_input = Some(cx.new(|cx| InputState::new(window, cx)));
            self.connection_path_input = Some(cx.new(|cx| InputState::new(window, cx)));
            self.connection_ssl_ca_input = Some(cx.new(|cx| InputState::new(window, cx)));
            self.connection_ssl_cert_input = Some(cx.new(|cx| InputState::new(window, cx)));
            self.connection_ssl_key_input = Some(cx.new(|cx| InputState::new(window, cx)));
        }
        if self.folder_input.is_none() {
            self.folder_input = Some(cx.new(|cx| InputState::new(window, cx)));
        }
        if self.font_family_input.is_none() {
            let family = self.editor_font_family.clone();
            self.font_family_input = Some(cx.new(|cx| {
                let mut input = InputState::new(window, cx);
                input.set_value(family, window, cx);
                input
            }));
        }
        if self.connection_file_input.is_none() {
            self.connection_file_input = Some(cx.new(|cx| InputState::new(window, cx)));
        }
        if self.connection_sync_passphrase_input.is_none() {
            self.connection_sync_passphrase_input =
                Some(cx.new(|cx| InputState::new(window, cx).masked(true)));
        }
        if self.connection_sync_folder_input.is_none() {
            let folder = self
                .settings_snapshot
                .connection_sync_path
                .clone()
                .and_then(|path| {
                    std::path::PathBuf::from(path)
                        .parent()
                        .map(std::path::Path::to_path_buf)
                })
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.connection_sync_folder_input = Some(cx.new(|cx| {
                let mut input = InputState::new(window, cx);
                input.set_value(folder, window, cx);
                input
            }));
        }
        if self.ai_endpoint_input.is_none() {
            let endpoint = self.settings_snapshot.ai_endpoint.clone();
            self.ai_endpoint_input = Some(cx.new(|cx| {
                let mut input = InputState::new(window, cx);
                input.set_value(endpoint, window, cx);
                input
            }));
        }
        if self.ai_model_input.is_none() {
            let model = self.settings_snapshot.ai_model.clone();
            self.ai_model_input = Some(cx.new(|cx| {
                let mut input = InputState::new(window, cx);
                input.set_value(model, window, cx);
                input
            }));
        }
        if self.shortcut_overrides_input.is_none() {
            let overrides = self.settings_snapshot.shortcut_overrides.clone();
            let value = serde_json::to_string_pretty(&overrides).unwrap_or_else(|_| "{}".into());
            self.shortcut_overrides_input = Some(cx.new(|cx| {
                let mut input = InputState::new(window, cx);
                input.set_value(value, window, cx);
                input
            }));
        }
        if self.ai_api_key_input.is_none() {
            self.ai_api_key_input = Some(cx.new(|cx| InputState::new(window, cx).masked(true)));
        }
        self.start_sync_monitor(cx);
        if self.filter_input.is_none() {
            self.filter_input = Some(cx.new(|cx| InputState::new(window, cx)));
        }
        if self.filter_subscription.is_none() {
            let filter_input = self.filter_input.as_ref().unwrap().clone();
            let workspace = cx.entity();
            self.filter_subscription = Some(cx.subscribe(
                &filter_input,
                move |_, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        let _ = workspace.update(cx, |state, cx| {
                            state.page_offset = 0;
                            state.grid_total_rows = None;
                            state.apply_filter(cx);
                        });
                    }
                },
            ));
        }
        if self.condition_value_input.is_none() {
            self.condition_value_input = Some(cx.new(|cx| InputState::new(window, cx)));
        }
        if self.object_filter_input.is_none() {
            self.object_filter_input = Some(cx.new(|cx| InputState::new(window, cx)));
        }
        if self.history_filter_input.is_none() {
            self.history_filter_input = Some(cx.new(|cx| InputState::new(window, cx)));
        }
        if self.snippet_name_input.is_none() {
            self.snippet_name_input = Some(cx.new(|cx| InputState::new(window, cx)));
        }
        if self.find_input.is_none() {
            self.find_input = Some(cx.new(|cx| InputState::new(window, cx)));
        }
        if self.replace_input.is_none() {
            self.replace_input = Some(cx.new(|cx| InputState::new(window, cx)));
        }
        if self.palette_input.is_none() {
            self.palette_input = Some(cx.new(|cx| InputState::new(window, cx)));
        }
        if self.grid_edit_input.is_none() {
            self.grid_edit_input = Some(cx.new(|cx| InputState::new(window, cx)));
        }
        if self.ddl_table_input.is_none() {
            self.ddl_table_input = Some(cx.new(|cx| InputState::new(window, cx)));
        }
        if self.ddl_column_input.is_none() {
            self.ddl_column_input = Some(cx.new(|cx| InputState::new(window, cx)));
        }
        if self.ddl_index_input.is_none() {
            self.ddl_index_input = Some(cx.new(|cx| InputState::new(window, cx)));
        }
        let input = self.input.as_ref().unwrap().clone();
        if self.draft_subscription.is_none() {
            let revision = self.draft_revision.clone();
            let runtime = self.runtime.clone();
            let notice = self.notice.clone();
            let draft_tabs = self
                .query_tabs
                .iter()
                .enumerate()
                .filter(|(_, tab)| !tab.is_welcome)
                .map(|(index, tab)| (index, tab.state.clone()))
                .collect::<Vec<_>>();
            let active_draft_index = draft_tabs
                .iter()
                .position(|(index, _)| *index == self.active_tab_index);
            self.draft_subscription = Some(cx.subscribe(
                &input,
                move |_, editor, event: &InputEvent, cx| {
                    if !matches!(event, InputEvent::Change) {
                        return;
                    }
                    let current_sql = editor.read(cx).value().to_string();
                    let mut drafts = draft_tabs
                        .iter()
                        .map(|(_, tab)| tab.read(cx).value().to_string())
                        .collect::<Vec<_>>();
                    if let Some(active) = active_draft_index.and_then(|index| drafts.get_mut(index))
                    {
                        *active = current_sql;
                    }
                    let current_revision = revision.fetch_add(1, Ordering::Relaxed) + 1;
                    let latest_revision = revision.clone();
                    let runtime = runtime.clone();
                    let notice = notice.clone();
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(300))
                            .await;
                        if latest_revision.load(Ordering::Relaxed) != current_revision {
                            return;
                        }
                        let result = runtime
                            .run_blocking(move || {
                                crate::config::settings::save_drafts_if_current(
                                    &drafts,
                                    current_revision,
                                    &latest_revision,
                                )
                            })
                            .await;
                        if let Err(error) = result {
                            *notice.lock().unwrap() = format!("Could not save SQL drafts: {error}");
                            let _ = this.update(cx, |_, cx| cx.notify());
                        }
                    })
                    .detach();
                },
            ));
        }
        let entity = cx.entity();
        let uri_editor = Input::new(self.uri_input.as_ref().unwrap());
        let folder_editor = Input::new(self.folder_input.as_ref().unwrap());
        let font_family_editor = Input::new(self.font_family_input.as_ref().unwrap());
        let connection_file_editor = Input::new(self.connection_file_input.as_ref().unwrap());
        let apply_font_entity = entity.clone();
        let apply_font_button = div()
            .id("apply-editor-font-family")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child(format!("Apply font · {}", self.editor_font_family))
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                let family = apply_font_entity
                    .read(app)
                    .font_family_input
                    .as_ref()
                    .map(|input| input.read(app).value().to_string())
                    .unwrap_or_default();
                apply_font_entity
                    .update(app, |state, cx| state.apply_editor_font_family(family, cx));
            });
        let add_entity = entity.clone();
        let add_button = div()
            .id("add-connection")
            .px_2()
            .py_1()
            .mt_2()
            .rounded_md()
            .bg(theme_rgb(0x315cba))
            .cursor_pointer()
            .text_xs()
            .child("＋ Add connection from URI")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                add_entity.update(app, |s, cx| s.add_connection(window, cx));
            });
        let export_connections_entity = entity.clone();
        let export_connections_button = div()
            .id("export-connections")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Export connections")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                export_connections_entity.update(app, |s, cx| s.export_connection_configs(cx));
            });
        let import_connections_entity = entity.clone();
        let import_connections_button = div()
            .id("import-connections")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Import TOML")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                import_connections_entity.update(app, |s, cx| s.import_connection_configs(cx));
            });
        let export_picker_entity = entity.clone();
        let export_picker_button = div()
            .id("export-connections-picker")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Save As…")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                let directory = connection::config_path()
                    .ok()
                    .and_then(|path| path.parent().map(std::path::Path::to_path_buf))
                    .unwrap_or_else(std::env::temp_dir);
                let receiver = app.prompt_for_new_path(&directory, Some("connections.toml"));
                let _ = export_picker_entity.update(app, |_, cx| {
                    cx.spawn(async move |this, cx| match receiver.await {
                        Ok(Ok(Some(path))) => {
                            let _ = this.update(cx, |state, cx| {
                                state.export_connection_configs_to(path, cx)
                            });
                        }
                        Ok(Err(error)) => {
                            let _ = this.update(cx, |state, cx| {
                                *state.notice.lock().unwrap() =
                                    format!("Could not open save dialog: {error}");
                                cx.notify();
                            });
                        }
                        Err(error) => {
                            let _ = this.update(cx, |state, cx| {
                                *state.notice.lock().unwrap() =
                                    format!("Save dialog failed: {error}");
                                cx.notify();
                            });
                        }
                        Ok(Ok(None)) => {}
                    })
                    .detach();
                });
            });
        let import_picker_entity = entity.clone();
        let import_picker_button = div()
            .id("import-connections-picker")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Browse…")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                let receiver = app.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Import connection configuration".into()),
                });
                let _ = import_picker_entity.update(app, |_, cx| {
                    cx.spawn(async move |this, cx| match receiver.await {
                        Ok(Ok(Some(paths))) => {
                            if let Some(path) = paths.into_iter().next() {
                                let _ = this.update(cx, |state, cx| {
                                    state.import_connection_configs_from(path, cx)
                                });
                            }
                        }
                        Ok(Err(error)) => {
                            let _ = this.update(cx, |state, cx| {
                                *state.notice.lock().unwrap() =
                                    format!("Could not open file picker: {error}");
                                cx.notify();
                            });
                        }
                        Err(error) => {
                            let _ = this.update(cx, |state, cx| {
                                *state.notice.lock().unwrap() =
                                    format!("File picker failed: {error}");
                                cx.notify();
                            });
                        }
                        Ok(Ok(None)) => {}
                    })
                    .detach()
                });
            });
        let mut connection_names = Vec::new();
        if self.sidebar_visible {
            let mut grouped_connections: BTreeMap<String, Vec<(usize, &ConnectionConfig)>> =
                BTreeMap::new();
            for (index, config) in self.configs.iter().enumerate() {
                grouped_connections
                    .entry(config.folder.clone().unwrap_or_else(|| "Ungrouped".into()))
                    .or_default()
                    .push((index, config));
            }
            let folder_input = self.folder_input.as_ref().unwrap().clone();
            for (folder, configs) in grouped_connections {
                let is_collapsed = self.collapsed_connection_folders.contains(&folder);
                let folder_owner = entity.clone();
                let folder_for_toggle = folder.clone();
                connection_names.push(
                    div()
                        .id(format!("connection-folder-{folder}"))
                        .mt_2()
                        .mb_1()
                        .px_1()
                        .text_xs()
                        .font_semibold()
                        .text_color(theme_rgb(0x9ca3af))
                        .cursor_pointer()
                        .child(format!("{} {folder}", if is_collapsed { "▸" } else { "▾" }))
                        .drag_over::<String>(|this, _, _, _| this.bg(theme_rgb(0x354b68)))
                        .on_drop({
                            let owner = entity.clone();
                            let folder = folder.clone();
                            move |source_id: &String, _, app| {
                                owner.update(app, |state, cx| {
                                    state.move_connection_to_folder(source_id, &folder, cx)
                                });
                            }
                        })
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            folder_owner.update(app, |state, cx| {
                                if !state
                                    .collapsed_connection_folders
                                    .remove(&folder_for_toggle)
                                {
                                    state
                                        .collapsed_connection_folders
                                        .insert(folder_for_toggle.clone());
                                }
                                cx.notify();
                            });
                        })
                        .into_any_element(),
                );
                if is_collapsed {
                    continue;
                }
                for (i, c) in configs {
                    let label = if i == 0 {
                        "◉ Example SQLite · Local".into()
                    } else {
                        format!("● {} · {} · TLS {}", c.name, c.environment, c.ssl_mode)
                    };
                    let entity = entity.clone();
                    let test_entity = entity.clone();
                    let environment_entity = entity.clone();
                    let custom_environment_entity = entity.clone();
                    let folder_entity = entity.clone();
                    let duplicate_entity = entity.clone();
                    let drop_entity = entity.clone();
                    let drag_id = c.id.clone();
                    let target_id = c.id.clone();
                    let folder_input = folder_input.clone();
                    let custom_environment_input = folder_input.clone();
                    let connect_item = div()
                        .id(format!("connection-{i}"))
                        .px_2()
                        .py_2()
                        .rounded_md()
                        .hover(|s| s.bg(theme_rgb(0x252a33)))
                        .cursor_pointer()
                        .text_sm()
                        .text_color(environment_color(&c.environment))
                        .child(label)
                        .on_drag(drag_id, |_, _, _, cx| cx.new(|_| Empty))
                        .drag_over::<String>(|this, _, _, _| this.bg(theme_rgb(0x354b68)))
                        .on_drop(move |source_id: &String, _, app| {
                            drop_entity.update(app, |state, cx| {
                                state.reorder_connection_before(source_id, &target_id, cx)
                            });
                        })
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            entity.update(app, |s, cx| s.connect(i, cx));
                        });
                    let test = div()
                        .id(format!("test-connection-{i}"))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .text_xs()
                        .cursor_pointer()
                        .child("Test")
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            test_entity.update(app, |s, cx| s.test_connection(i, cx));
                        });
                    let environment = div()
                        .id(format!("environment-{i}"))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .text_xs()
                        .text_color(environment_color(&c.environment))
                        .cursor_pointer()
                        .child("Env")
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            environment_entity.update(app, |s, cx| s.cycle_environment(i, cx));
                        });
                    let custom_environment = div()
                        .id(format!("custom-environment-{i}"))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .text_xs()
                        .cursor_pointer()
                        .child("Set env")
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            let value = custom_environment_input.read(app).value().to_string();
                            custom_environment_entity
                                .update(app, |s, cx| s.set_custom_environment(i, value, cx));
                        });
                    let move_folder = div()
                        .id(format!("folder-connection-{i}"))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .text_xs()
                        .cursor_pointer()
                        .child("Move")
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            let folder = folder_input.read(app).value().to_string();
                            folder_entity
                                .update(app, |s, cx| s.set_connection_folder(i, folder, cx));
                        });
                    let duplicate = div()
                        .id(format!("duplicate-connection-{i}"))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .text_xs()
                        .cursor_pointer()
                        .child("Clone")
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            duplicate_entity.update(app, |s, cx| s.duplicate_connection(i, cx));
                        });
                    connection_names.push(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(connect_item)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(move_folder)
                                    .child(duplicate)
                                    .child(environment)
                                    .child(custom_environment)
                                    .child(test),
                            )
                            .into_any_element(),
                    );
                }
            }
        }
        let object_filter_editor = Input::new(self.object_filter_input.as_ref().unwrap());
        let object_filter = self
            .object_filter_input
            .as_ref()
            .unwrap()
            .read(cx)
            .value()
            .to_string();
        let tables = self.objects.lock().unwrap().clone();
        let view_names = self.object_views.lock().unwrap().clone();
        let indexes = self.object_indexes.lock().unwrap().clone();
        let functions = self.object_functions.lock().unwrap().clone();
        let table_rows = tables
            .iter()
            .filter(|table| fuzzy_match(&object_filter, table))
            .map(|table| {
                let table = table.clone();
                let is_view = view_names.contains(&table);
                let owner = entity.clone();
                div()
                    .id(format!("table-{table}"))
                    .pl_4()
                    .py_1()
                    .text_xs()
                    .text_color(theme_rgb(0xb6c0d1))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme_rgb(0x252a33)))
                    .child(format!("{} {table}", if is_view { "◈" } else { "▦" }))
                    .on_click(
                        move |event: &ClickEvent, window: &mut Window, app: &mut App| {
                            let open_data = event.click_count() >= 2;
                            owner.update(app, |workspace, cx| {
                                workspace.open_sidebar_table(&table, open_data, window, cx);
                            });
                        },
                    )
            });
        let new_tab_entity = entity.clone();
        let new_tab_button = div()
            .id("new-query-tab")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .text_xs()
            .cursor_pointer()
            .child("+")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                new_tab_entity.update(app, |state, cx| state.new_query_tab(window, cx));
            });
        let dock_area_element = self
            .dock_area
            .clone()
            .map(IntoElement::into_any_element)
            .unwrap_or_else(|| div().into_any_element());
        let palette_editor = Input::new(self.palette_input.as_ref().unwrap());
        let palette_query = self
            .palette_input
            .as_ref()
            .unwrap()
            .read(cx)
            .value()
            .to_string()
            .to_lowercase();
        let entity_run = entity.clone();
        let run = div()
            .id("run-query")
            .px_3()
            .py_2()
            .rounded_md()
            .bg(theme_rgb(0x315cba))
            .cursor_pointer()
            .text_sm()
            .child("▶ Run  ⌘↵")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                entity_run.update(app, |s, cx| s.run_query(cx, false, None));
            });
        let entity_cancel = entity.clone();
        let cancel_button = div()
            .id("cancel-query")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x7a3e32))
            .cursor_pointer()
            .text_xs()
            .child(if self.export_cancel.is_some() {
                "■ Cancel export"
            } else if self.restore_cancel.is_some() {
                "■ Cancel restore"
            } else {
                "■ Stop"
            })
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                entity_cancel.update(app, |s, _| s.cancel_query());
            });
        let find_owner = entity.clone();
        let find_toggle_button = div()
            .id("toggle-find-replace")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child(if self.find_replace_open {
                "Hide Find/Replace"
            } else {
                "Find/Replace"
            })
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                find_owner.update(app, |state, cx| {
                    state.find_replace_open = !state.find_replace_open;
                    cx.notify();
                });
            });
        let find_next_owner = entity.clone();
        let find_next_button = div()
            .id("find-next")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x315cba))
            .cursor_pointer()
            .text_xs()
            .child("Find next")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                find_next_owner.update(app, |state, cx| state.find_next(window, cx));
            });
        let select_matches_owner = entity.clone();
        let select_matches_button = div()
            .id("select-all-matches")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Select all matches")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                select_matches_owner.update(app, |state, cx| state.select_all_matches(window, cx));
            });
        let replace_current_owner = entity.clone();
        let replace_current_button = div()
            .id("replace-current")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Replace")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                replace_current_owner.update(app, |state, cx| state.replace_current(window, cx));
            });
        let replace_all_owner = entity.clone();
        let replace_all_button = div()
            .id("replace-all")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Replace all")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                replace_all_owner.update(app, |state, cx| state.replace_all(window, cx));
            });
        let find_mode_owner = entity.clone();
        let find_mode_button = div()
            .id("toggle-find-regex")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child(if self.find_regex {
                "Regex: on"
            } else {
                "Regex: off"
            })
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                find_mode_owner.update(app, |state, cx| {
                    state.find_regex = !state.find_regex;
                    cx.notify();
                });
            });
        let case_mode_owner = entity.clone();
        let find_case_button = div()
            .id("toggle-find-case")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child(if self.find_case_sensitive {
                "Case: on"
            } else {
                "Case: off"
            })
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                case_mode_owner.update(app, |state, cx| {
                    state.find_case_sensitive = !state.find_case_sensitive;
                    cx.notify();
                });
            });
        let find_replace_panel = if self.find_replace_open {
            div()
                .flex()
                .items_center()
                .gap_2()
                .rounded_md()
                .bg(theme_rgb(0x191c22))
                .p_2()
                .child(
                    div()
                        .w(px(200.))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme_rgb(0x9ca3af))
                                .child("Find"),
                        )
                        .child(Input::new(self.find_input.as_ref().unwrap())),
                )
                .child(
                    div()
                        .w(px(200.))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme_rgb(0x9ca3af))
                                .child("Replace with"),
                        )
                        .child(Input::new(self.replace_input.as_ref().unwrap())),
                )
                .child(find_next_button)
                .child(select_matches_button)
                .child(replace_current_button)
                .child(replace_all_button)
                .child(find_mode_button)
                .child(find_case_button)
        } else {
            div().h(px(0.))
        };
        let format_entity = entity.clone();
        let format_button = div()
            .id("format-sql")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Format SQL")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                format_entity.update(app, |s, cx| s.format_active_query(window, cx));
            });
        let formatter_case_entity = entity.clone();
        let formatter_case_button = div()
            .id("formatter-keyword-case")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child(if self.formatter_lowercase_keywords {
                "Keywords lower"
            } else {
                "Keywords UPPER"
            })
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                formatter_case_entity.update(app, |state, cx| state.cycle_formatter_case(cx))
            });
        let formatter_indent_entity = entity.clone();
        let formatter_indent_button = div()
            .id("formatter-indent-width")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child(format!("Indent {}", self.formatter_indent_width))
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                formatter_indent_entity.update(app, |state, cx| state.cycle_formatter_indent(cx))
            });
        let explain_entity = entity.clone();
        let explain_button = div()
            .id("explain-query")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Explain")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                explain_entity.update(app, |state, cx| state.run_explain(false, cx))
            });
        let analyze_entity = entity.clone();
        let analyze_button = div()
            .id("explain-analyze-query")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x7a3e32))
            .cursor_pointer()
            .text_xs()
            .child("Analyze · executes query")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                analyze_entity.update(app, |state, cx| state.run_explain(true, cx))
            });
        let palette_toggle = entity.clone();
        let palette_button = div()
            .id("palette-toggle")
            .px_2()
            .text_xs()
            .cursor_pointer()
            .child("⌘ K  Commands")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                palette_toggle.update(app, |s, cx| {
                    s.palette_open = !s.palette_open;
                    cx.notify();
                });
            });
        let plugin_toggle = entity.clone();
        let plugin_button = div()
            .id("plugin-manager-toggle")
            .px_2()
            .text_xs()
            .cursor_pointer()
            .child("Plugins")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                plugin_toggle.update(app, |workspace, cx| workspace.toggle_plugin_manager(cx));
            });
        let shortcut_toggle = entity.clone();
        let shortcut_button = div()
            .id("shortcut-settings-toggle")
            .px_2()
            .text_xs()
            .cursor_pointer()
            .child("⌨ Shortcuts")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                shortcut_toggle.update(app, |workspace, cx| {
                    workspace.plugin_manager_open = false;
                    workspace.shortcut_overrides_open = !workspace.shortcut_overrides_open;
                    cx.notify();
                });
            });
        let theme_entity = entity.clone();
        let theme_button = div()
            .id("toggle-theme")
            .px_2()
            .text_xs()
            .cursor_pointer()
            .child(if self.follow_system_theme {
                "◐ System"
            } else if self.light_theme {
                "☾ Dark"
            } else {
                "☼ Light"
            })
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                theme_entity.update(app, |s, cx| s.toggle_theme(cx));
            });
        let font_entity = entity.clone();
        let font_button = div()
            .id("cycle-editor-font")
            .px_2()
            .text_xs()
            .cursor_pointer()
            .child(format!("Editor {}px", self.editor_font_size))
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                font_entity.update(app, |s, cx| s.cycle_editor_font_size(cx));
            });
        let density_entity = entity.clone();
        let density_button = div()
            .id("cycle-grid-density")
            .px_2()
            .text_xs()
            .cursor_pointer()
            .child(format!("Rows {}px", self.grid_row_height))
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                density_entity.update(app, |s, cx| s.cycle_grid_row_height(cx));
            });
        let dock_toggle_button =
            |id: &'static str, label: &'static str, placement: DockPlacement| {
                let owner = entity.clone();
                div()
                    .id(id)
                    .px_2()
                    .text_xs()
                    .cursor_pointer()
                    .child(label)
                    .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                        let _ = owner.update(app, |workspace, cx| {
                            if let Some(area) = workspace.dock_area.clone() {
                                area.update(cx, |area, cx| area.toggle_dock(placement, window, cx));
                            }
                        });
                    })
            };
        let left_dock_button =
            dock_toggle_button("toggle-left-dock", "◧ Left", DockPlacement::Left);
        let right_dock_button =
            dock_toggle_button("toggle-right-dock", "◨ Inspector", DockPlacement::Right);
        let bottom_dock_button =
            dock_toggle_button("toggle-bottom-dock", "▱ Log", DockPlacement::Bottom);
        let database_entity = entity.clone();
        let database_label = self.active.as_ref().map_or_else(
            || "Database".to_string(),
            |active| {
                format!(
                    "{} ▾",
                    active
                        .config
                        .database
                        .as_deref()
                        .unwrap_or(match active.config.kind {
                            DatabaseKind::Clickhouse => "default",
                            DatabaseKind::Redis => "0",
                            DatabaseKind::SqlServer => "master",
                            DatabaseKind::MongoDb => "test",
                            _ => "main",
                        })
                )
            },
        );
        let database_button = div()
            .id("switch-database")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child(database_label)
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                database_entity.update(app, |s, cx| s.switch_database(cx));
            });
        let connection_entity = entity.clone();
        let connection_label = self.active.as_ref().map_or_else(
            || "Select connection ▾".to_string(),
            |active| format!("● {} · {} ▾", active.config.name, active.config.environment),
        );
        let connection_button = div()
            .id("switch-connection")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .when_some(
                self.active
                    .as_ref()
                    .map(|active| environment_color(&active.config.environment)),
                |button, color| button.text_color(color),
            )
            .child(connection_label)
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                connection_entity.update(app, |state, cx| {
                    state.palette_open = true;
                    if let Some(input) = &state.palette_input {
                        input.update(cx, |input, cx| input.set_value("", window, cx));
                    }
                    cx.notify();
                });
            });
        let filter_editor = Input::new(self.filter_input.as_ref().unwrap());
        let condition_columns = self
            .results
            .lock()
            .unwrap()
            .get(self.selected_result)
            .map(|result| {
                result
                    .columns
                    .iter()
                    .map(|column| column.name.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let condition_column_label = self
            .condition_column
            .as_ref()
            .filter(|column| condition_columns.contains(column))
            .cloned()
            .or_else(|| condition_columns.first().cloned())
            .unwrap_or_else(|| "Column".into());
        let condition_operators = [
            "=",
            "!=",
            ">",
            "<",
            ">=",
            "<=",
            "LIKE",
            "IN",
            "IS NULL",
            "IS NOT NULL",
        ];
        let condition_operator =
            condition_operators[self.condition_operator % condition_operators.len()];
        let condition_column_entity = entity.clone();
        let condition_column_button = div()
            .id("condition-column")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child(format!("{condition_column_label} ▾"))
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                condition_column_entity.update(app, |state, cx| {
                    let columns = state
                        .results
                        .lock()
                        .unwrap()
                        .get(state.selected_result)
                        .map(|result| {
                            result
                                .columns
                                .iter()
                                .map(|column| column.name.clone())
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    if !columns.is_empty() {
                        let next = state
                            .condition_column
                            .as_ref()
                            .and_then(|current| columns.iter().position(|column| column == current))
                            .map(|index| (index + 1) % columns.len())
                            .unwrap_or(0);
                        state.condition_column = Some(columns[next].clone());
                    }
                    cx.notify();
                });
            });
        let condition_operator_entity = entity.clone();
        let condition_operator_button = div()
            .id("condition-operator")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child(format!("{condition_operator} ▾"))
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                condition_operator_entity.update(app, |state, cx| {
                    state.condition_operator = (state.condition_operator + 1) % 10;
                    cx.notify();
                });
            });
        let condition_value_editor = Input::new(self.condition_value_input.as_ref().unwrap());
        let condition_add_entity = entity.clone();
        let add_condition_button = div()
            .id("add-visual-condition")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x315cba))
            .cursor_pointer()
            .text_xs()
            .child("Add condition")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                condition_add_entity.update(app, |state, cx| {
                    if state.is_running
                        || state.is_importing
                        || state.export_cancel.is_some()
                        || state.has_grid_drafts()
                    {
                        *state.notice.lock().unwrap() =
                            "Finish the current operation and commit or discard grid changes before filtering"
                                .into();
                        cx.notify();
                        return;
                    }
                    let columns = state
                        .results
                        .lock()
                        .unwrap()
                        .get(state.selected_result)
                        .map(|result| {
                            result
                                .columns
                                .iter()
                                .map(|column| column.name.clone())
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    let Some(column) = state
                        .condition_column
                        .clone()
                        .filter(|value| columns.contains(value))
                        .or_else(|| columns.first().cloned())
                    else {
                        return;
                    };
                    let operator =
                        condition_operators[state.condition_operator % condition_operators.len()];
                    let kind = state
                        .active
                        .as_ref()
                        .map(|active| active.config.kind.clone())
                        .unwrap_or(DatabaseKind::Sqlite);
                    let identifier = quote_filter_identifier(&kind, &column);
                    let value = state
                        .condition_value_input
                        .as_ref()
                        .map(|input| input.read(cx).value().to_string())
                        .unwrap_or_default();
                    let condition = match operator {
                        "IS NULL" | "IS NOT NULL" => format!("{identifier} {operator}"),
                        "IN" => {
                            let values = value
                                .split(',')
                                .map(str::trim)
                                .filter(|value| !value.is_empty())
                                .map(|value| format!("'{}'", value.replace('\'', "''")))
                                .collect::<Vec<_>>();
                            if values.is_empty() {
                                return;
                            }
                            format!("{identifier} IN ({})", values.join(", "))
                        }
                        _ if value.is_empty() => return,
                        "LIKE" => format!("{identifier} LIKE '%{}%'", value.replace('\'', "''")),
                        _ => format!("{identifier} {operator} '{}'", value.replace('\'', "''")),
                    };
                    state.visual_conditions.push(condition);
                    state.page_offset = 0;
                    state.grid_total_rows = None;
                    state.apply_filter(cx);
                });
            });
        let clear_conditions_entity = entity.clone();
        let clear_conditions_button = div()
            .id("clear-visual-conditions")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child(format!("Clear ({})", self.visual_conditions.len()))
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                clear_conditions_entity.update(app, |state, cx| {
                    if state.is_running
                        || state.is_importing
                        || state.export_cancel.is_some()
                        || state.has_grid_drafts()
                    {
                        *state.notice.lock().unwrap() =
                            "Finish the current operation and commit or discard grid changes before filtering"
                                .into();
                        cx.notify();
                        return;
                    }
                    state.visual_conditions.clear();
                    state.page_offset = 0;
                    state.grid_total_rows = None;
                    state.apply_filter(cx);
                });
            });
        let structure_entity = entity.clone();
        let structure_button = div()
            .id("show-structure")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Structure")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                structure_entity.update(app, |s, cx| {
                    s.center_view = 0;
                    s.select_center_view(2, window, cx);
                });
            });
        let new_table_owner = entity.clone();
        let new_table_button = div()
            .id("designer-new-table")
            .px_2()
            .py_1()
            .mt_2()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Design new table")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                new_table_owner.update(app, |state, cx| state.open_ddl_designer(true, window, cx));
            });
        let add_column_owner = entity.clone();
        let add_column_button = div()
            .id("designer-add-column")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Design table change")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                add_column_owner
                    .update(app, |state, cx| state.open_ddl_designer(false, window, cx));
            });
        let ddl_designer = if self.ddl_draft_open {
            let table_editor = Input::new(self.ddl_table_input.as_ref().unwrap());
            let column_editor = Input::new(self.ddl_column_input.as_ref().unwrap());
            let index_editor = Input::new(self.ddl_index_input.as_ref().unwrap());
            let add_owner = entity.clone();
            let add_button = div()
                .id("designer-stage-column")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x315cba))
                .cursor_pointer()
                .text_xs()
                .child("Add column draft")
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    add_owner.update(app, |state, cx| state.add_ddl_column(cx))
                });
            let modify_column_owner = entity.clone();
            let modify_column_button = div()
                .id("designer-stage-column-change")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x315cba))
                .cursor_pointer()
                .text_xs()
                .child("Stage rename/type change")
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    modify_column_owner.update(app, |state, cx| state.add_ddl_column_change(cx))
                });
            let add_index_owner = entity.clone();
            let add_index_button = div()
                .id("designer-stage-index")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x315cba))
                .cursor_pointer()
                .text_xs()
                .child("Add index draft")
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    add_index_owner.update(app, |state, cx| state.add_ddl_index(cx))
                });
            let apply_owner = entity.clone();
            let apply_button = div()
                .id("designer-apply")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x315cba))
                .cursor_pointer()
                .text_xs()
                .child("Apply preview SQL")
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    apply_owner.update(app, |state, cx| state.apply_ddl_draft(cx))
                });
            let cancel_owner = entity.clone();
            let cancel_button = div()
                .id("designer-cancel")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x252a33))
                .cursor_pointer()
                .text_xs()
                .child("Cancel draft")
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    cancel_owner.update(app, |state, cx| {
                        state.ddl_draft_open = false;
                        state.ddl_columns.clear();
                        state.ddl_column_changes.clear();
                        state.ddl_drop_columns.clear();
                        state.ddl_indexes.clear();
                        state.ddl_drop_indexes.clear();
                        cx.notify();
                    })
                });
            let ddl_target = self
                .ddl_table_input
                .as_ref()
                .map(|input| input.read(cx).value().trim().to_owned())
                .unwrap_or_default();
            let ddl_schema_columns = if self.ddl_new_table {
                Vec::new()
            } else {
                self.schema
                    .lock()
                    .unwrap()
                    .as_ref()
                    .filter(|schema| schema.name == ddl_target)
                    .map(|schema| {
                        schema
                            .columns
                            .iter()
                            .map(|column| column.name.clone())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            };
            let ddl_schema_indexes = if self.ddl_new_table {
                Vec::new()
            } else {
                self.schema
                    .lock()
                    .unwrap()
                    .as_ref()
                    .filter(|schema| schema.name == ddl_target)
                    .map(|schema| {
                        schema
                            .indexes
                            .iter()
                            .map(|index| index.name.clone())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            };
            let drop_column_controls = ddl_schema_columns
                .into_iter()
                .map(|column| {
                    let owner = entity.clone();
                    let marked = self.ddl_drop_columns.contains(&column);
                    div()
                        .id(format!("designer-drop-{column}"))
                        .px_1()
                        .py_1()
                        .rounded_sm()
                        .bg(if marked {
                            theme_rgb(0x7a3e32)
                        } else {
                            theme_rgb(0x252a33)
                        })
                        .cursor_pointer()
                        .text_xs()
                        .child(if marked {
                            format!("Keep column: {column}")
                        } else {
                            format!("Stage drop: {column}")
                        })
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            owner.update(app, |state, cx| {
                                if let Some(index) = state
                                    .ddl_drop_columns
                                    .iter()
                                    .position(|name| name == &column)
                                {
                                    state.ddl_drop_columns.remove(index);
                                } else {
                                    state.ddl_drop_columns.push(column.clone());
                                }
                                cx.notify();
                            })
                        })
                })
                .collect::<Vec<_>>();
            let drop_index_controls = ddl_schema_indexes
                .into_iter()
                .map(|index| {
                    let owner = entity.clone();
                    let marked = self.ddl_drop_indexes.contains(&index);
                    div()
                        .id(format!("designer-drop-index-{index}"))
                        .px_1()
                        .py_1()
                        .rounded_sm()
                        .bg(if marked {
                            theme_rgb(0x7a3e32)
                        } else {
                            theme_rgb(0x252a33)
                        })
                        .cursor_pointer()
                        .text_xs()
                        .child(if marked {
                            format!("Keep index: {index}")
                        } else {
                            format!("Stage drop index: {index}")
                        })
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            owner.update(app, |state, cx| {
                                if let Some(position) = state
                                    .ddl_drop_indexes
                                    .iter()
                                    .position(|name| name == &index)
                                {
                                    state.ddl_drop_indexes.remove(position);
                                } else {
                                    state.ddl_drop_indexes.push(index.clone());
                                }
                                cx.notify();
                            })
                        })
                })
                .collect::<Vec<_>>();
            let preview = self
                .ddl_preview(cx)
                .unwrap_or_else(|| "Add a table name and column draft to preview SQL".into());
            div()
                .mt_2()
                .p_2()
                .rounded_md()
                .bg(theme_rgb(0x20242c))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .child(if self.ddl_new_table {
                            "New table draft"
                        } else {
                            "Table alteration draft"
                        }),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme_rgb(0x9ca3af))
                        .child("Table name"),
                )
                .child(div().h(px(28.)).child(table_editor))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme_rgb(0x9ca3af))
                        .child("Column definition · name TYPE"),
                )
                .child(div().h(px(28.)).child(column_editor))
                .child(add_button)
                .child(
                    div()
                        .text_xs()
                        .text_color(theme_rgb(0x9ca3af))
                        .child("Change · RENAME old TO new, or TYPE column NEW_TYPE"),
                )
                .child(modify_column_button)
                .child(
                    div()
                        .text_xs()
                        .text_color(theme_rgb(0x9ca3af))
                        .child("Index · name (column1, column2); prefix UNIQUE for unique"),
                )
                .child(div().h(px(28.)).child(index_editor))
                .child(add_index_button)
                .children(drop_column_controls)
                .children(drop_index_controls)
                .children(self.ddl_columns.iter().map(|column| {
                    div()
                        .text_xs()
                        .text_color(theme_rgb(0xb6c0d1))
                        .child(format!("+ {column}"))
                }))
                .children(self.ddl_column_changes.iter().map(|change| {
                    let description = match change {
                        DdlColumnChange::Rename { old_name, new_name } => {
                            format!("Rename {old_name} → {new_name}")
                        }
                        DdlColumnChange::Type { name, data_type } => {
                            format!("Change {name} type → {data_type}")
                        }
                        DdlColumnChange::Nullable { name, nullable } => {
                            format!(
                                "Set {name} {}",
                                if *nullable {
                                    "nullable"
                                } else {
                                    "not nullable"
                                }
                            )
                        }
                        DdlColumnChange::Default { name, value } => format!(
                            "Set {name} default → {}",
                            value.as_deref().unwrap_or("(none)")
                        ),
                    };
                    div()
                        .text_xs()
                        .text_color(theme_rgb(0xb6c0d1))
                        .child(description)
                }))
                .children(self.ddl_indexes.iter().map(|(name, columns, unique)| {
                    div()
                        .text_xs()
                        .text_color(theme_rgb(0xb6c0d1))
                        .child(format!(
                            "+ {}index {name} ({})",
                            if *unique { "UNIQUE " } else { "" },
                            columns.join(", ")
                        ))
                }))
                .child(
                    div()
                        .max_h(px(110.))
                        .overflow_hidden()
                        .text_xs()
                        .font_family("monospace")
                        .child(preview),
                )
                .child(
                    div()
                        .flex()
                        .gap_1()
                        .child(apply_button)
                        .child(cancel_button),
                )
        } else {
            div().h(px(0.))
        };
        let copied_value = self
            .inspector
            .lock()
            .unwrap()
            .as_ref()
            .map(|(_, _, _, value, _)| value.clone());
        let selected_column = self
            .inspector
            .lock()
            .unwrap()
            .as_ref()
            .map(|(column, _, _, _, _)| column.clone());
        let column_is_hidden = selected_column
            .as_ref()
            .is_some_and(|column| self.hidden_columns.contains(column));
        let column_owner = entity.clone();
        let column_toggle_button = div()
            .id("toggle-selected-column")
            .px_2()
            .py_1()
            .mt_2()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child(if column_is_hidden {
                "Show selected column"
            } else {
                "Hide selected column"
            })
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                if let Some(column) = &selected_column {
                    column_owner.update(app, |state, cx| {
                        if !state.hidden_columns.remove(column) {
                            state.hidden_columns.insert(column.clone());
                        }
                        cx.notify();
                    });
                }
            });
        let copy_notice = self.notice.clone();
        let copy_button = div()
            .id("copy-inspected-cell")
            .px_2()
            .py_1()
            .mt_2()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Copy cell")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                if let Some(value) = &copied_value {
                    app.write_to_clipboard(value.clone().into());
                    *copy_notice.lock().unwrap() = "Cell copied to clipboard".into();
                } else {
                    *copy_notice.lock().unwrap() = "Select a result cell first".into();
                }
            });
        let copied_row = self.selected_row.lock().unwrap().clone();
        let selected_grid_range = *self.selected_grid_range.lock().unwrap();
        let selected_row_count =
            selected_grid_range.map_or(0, |(start, end, _, _)| end.saturating_sub(start) + 1);
        let selected_column_count =
            selected_grid_range.map_or(0, |(_, _, start, end)| end.saturating_sub(start) + 1);
        let copied_rows = selected_grid_range
            .as_ref()
            .and_then(|(start, end, column_start, column_end)| {
                let results = self.results.lock().unwrap();
                let result =
                    results.get(self.selected_result.min(results.len().saturating_sub(1)))?;
                let offset = self.page_offset as usize;
                let first = start.saturating_sub(offset);
                let last = end
                    .saturating_sub(offset)
                    .min(result.rows.len().saturating_sub(1));
                let single_cell_selection = start == end && column_start == column_end;
                let first_column = if single_cell_selection {
                    0
                } else {
                    *column_start
                };
                let last_column = if single_cell_selection {
                    result.columns.len().saturating_sub(1)
                } else {
                    (*column_end).min(result.columns.len().saturating_sub(1))
                };
                if first >= result.rows.len() || first > last || first_column > last_column {
                    return None;
                }
                let visible_columns = (first_column..=last_column)
                    .filter(|index| !self.hidden_columns.contains(&result.columns[*index].name))
                    .collect::<Vec<_>>();
                if visible_columns.is_empty() {
                    return None;
                }
                let rows = (first..=last)
                    .filter_map(|local_index| {
                        let absolute_index = offset.saturating_add(local_index);
                        if self.staged_row_deletions.contains_key(&absolute_index) {
                            return None;
                        }
                        let values = self
                            .staged_row_edits
                            .get(&absolute_index)
                            .map(|staged| staged.updated.clone())
                            .unwrap_or_else(|| result.rows[local_index].clone());
                        Some(
                            visible_columns
                                .iter()
                                .filter_map(|column| values.get(*column).cloned())
                                .collect::<Vec<_>>(),
                        )
                    })
                    .collect::<Vec<_>>();
                (!rows.is_empty()).then(|| {
                    (
                        visible_columns
                            .iter()
                            .map(|index| result.columns[*index].name.clone())
                            .collect::<Vec<_>>(),
                        rows,
                    )
                })
            })
            .or_else(|| copied_row.map(|(columns, values)| (columns, vec![values])));
        let row_copy_kind = self
            .active
            .as_ref()
            .map(|active| active.config.kind.clone())
            .unwrap_or(DatabaseKind::Sqlite);
        let row_copy_table = if self.grid_query {
            self.selected_table.lock().unwrap().clone()
        } else {
            None
        }
        .unwrap_or_else(|| "exported_data".into());
        let row_copy_schema = self
            .grid_query
            .then(|| self.schema.lock().unwrap().clone())
            .flatten();
        let row_copy_namespace = self.active.as_ref().and_then(|active| {
            (active.config.kind == DatabaseKind::Postgres)
                .then(|| active.config.schema.clone())
                .flatten()
        });
        let row_copy_buttons = [
            ("tsv", "Copy TSV"),
            ("csv", "Copy CSV"),
            ("json", "Copy JSON"),
            ("markdown", "Copy Markdown"),
            ("sql", "Copy SQL"),
        ]
        .into_iter()
        .map(|(format, label)| {
            let copied_rows = copied_rows.clone();
            let kind = row_copy_kind.clone();
            let table = row_copy_table.clone();
            let schema = row_copy_schema.clone();
            let namespace = row_copy_namespace.clone();
            let notice = self.notice.clone();
            div()
                .id(format!("copy-row-{format}"))
                .px_2()
                .py_1()
                .mt_2()
                .rounded_md()
                .bg(theme_rgb(0x252a33))
                .cursor_pointer()
                .text_xs()
                .child(label)
                .on_click(
                    move |_: &ClickEvent, _: &mut Window, app: &mut App| match &copied_rows {
                        Some((columns, rows)) => {
                            let copied = if table == "exported_data" {
                                format_rows_copy(format, columns, rows, &kind)
                            } else {
                                format_rows_copy_into_with_schema(
                                    format,
                                    columns,
                                    rows,
                                    &kind,
                                    &table,
                                    namespace.as_deref(),
                                    schema.as_ref(),
                                )
                            };
                            match copied {
                                Ok(text) => {
                                    app.write_to_clipboard(text.into());
                                    *notice.lock().unwrap() =
                                        format!("{} selected rows copied as {format}", rows.len());
                                }
                                Err(error) => {
                                    *notice.lock().unwrap() = format!("Copy failed: {error}")
                                }
                            }
                        }
                        None => {
                            *notice.lock().unwrap() = "Select one or more result rows first".into()
                        }
                    },
                )
        });
        let entity_filter = entity.clone();
        let apply_filter = div()
            .id("apply-filter")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x315cba))
            .cursor_pointer()
            .text_xs()
            .child("Apply WHERE")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                entity_filter.update(app, |s, cx| {
                    if s.is_running
                        || s.is_importing
                        || s.export_cancel.is_some()
                        || s.has_grid_drafts()
                    {
                        *s.notice.lock().unwrap() =
                            "Finish the current operation and commit or discard grid changes before filtering"
                                .into();
                        cx.notify();
                        return;
                    }
                    s.page_offset = 0;
                    s.grid_total_rows = None;
                    s.apply_filter(cx)
                });
            });
        let entity_prev = entity.clone();
        let prev_button = div()
            .id("page-prev")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("‹ Prev")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                entity_prev.update(app, |s, cx| s.change_page(-1, cx));
            });
        let entity_next = entity.clone();
        let next_button = div()
            .id("page-next")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Next ›")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                entity_next.update(app, |s, cx| s.change_page(1, cx));
            });
        let page_sizes = [100_u32, 200, 500, 1000].into_iter().map(|size| {
            let owner = entity.clone();
            div()
                .id(format!("page-size-{size}"))
                .px_1()
                .text_xs()
                .text_color(if self.page_size == size {
                    theme_rgb(0xe5e7eb)
                } else {
                    theme_rgb(0x9ca3af)
                })
                .cursor_pointer()
                .child(size.to_string())
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    owner.update(app, |s, cx| {
                                if s.is_running
                                    || s.is_importing
                                    || s.export_cancel.is_some()
                                    || s.has_grid_drafts()
                                {
                            *s.notice.lock().unwrap() =
                                        "Finish the current operation and commit or discard grid changes before changing page size"
                                    .into();
                            cx.notify();
                            return;
                        }
                        s.page_size = size;
                        s.page_offset = 0;
                        s.apply_filter(cx);
                    });
                })
        });
        let entity_confirm = entity.clone();
        let confirm_label = if self.danger_pending {
            if self.pending_restore_path.is_some() {
                "Confirm risky SQL restore"
            } else {
                "Confirm risky SQL"
            }
        } else {
            "Safe mode confirmation"
        };
        let confirm_button = div()
            .id("confirm-risky-query")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x7a3e32))
            .cursor_pointer()
            .text_xs()
            .child(confirm_label)
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                entity_confirm.update(app, |s, cx| {
                    if let Some(path) = s.pending_restore_path.clone() {
                        s.start_restore_sql_file(path, true, cx);
                    } else {
                        s.run_query(cx, true, None);
                    }
                });
            });
        let entity_csv = entity.clone();
        let csv_button = div()
            .id("export-csv")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Export CSV")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                entity_csv.update(app, |s, cx| s.export_current("csv", cx));
            });
        let entity_json = entity.clone();
        let json_button = div()
            .id("export-json")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Export JSON")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                entity_json.update(app, |s, cx| s.export_current("json", cx));
            });
        let entity_sql = entity.clone();
        let sql_button = div()
            .id("export-sql-insert")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Export SQL")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                entity_sql.update(app, |s, cx| s.export_current("sql", cx));
            });
        let entity_xlsx = entity.clone();
        let xlsx_button = div()
            .id("export-xlsx")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Export Excel")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                entity_xlsx.update(app, |state, cx| state.export_current("xlsx", cx));
            });
        let table_csv_entity = entity.clone();
        let table_csv_button = div()
            .id("export-table-csv")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Export table CSV")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                table_csv_entity.update(app, |s, cx| s.export_table(export::StreamFormat::Csv, cx));
            });
        let table_json_entity = entity.clone();
        let table_json_button = div()
            .id("export-table-json")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Export table JSON")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                table_json_entity
                    .update(app, |s, cx| s.export_table(export::StreamFormat::Json, cx));
            });
        let table_sql_entity = entity.clone();
        let table_sql_button = div()
            .id("export-table-sql")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Export table SQL")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                table_sql_entity.update(app, |s, cx| s.export_table(export::StreamFormat::Sql, cx));
            });
        let table_xlsx_entity = entity.clone();
        let table_xlsx_button = div()
            .id("export-table-xlsx")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Export table Excel")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                table_xlsx_entity.update(app, |state, cx| state.export_table_xlsx(cx));
            });
        let table_name_to_copy = self.selected_table.lock().unwrap().clone();
        let copy_table_notice = self.notice.clone();
        let copy_table_name_button = div()
            .id("copy-table-name")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Copy table name")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                if let Some(table) = &table_name_to_copy {
                    app.write_to_clipboard(table.clone().into());
                    *copy_table_notice.lock().unwrap() = "Table name copied".into();
                } else {
                    *copy_table_notice.lock().unwrap() = "Select a table first".into();
                }
            });
        let table_ddl_to_copy = self.schema.lock().unwrap().clone();
        let selected_table_for_ddl = self.selected_table.lock().unwrap().clone();
        let copy_ddl_notice = self.notice.clone();
        let copy_table_ddl_button = div()
            .id("copy-table-ddl")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Copy table DDL")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                if let Some(schema) = table_ddl_to_copy.as_ref().filter(|schema| {
                    selected_table_for_ddl.as_deref() == Some(schema.name.as_str())
                }) {
                    app.write_to_clipboard(schema.ddl.clone().into());
                    *copy_ddl_notice.lock().unwrap() = "CREATE TABLE DDL copied".into();
                } else {
                    *copy_ddl_notice.lock().unwrap() =
                        "Load table structure before copying DDL".into();
                }
            });
        let truncate_table_entity = entity.clone();
        let truncate_table_button = div()
            .id("truncate-table")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x7a3e32))
            .cursor_pointer()
            .text_xs()
            .child("Truncate table")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                truncate_table_entity
                    .update(app, |state, cx| state.execute_table_action(false, cx));
            });
        let drop_table_entity = entity.clone();
        let drop_table_button = div()
            .id("drop-table")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x7a3e32))
            .cursor_pointer()
            .text_xs()
            .child("Drop table")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                drop_table_entity.update(app, |state, cx| state.execute_table_action(true, cx));
            });
        let dump_mode_label = match self.sql_dump_mode {
            export::SqlDumpMode::StructureOnly => "Dump: structure",
            export::SqlDumpMode::DataOnly => "Dump: data",
            export::SqlDumpMode::StructureAndData => "Dump: structure + data",
        };
        let dump_mode_entity = entity.clone();
        let dump_mode_button = div()
            .id("sql-dump-mode")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child(dump_mode_label)
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                dump_mode_entity.update(app, |state, cx| {
                    state.sql_dump_mode = match state.sql_dump_mode {
                        export::SqlDumpMode::StructureOnly => export::SqlDumpMode::DataOnly,
                        export::SqlDumpMode::DataOnly => export::SqlDumpMode::StructureAndData,
                        export::SqlDumpMode::StructureAndData => export::SqlDumpMode::StructureOnly,
                    };
                    cx.notify();
                });
            });
        let dump_database_entity = entity.clone();
        let dump_database_button = div()
            .id("export-database-sql")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Dump database SQL")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                dump_database_entity.update(app, |state, cx| state.export_database_dump(cx));
            });
        let import_file_entity = entity.clone();
        let import_file_button = div()
            .id("import-data-file")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Import CSV / JSON")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                let receiver = app.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Import data into selected table".into()),
                });
                let _ = import_file_entity.update(app, |_, cx| {
                    cx.spawn(async move |this, cx| match receiver.await {
                        Ok(Ok(Some(paths))) => {
                            if let Some(path) = paths.into_iter().next() {
                                let _ = this
                                    .update(cx, |state, cx| state.load_import_preview(path, cx));
                            }
                        }
                        Ok(Err(error)) => {
                            let _ = this.update(cx, |state, cx| {
                                *state.notice.lock().unwrap() =
                                    format!("Could not open data file picker: {error}");
                                cx.notify();
                            });
                        }
                        Err(error) => {
                            let _ = this.update(cx, |state, cx| {
                                *state.notice.lock().unwrap() =
                                    format!("Data file picker failed: {error}");
                                cx.notify();
                            });
                        }
                        Ok(Ok(None)) => {}
                    })
                    .detach()
                });
            });
        let restore_file_entity = entity.clone();
        let restore_sql_button = div()
            .id("restore-sql-file")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Restore SQL")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                let receiver = app.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Restore SQL dump".into()),
                });
                let _ = restore_file_entity.update(app, |_, cx| {
                    cx.spawn(async move |this, cx| match receiver.await {
                        Ok(Ok(Some(paths))) => {
                            if let Some(path) = paths.into_iter().next() {
                                let _ =
                                    this.update(cx, |state, cx| state.restore_sql_file(path, cx));
                            }
                        }
                        Ok(Err(error)) => {
                            let _ = this.update(cx, |state, cx| {
                                *state.notice.lock().unwrap() =
                                    format!("Could not open SQL file picker: {error}");
                                cx.notify();
                            });
                        }
                        Err(error) => {
                            let _ = this.update(cx, |state, cx| {
                                *state.notice.lock().unwrap() =
                                    format!("SQL file picker failed: {error}");
                                cx.notify();
                            });
                        }
                        Ok(Ok(None)) => {}
                    })
                    .detach();
                });
            });
        let create_import_file_entity = entity.clone();
        let import_new_table_button = div()
            .id("import-data-new-table")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Import as new table")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                let receiver = app.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Create table from CSV / JSON sample".into()),
                });
                let _ = create_import_file_entity.update(app, |_, cx| {
                    cx.spawn(async move |this, cx| match receiver.await {
                        Ok(Ok(Some(paths))) => {
                            if let Some(path) = paths.into_iter().next() {
                                let _ = this
                                    .update(cx, |state, cx| state.create_import_table(path, cx));
                            }
                        }
                        Ok(Err(error)) => {
                            let _ = this.update(cx, |state, cx| {
                                *state.notice.lock().unwrap() =
                                    format!("Could not open data file picker: {error}");
                                cx.notify();
                            });
                        }
                        Err(error) => {
                            let _ = this.update(cx, |state, cx| {
                                *state.notice.lock().unwrap() =
                                    format!("Data file picker failed: {error}");
                                cx.notify();
                            });
                        }
                        Ok(Ok(None)) => {}
                    })
                    .detach();
                });
            });
        let import_preview_view = self.import_preview.as_ref().map(|preview| {
            let owner = entity.clone();
            let strategy = match self.import_conflict {
                import::ConflictStrategy::Abort => "Abort on conflict",
                import::ConflictStrategy::Ignore => "Ignore conflicts",
                import::ConflictStrategy::Replace => "Replace conflicts",
            };
            let strategy_button = div()
                .id("import-conflict-strategy")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x252a33))
                .cursor_pointer()
                .text_xs()
                .child(strategy)
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    owner.update(app, |state, cx| {
                        state.import_conflict = match state.import_conflict {
                            import::ConflictStrategy::Abort => import::ConflictStrategy::Ignore,
                            import::ConflictStrategy::Ignore => import::ConflictStrategy::Replace,
                            import::ConflictStrategy::Replace => import::ConflictStrategy::Abort,
                        };
                        cx.notify();
                    });
                });
            let encoding_owner = entity.clone();
            let encoding_label = match self.import_encoding {
                import::TextEncoding::Utf8 => "UTF-8",
                import::TextEncoding::Gbk => "GBK",
            };
            let encoding_button = div()
                .id("import-encoding")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x252a33))
                .cursor_pointer()
                .text_xs()
                .child(format!("Encoding: {encoding_label}"))
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    encoding_owner.update(app, |state, cx| {
                        state.import_encoding = match state.import_encoding {
                            import::TextEncoding::Utf8 => import::TextEncoding::Gbk,
                            import::TextEncoding::Gbk => import::TextEncoding::Utf8,
                        };
                        let path = state
                            .import_preview
                            .as_ref()
                            .map(|preview| preview.path.clone());
                        if let Some(path) = path {
                            state.import_preview = None;
                            state.load_import_preview(path, cx);
                        }
                        cx.notify();
                    });
                });
            let mapping_columns = preview
                .schema
                .columns
                .iter()
                .map(|column| column.name.clone())
                .collect::<Vec<_>>();
            let mapping_controls = preview
                .source_data
                .columns
                .iter()
                .enumerate()
                .map(|(source_index, source_column)| {
                    let owner = entity.clone();
                    let mapping_columns = mapping_columns.clone();
                    let target = preview
                        .mapping
                        .get(source_index)
                        .and_then(Clone::clone)
                        .unwrap_or_else(|| "Skip".into());
                    div()
                        .id(format!("import-map-{source_index}"))
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_xs()
                        .child(format!("{source_column} → {target}"))
                        .cursor_pointer()
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            owner.update(app, |state, cx| {
                                let Some(preview) = &mut state.import_preview else {
                                    return;
                                };
                                let current = preview.mapping[source_index]
                                    .as_ref()
                                    .and_then(|name| {
                                        mapping_columns.iter().position(|column| column == name)
                                    })
                                    .unwrap_or(mapping_columns.len());
                                let next = (current + 1) % (mapping_columns.len() + 1);
                                let selected = mapping_columns.get(next).cloned();
                                if let Some(selected_column) = &selected {
                                    for (index, mapping) in preview.mapping.iter_mut().enumerate() {
                                        if index != source_index
                                            && mapping.as_ref() == Some(selected_column)
                                        {
                                            *mapping = None;
                                        }
                                    }
                                }
                                preview.mapping[source_index] = selected;
                                cx.notify();
                            });
                        })
                })
                .collect::<Vec<_>>();
            let mapped_count = preview
                .mapping
                .iter()
                .filter(|mapping| mapping.is_some())
                .count();
            let commit_entity = entity.clone();
            let commit_button = div()
                .id("commit-import")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x315cba))
                .cursor_pointer()
                .text_xs()
                .child(format!("Import {} rows", preview.source_data.rows.len()))
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    commit_entity.update(app, |state, cx| state.commit_import(cx));
                });
            let error_log_button = self.import_error_log.clone().map(|bytes| {
                let owner = entity.clone();
                let runtime = self.runtime.clone();
                div()
                    .id("save-import-error-log")
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(theme_rgb(0x7a3e32))
                    .cursor_pointer()
                    .text_xs()
                    .child("Export failed row log")
                    .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                        let receiver = app.prompt_for_new_path(
                            std::path::Path::new("."),
                            Some("import-errors.csv"),
                        );
                        let bytes = bytes.clone();
                        let runtime = runtime.clone();
                        let _ = owner.update(app, |_, cx| {
                            cx.spawn(async move |this, cx| match receiver.await {
                                Ok(Ok(Some(path))) => {
                                    let result = runtime
                                        .run_blocking(move || {
                                            std::fs::write(&path, bytes)?;
                                            Ok(path)
                                        })
                                        .await;
                                    match result {
                                        Ok(path) => {
                                            let _ = this.update(cx, |state, cx| {
                                                *state.notice.lock().unwrap() = format!(
                                                    "Saved import error log to {}",
                                                    path.display()
                                                );
                                                cx.notify();
                                            });
                                        }
                                        Err(error) => {
                                            let _ = this.update(cx, |state, cx| {
                                                *state.notice.lock().unwrap() = format!(
                                                    "Could not save import error log: {error}"
                                                );
                                                cx.notify();
                                            });
                                        }
                                    }
                                }
                                Ok(Ok(None)) => {}
                                Ok(Err(error)) => {
                                    let _ = this.update(cx, |state, cx| {
                                        *state.notice.lock().unwrap() =
                                            format!("Import log file picker failed: {error}");
                                        cx.notify();
                                    });
                                }
                                Err(error) => {
                                    let _ = this.update(cx, |state, cx| {
                                        *state.notice.lock().unwrap() = format!(
                                            "Import log file picker was cancelled: {error}"
                                        );
                                        cx.notify();
                                    });
                                }
                            })
                            .detach();
                        });
                    })
            });
            div()
                .mt_3()
                .p_2()
                .rounded_md()
                .bg(theme_rgb(0x20242c))
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_xs().font_semibold().child("Import Preview"))
                .child(div().text_xs().child(format!(
                        "{} → {} · {} rows",
                        preview
                            .path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy(),
                        preview.table,
                        preview.source_data.rows.len()
                    )))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme_rgb(0x9ca3af))
                        .child(format!(
                            "{} of {} columns mapped · click a row to change it",
                            mapped_count,
                            preview.source_data.columns.len()
                        )),
                )
                .children(mapping_controls)
                .children(preview.source_data.rows.iter().take(4).map(|row| {
                    div().text_xs().text_color(theme_rgb(0x9ca3af)).child(
                        row.iter()
                            .map(DbValue::display)
                            .collect::<Vec<_>>()
                            .join(" · "),
                    )
                }))
                .child(
                    div()
                        .flex()
                        .gap_1()
                        .children(error_log_button)
                        .child(encoding_button)
                        .child(strategy_button)
                        .child(commit_button),
                )
        });
        let result_view = self.render_results(f32::from(window.viewport_size().width), cx);
        let schema_view = self.schema.lock().unwrap().clone();
        let copy_table_name = self.selected_table.lock().unwrap().clone();
        let copy_table_owner = entity.clone();
        let copy_table_button = div()
            .id("copy-table-name")
            .px_2()
            .py_1()
            .mt_2()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Copy table name")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                if let Some(table) = &copy_table_name {
                    app.write_to_clipboard(table.clone().into());
                    copy_table_owner.update(app, |state, cx| {
                        *state.notice.lock().unwrap() = "Table name copied".into();
                        cx.notify();
                    });
                }
            });
        let structure_panel = if let Some(schema) = schema_view {
            let language = self
                .active
                .as_ref()
                .map(|active| crate::sql_highlighting::language_for(&active.config.kind))
                .unwrap_or("sql");
            let ddl_editor = match &self.structure_ddl_editor {
                Some((ddl, current_language, editor))
                    if ddl == &schema.ddl && current_language == language =>
                {
                    editor.clone()
                }
                _ => {
                    let editor = cx.new(|cx| {
                        EditorState::new(window, cx)
                            .language(language)
                            .default_value(schema.ddl.clone())
                    });
                    self.structure_ddl_editor =
                        Some((schema.ddl.clone(), language.to_string(), editor.clone()));
                    editor
                }
            };
            let ddl_to_copy = schema.ddl.clone();
            let copy_ddl_owner = entity.clone();
            let copy_ddl_button = div()
                .id("copy-table-ddl")
                .px_2()
                .py_1()
                .rounded_md()
                .bg(theme_rgb(0x252a33))
                .cursor_pointer()
                .text_xs()
                .child("Copy DDL")
                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                    app.write_to_clipboard(ddl_to_copy.clone().into());
                    copy_ddl_owner.update(app, |state, cx| {
                        *state.notice.lock().unwrap() = "CREATE TABLE DDL copied".into();
                        cx.notify();
                    });
                });
            let tab_labels = ["Columns", "Indexes", "Foreign keys", "DDL"];
            let tabs = tab_labels.into_iter().enumerate().map(|(index, label)| {
                let owner = entity.clone();
                div()
                    .id(format!("structure-tab-{index}"))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .text_xs()
                    .cursor_pointer()
                    .bg(if self.structure_tab == index {
                        theme_rgb(0x315cba)
                    } else {
                        theme_rgb(0x252a33)
                    })
                    .child(label)
                    .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                        owner.update(app, |state, cx| {
                            state.structure_tab = index;
                            cx.notify();
                        });
                    })
            });
            let content = match self.structure_tab {
                0 => div()
                    .children(schema.columns.iter().map(|column| {
                        div()
                            .py_1()
                            .text_xs()
                            .text_color(theme_rgb(0xb6c0d1))
                            .child(format!(
                                "{} {}{}{}{}{}{}",
                                column.name,
                                column.data_type,
                                if column.primary_key { " · PK" } else { "" },
                                if column.nullable {
                                    " · NULL"
                                } else {
                                    " · NOT NULL"
                                },
                                column
                                    .default_value
                                    .as_ref()
                                    .map(|value| format!(" · DEFAULT {value}"))
                                    .unwrap_or_default(),
                                if column.extra.is_empty() {
                                    String::new()
                                } else {
                                    format!(" · {}", column.extra)
                                },
                                column
                                    .comment
                                    .as_ref()
                                    .filter(|comment| !comment.is_empty())
                                    .map(|comment| format!(" · {comment}"))
                                    .unwrap_or_default()
                            ))
                    }))
                    .into_any_element(),
                1 => div()
                    .children(schema.indexes.iter().map(|index| {
                        div()
                            .py_1()
                            .text_xs()
                            .text_color(theme_rgb(0xb6c0d1))
                            .child(format!(
                                "{} · {} · {} · {}",
                                index.name,
                                if index.unique { "UNIQUE" } else { "INDEX" },
                                index.index_type,
                                index.columns.join(", ")
                            ))
                    }))
                    .into_any_element(),
                2 => div()
                    .children(schema.foreign_keys.iter().map(|foreign_key| {
                        div()
                            .py_1()
                            .text_xs()
                            .text_color(theme_rgb(0xb6c0d1))
                            .child(format!(
                                "{}: {} → {}.{} · UPDATE {} · DELETE {}",
                                foreign_key.name,
                                foreign_key.column,
                                foreign_key.referenced_table,
                                foreign_key.referenced_column,
                                foreign_key.on_update,
                                foreign_key.on_delete
                            ))
                    }))
                    .into_any_element(),
                _ => div()
                    .flex_1()
                    .overflow_y_scrollbar()
                    .child(
                        Editor::new(&ddl_editor)
                            .readonly(true)
                            .bordered(false)
                            .font_family("monospace")
                            .text_size(px(12.)),
                    )
                    .into_any_element(),
            };
            div()
                .flex_1()
                .min_h(px(0.))
                .mt_3()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_xs().font_semibold().child(schema.name))
                .child(copy_table_button)
                .child(div().flex().gap_1().children(tabs))
                .when(self.structure_tab == 3, |panel| {
                    panel.child(copy_ddl_button)
                })
                .child(
                    div()
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_y_scrollbar()
                        .child(content),
                )
                .into_any_element()
        } else {
            div()
                .mt_2()
                .text_xs()
                .text_color(theme_rgb(0x9ca3af))
                .child("Choose a table and load its structure")
                .into_any_element()
        };
        let grid_read_only = self.grid_is_read_only();
        let grid_owner = entity.clone();
        let edit_cell_button = div()
            .id("stage-grid-cell-edit")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x315cba))
            .cursor_pointer()
            .text_xs()
            .child("Stage cell edit")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                grid_owner.update(app, |state, cx| state.stage_grid_cell_edit(cx));
            });
        let restore_cell_owner = entity.clone();
        let restore_cell_button = div()
            .id("restore-grid-cell")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Restore original")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                restore_cell_owner.update(app, |state, cx| {
                    state.restore_grid_cell_original(window, cx)
                });
            });
        let cancel_cell_owner = entity.clone();
        let cancel_cell_button = div()
            .id("cancel-grid-cell-edit")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Cancel edit")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                cancel_cell_owner.update(app, |state, cx| state.cancel_grid_cell_edit(cx));
            });
        let delete_row_owner = entity.clone();
        let delete_grid_row_button = div()
            .id("stage-grid-row-delete")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x7a3e32))
            .cursor_pointer()
            .text_xs()
            .child("Stage row delete")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                delete_row_owner.update(app, |state, cx| state.stage_grid_row_delete(cx));
            });
        let add_grid_row_owner = entity.clone();
        let add_grid_row_button = div()
            .id("add-grid-row")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Add row")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                add_grid_row_owner.update(app, |state, cx| state.add_grid_row(window, cx));
            });
        let duplicate_grid_row_owner = entity.clone();
        let duplicate_grid_row_button = div()
            .id("duplicate-grid-row")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Duplicate selected row")
            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                duplicate_grid_row_owner
                    .update(app, |state, cx| state.duplicate_grid_row(window, cx));
            });
        let preview_grid_owner = entity.clone();
        let preview_grid_button = div()
            .id("preview-grid-changes")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Preview SQL")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                preview_grid_owner.update(app, |state, cx| state.preview_grid_changes(cx));
            });
        let commit_grid_owner = entity.clone();
        let commit_grid_button = div()
            .id("commit-grid-changes")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x315cba))
            .cursor_pointer()
            .text_xs()
            .child("Commit changes")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                commit_grid_owner.update(app, |state, cx| state.commit_grid_changes(cx));
            });
        let clear_grid_owner = entity.clone();
        let clear_grid_button = div()
            .id("discard-grid-changes")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Discard drafts")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                clear_grid_owner.update(app, |state, cx| state.clear_grid_changes(cx));
            });
        let undo_grid_owner = entity.clone();
        let undo_grid_button = div()
            .id("undo-grid-change")
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme_rgb(0x252a33))
            .cursor_pointer()
            .text_xs()
            .child("Undo last change")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                undo_grid_owner.update(app, |state, cx| state.undo_grid_changes(cx));
            });
        let staged_grid_count = self.staged_row_edits.len()
            + self.staged_row_deletions.len()
            + self.staged_row_inserts.len();
        let grid_edit_controls = div().mt_2().flex().flex_col().gap_1()
            .when(self.grid_query && !grid_read_only, |panel| {
                panel
                    .child(div().text_xs().font_semibold().child(format!("Grid drafts · {staged_grid_count}")))
                    .child(add_grid_row_button)
                    .when(self.selected_grid_row.lock().unwrap().is_some(), |panel| {
                        panel.child(duplicate_grid_row_button)
                    })
                    .when(self.editing_cell.is_some(), |panel| panel
                        .child(div().text_xs().text_color(theme_rgb(0x9ca3af)).child("Type NULL to set a SQL NULL; prefix \\NULL to store the text NULL."))
                        .child(restore_cell_button)
                        .child(cancel_cell_button)
                        .child(edit_cell_button))
                    .when(self.selected_grid_row.lock().unwrap().is_some(), |panel| panel.child(delete_grid_row_button))
                    .when(staged_grid_count > 0, |panel| {
                        panel
                            .child(undo_grid_button)
                            .child(preview_grid_button)
                            .when(self.grid_sql_preview.is_some(), |panel| {
                                panel.child(
                                    div()
                                        .max_h(px(120.))
                                        .overflow_hidden()
                                        .text_xs()
                                        .font_family("monospace")
                                        .child(
                                            self.grid_sql_preview
                                                .as_ref()
                                                .unwrap()
                                                .chars()
                                                .take(1200)
                                                .collect::<String>(),
                                        ),
                                )
                            })
                            .child(commit_grid_button)
                            .child(clear_grid_button)
                    })
            });
        let status = self.notice.lock().unwrap().clone();
        let metrics = self.output.lock().unwrap().clone();
        let history_filter_editor = Input::new(self.history_filter_input.as_ref().unwrap());
        let query_elapsed_label = self
            .query_started_at
            .map(|started| format!("Running · {} ms", started.elapsed().as_millis()));
        let activity_metrics = query_elapsed_label.unwrap_or(metrics);
        let connection_status = if self.active.is_some() {
            "Connected"
        } else if status.starts_with("Connecting to ") {
            "Connecting"
        } else {
            "Disconnected"
        };
        let history_filter = self
            .history_filter_input
            .as_ref()
            .unwrap()
            .read(cx)
            .value()
            .to_string();
        if self.requested_history_filter.as_deref() != Some(history_filter.as_str()) {
            self.requested_history_filter = Some(history_filter.clone());
            self.history_entries.clear();
            self.favorite_entries.clear();
            let request_revision = self.history_load_revision.fetch_add(1, Ordering::Relaxed) + 1;
            let latest_revision = self.history_load_revision.clone();
            let history_state = self.state.clone();
            let history_runtime = self.runtime.clone();
            let filter = history_filter.clone();
            cx.spawn(async move |this, cx| {
                let result = history_runtime
                    .run_blocking(move || {
                        Ok((
                            history_state.search_history(&filter, 100)?,
                            history_state.favorites(12)?,
                            history_state.search_snippets(&filter, 100)?,
                        ))
                    })
                    .await;
                if latest_revision.load(Ordering::Relaxed) != request_revision {
                    return;
                }
                let _ = this.update(cx, |workspace, cx| {
                    match result {
                        Ok((history, favorites, snippets)) => {
                            workspace.history_entries = history;
                            workspace.favorite_entries = favorites;
                            workspace.snippet_entries = snippets;
                        }
                        Err(error) => {
                            *workspace.notice.lock().unwrap() =
                                format!("Could not load query history: {error}");
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        let history = self.history_entries.clone();
        let favorites = self.favorite_entries.clone();
        let snippets = self.snippet_entries.clone();
        let active_read_only = self
            .active
            .as_ref()
            .is_some_and(|active| active.config.read_only);
        let active_safe_mode = self
            .active
            .as_ref()
            .is_some_and(|active| active.config.safe_mode);
        let mode_status = self.active.as_ref().map_or_else(String::new, |active| {
            format!(
                "{}{}",
                if active.config.read_only {
                    " · READ ONLY"
                } else {
                    ""
                },
                if active.config.safe_mode {
                    " · SAFE MODE"
                } else {
                    ""
                }
            )
        });
        let active_environment = self
            .active
            .as_ref()
            .map(|active| active.config.environment.clone());
        let server_status = match (
            self.connection_server_version.as_deref(),
            self.connection_latency_ms,
        ) {
            (Some(version), Some(latency_ms)) => {
                format!(" · {version} · {latency_ms} ms")
            }
            _ => String::new(),
        };
        let exporting = self.export_cancel.is_some();
        let export_rows = self.export_progress.load(Ordering::Relaxed);
        let export_marker_left = (export_rows / 250 % 50) as f32;
        let cancel_export_owner = entity.clone();
        let cancel_export_button = div()
            .id("status-cancel-export")
            .px_2()
            .py_1()
            .rounded_sm()
            .bg(theme_rgb(0x7a3e32))
            .text_color(theme_rgb(0xe5e7eb))
            .cursor_pointer()
            .child("Cancel export")
            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                cancel_export_owner.update(app, |state, _| state.cancel_query());
            });
        let palette = if self.palette_open {
            let commands = std::iter::once(
                div()
                    .id("palette-new-query")
                    .px_2()
                    .py_2()
                    .text_sm()
                    .cursor_pointer()
                    .child("New SQL query")
                    .on_click({
                        let entity = entity.clone();
                        move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                            entity.update(app, |s, cx| s.new_query_tab(window, cx));
                        }
                    }),
            )
            .filter(|_| fuzzy_match(&palette_query, "new sql query"))
            .chain(
                std::iter::once({
                    let owner = entity.clone();
                    div()
                        .id("palette-new-connection")
                        .px_2()
                        .py_2()
                        .text_sm()
                        .cursor_pointer()
                        .child("New connection")
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            owner.update(app, |state, cx| {
                                state.palette_open = false;
                                state.connection_form_open = true;
                                state.sidebar_visible = true;
                                cx.notify();
                            });
                        })
                })
                .filter(|_| fuzzy_match(&palette_query, "new connection")),
            )
            .chain(
                std::iter::once({
                    let owner = entity.clone();
                    div()
                        .id("palette-export-csv")
                        .px_2()
                        .py_2()
                        .text_sm()
                        .cursor_pointer()
                        .child("Export current results as CSV")
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            owner.update(app, |state, cx| {
                                state.palette_open = false;
                                state.export_current("csv", cx);
                            });
                        })
                })
                .filter(|_| fuzzy_match(&palette_query, "export current results as csv")),
            )
            .chain(
                std::iter::once({
                    let owner = entity.clone();
                    div()
                        .id("palette-refresh-objects")
                        .px_2()
                        .py_2()
                        .text_sm()
                        .cursor_pointer()
                        .child("Refresh database objects")
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            owner.update(app, |state, cx| {
                                state.palette_open = false;
                                state.refresh_objects(cx);
                            });
                        })
                })
                .filter(|_| fuzzy_match(&palette_query, "refresh database objects")),
            )
            .chain(
                std::iter::once({
                    let owner = entity.clone();
                    div()
                        .id("palette-toggle-left-dock")
                        .px_2()
                        .py_2()
                        .text_sm()
                        .cursor_pointer()
                        .child("Toggle objects and history sidebar")
                        .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                            owner.update(app, |state, cx| {
                                state.palette_open = false;
                                if let Some(area) = state.dock_area.clone() {
                                    area.update(cx, |area, cx| {
                                        area.toggle_dock(DockPlacement::Left, window, cx);
                                    });
                                }
                                cx.notify();
                            });
                        })
                })
                .filter(|_| {
                    fuzzy_match(&palette_query, "toggle objects history sidebar left dock")
                }),
            )
            .chain(
                std::iter::once({
                    let owner = entity.clone();
                    div()
                        .id("palette-toggle-right-dock")
                        .px_2()
                        .py_2()
                        .text_sm()
                        .cursor_pointer()
                        .child("Toggle cell inspector")
                        .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                            owner.update(app, |state, cx| {
                                state.palette_open = false;
                                if let Some(area) = state.dock_area.clone() {
                                    area.update(cx, |area, cx| {
                                        area.toggle_dock(DockPlacement::Right, window, cx);
                                    });
                                }
                                cx.notify();
                            });
                        })
                })
                .filter(|_| fuzzy_match(&palette_query, "toggle cell inspector right dock")),
            )
            .chain(
                self.configs
                    .iter()
                    .enumerate()
                    .filter(|(_, connection)| fuzzy_match(&palette_query, &connection.name))
                    .map(|(i, c)| {
                        let name = c.name.clone();
                        let entity = entity.clone();
                        div()
                            .id(format!("palette-connection-{i}"))
                            .px_2()
                            .py_2()
                            .text_sm()
                            .cursor_pointer()
                            .child(format!("Connect · {name}"))
                            .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                                entity.update(app, |s, cx| {
                                    s.palette_open = false;
                                    s.connect(i, cx);
                                });
                            })
                    }),
            )
            .chain(
                tables
                    .iter()
                    .filter(|table| {
                        !view_names.contains(*table) && fuzzy_match(&palette_query, table)
                    })
                    .map(|table| {
                        let table = table.clone();
                        let owner = entity.clone();
                        div()
                            .id(format!("palette-table-{table}"))
                            .px_2()
                            .py_2()
                            .text_sm()
                            .cursor_pointer()
                            .child(format!("Open table · {table}"))
                            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                                owner.update(app, |state, cx| {
                                    state.palette_open = false;
                                    state.open_sidebar_table(&table, true, window, cx);
                                });
                            })
                    }),
            )
            .chain(
                view_names
                    .iter()
                    .filter(|view| fuzzy_match(&palette_query, view))
                    .map(|view| {
                        let view = view.clone();
                        let owner = entity.clone();
                        div()
                            .id(format!("palette-view-{view}"))
                            .px_2()
                            .py_2()
                            .text_sm()
                            .cursor_pointer()
                            .child(format!("Open view · {view}"))
                            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                                owner.update(app, |state, cx| {
                                    state.palette_open = false;
                                    state.open_sidebar_table(&view, true, window, cx);
                                });
                            })
                    }),
            )
            .chain(
                favorites
                    .iter()
                    .filter(|favorite| fuzzy_match(&palette_query, &favorite.sql))
                    .map(|favorite| {
                        let id = favorite.id;
                        let sql = favorite.sql.clone();
                        let input = input.clone();
                        let owner = entity.clone();
                        div()
                            .id(format!("palette-favorite-{id}"))
                            .px_2()
                            .py_2()
                            .text_sm()
                            .cursor_pointer()
                            .child(format!(
                                "Favorite · {}",
                                sql.chars().take(56).collect::<String>()
                            ))
                            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                                input.update(app, |editor, cx| {
                                    editor.set_value(sql.clone(), window, cx)
                                });
                                owner.update(app, |s, cx| {
                                    s.palette_open = false;
                                    cx.notify();
                                });
                            })
                    }),
            )
            .chain(
                snippets
                    .iter()
                    .filter(|snippet| {
                        fuzzy_match(&palette_query, &snippet.name)
                            || fuzzy_match(&palette_query, &snippet.sql)
                    })
                    .map(|snippet| {
                        let name = snippet.name.clone();
                        let sql = snippet.sql.clone();
                        let input = input.clone();
                        let owner = entity.clone();
                        div()
                            .id(format!("palette-snippet-{name}"))
                            .px_2()
                            .py_2()
                            .text_sm()
                            .cursor_pointer()
                            .child(format!("Snippet · {name}"))
                            .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                                input.update(app, |editor, cx| {
                                    editor.set_value(sql.clone(), window, cx)
                                });
                                owner.update(app, |workspace, cx| {
                                    workspace.palette_open = false;
                                    cx.notify();
                                });
                            })
                    }),
            );
            div()
                .mx(px(40.))
                .mt_2()
                .rounded_lg()
                .border_1()
                .border_color(theme_rgb(0x454b57))
                .bg(theme_rgb(0x20242c))
                .p_3()
                .child(div().h(px(34.)).child(palette_editor))
                .child({
                    let entity = entity.clone();
                    let command = div()
                        .id("palette-theme")
                        .px_2()
                        .py_2()
                        .text_sm()
                        .cursor_pointer()
                        .child(if self.follow_system_theme {
                            "Use manual theme"
                        } else if self.light_theme {
                            "Switch to Dark theme"
                        } else {
                            "Switch to Light theme"
                        })
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            entity.update(app, |s, cx| {
                                s.palette_open = false;
                                s.toggle_theme(cx);
                            });
                        });
                    if fuzzy_match(&palette_query, "theme light dark appearance") {
                        command.into_any_element()
                    } else {
                        div().h(px(0.)).into_any_element()
                    }
                })
                .child({
                    let entity = entity.clone();
                    let command = div()
                        .id("palette-toggle-read-only")
                        .px_2()
                        .py_2()
                        .text_sm()
                        .cursor_pointer()
                        .child(if active_read_only {
                            "Disable read-only mode"
                        } else {
                            "Enable read-only mode"
                        })
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            entity.update(app, |s, cx| {
                                s.palette_open = false;
                                s.set_active_read_only(!active_read_only, cx);
                            });
                        });
                    if fuzzy_match(&palette_query, "read only mode") {
                        command.into_any_element()
                    } else {
                        div().h(px(0.)).into_any_element()
                    }
                })
                .child({
                    let entity = entity.clone();
                    let command = div()
                        .id("palette-toggle-safe-mode")
                        .px_2()
                        .py_2()
                        .text_sm()
                        .cursor_pointer()
                        .child(if active_safe_mode {
                            "Disable safe mode"
                        } else {
                            "Enable safe mode"
                        })
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            entity.update(app, |s, cx| {
                                s.palette_open = false;
                                s.set_active_safe_mode(!active_safe_mode, cx);
                            });
                        });
                    if fuzzy_match(&palette_query, "safe mode") {
                        command.into_any_element()
                    } else {
                        div().h(px(0.)).into_any_element()
                    }
                })
                .child({
                    let entity = entity.clone();
                    let command = div()
                        .id("palette-follow-system-theme")
                        .px_2()
                        .py_2()
                        .text_sm()
                        .cursor_pointer()
                        .child(if self.follow_system_theme {
                            "✓ Following system appearance"
                        } else {
                            "Follow system appearance"
                        })
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            entity.update(app, |s, cx| {
                                s.palette_open = false;
                                s.use_system_theme(cx);
                            });
                        });
                    if fuzzy_match(&palette_query, "follow system appearance") {
                        command.into_any_element()
                    } else {
                        div().h(px(0.)).into_any_element()
                    }
                })
                .children(commands)
        } else {
            div().h(px(0.))
        };
        let plugin_panel = if self.plugin_manager_open {
            let mut items = self
                .plugin_catalog
                .clone()
                .into_iter()
                .map(|plugin| {
                    if let Some(error) = plugin.error {
                        return div()
                            .p_2()
                            .rounded_md()
                            .bg(theme_rgb(0x4c2928))
                            .text_xs()
                            .child(error)
                            .into_any_element();
                    }
                    let loaded = self
                        .plugin_manager
                        .as_ref()
                        .is_some_and(|manager| manager.plugin(&plugin.id).is_some());
                    let panel_open = self.opened_plugins.contains(&plugin.id);
                    let id = plugin.id.clone();
                    let owner = entity.clone();
                    let load_button = div()
                        .id(format!("plugin-load-{}", plugin.id))
                        .mt_2()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(if loaded {
                            theme_rgb(0x315c45)
                        } else {
                            theme_rgb(0x315cba)
                        })
                        .text_color(theme_rgb(0xe5e7eb))
                        .text_xs()
                        .cursor_pointer()
                        .child(if panel_open {
                            "Open in dock"
                        } else if loaded {
                            "Load in dock"
                        } else {
                            "Approve capabilities and load"
                        })
                        .on_click(move |_: &ClickEvent, window: &mut Window, app: &mut App| {
                            owner.update(app, |workspace, cx| {
                                workspace.load_plugin_panel(&id, window, cx)
                            });
                        });
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(theme_rgb(0x1d222a))
                        .child(
                            div()
                                .text_sm()
                                .font_semibold()
                                .child(format!("{} · {}", plugin.name, plugin.version)),
                        )
                        .child(
                            div()
                                .mt_1()
                                .text_xs()
                                .text_color(theme_rgb(0x9ca3af))
                                .child(format!("id: {}", plugin.id)),
                        )
                        .child(
                            div()
                                .mt_2()
                                .max_h(px(120.))
                                .overflow_y_scrollbar()
                                .text_xs()
                                .font_family("monospace")
                                .text_color(theme_rgb(0xbac2cf))
                                .child(plugin.manifest),
                        )
                        .child(load_button)
                        .into_any_element()
                })
                .collect::<Vec<_>>();
            if self.plugin_catalog.is_empty() {
                items.push(
                    div()
                        .p_2()
                        .text_xs()
                        .text_color(theme_rgb(0x9ca3af))
                        .child("No plugins found. Add a folder containing gpui-shell.json and its JavaScript entry to the Tabula data/plugins directory.")
                        .into_any_element(),
                );
            }
            if let Some(error) = &self.plugin_manager_error {
                items.push(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(theme_rgb(0x4c2928))
                        .text_xs()
                        .child(error.clone())
                        .into_any_element(),
                );
            }
            let owner = entity.clone();
            div()
                .absolute()
                .top(px(48.))
                .right(px(12.))
                .w(px(440.))
                .max_h(px(620.))
                .overflow_y_scrollbar()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_lg()
                .border_1()
                .border_color(theme_rgb(0x414957))
                .bg(theme_rgb(0x171b21))
                .shadow_lg()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .child(div().flex_1().font_semibold().child("JavaScript plugins"))
                        .child(
                            div()
                                .id("plugin-manager-refresh")
                                .px_2()
                                .text_xs()
                                .cursor_pointer()
                                .child("Refresh")
                                .on_click({
                                    let owner = entity.clone();
                                    move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                                        owner.update(app, |workspace, cx| {
                                            workspace.refresh_plugin_catalog();
                                            cx.notify();
                                        });
                                    }
                                }),
                        )
                        .child(
                            div()
                                .id("plugin-manager-close")
                                .px_2()
                                .text_xs()
                                .cursor_pointer()
                                .child("Close")
                                .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                                    owner.update(app, |workspace, cx| {
                                        workspace.plugin_manager_open = false;
                                        cx.notify();
                                    });
                                }),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme_rgb(0x9ca3af))
                        .child("Review each manifest and its requested capabilities before loading. Scripts run only after you approve them."),
                )
                .children(items)
                .into_any_element()
        } else {
            div().h(px(0.)).into_any_element()
        };
        let shortcut_panel = if self.shortcut_overrides_open {
            let save_owner = entity.clone();
            div()
                .absolute()
                .top(px(48.))
                .right(px(12.))
                .w(px(440.))
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_lg()
                .border_1()
                .border_color(theme_rgb(0x414957))
                .bg(theme_rgb(0x171b21))
                .shadow_lg()
                .child(div().font_semibold().child("Keyboard shortcuts"))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme_rgb(0x9ca3af))
                        .child("Edit a JSON object of overrides. Keys use GPUI syntax such as cmd-k, ctrl-enter, or f5. Only listed actions may be changed; restart after saving."),
                )
                .child(
                    div()
                        .h(px(160.))
                        .child(Input::new(self.shortcut_overrides_input.as_ref().unwrap())),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme_rgb(0x9ca3af))
                        .child("Actions: command_palette, new_query, close_tab, toggle_sidebar, toggle_inspector, execute_query, execute_all, commit_grid, refresh_objects, stop_query."),
                )
                .child(
                    div()
                        .id("shortcut-settings-save")
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(theme_rgb(0x315cba))
                        .text_xs()
                        .cursor_pointer()
                        .child("Save shortcuts")
                        .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                            save_owner.update(app, |workspace, cx| {
                                workspace.save_shortcut_overrides(cx)
                            });
                        }),
                )
                .into_any_element()
        } else {
            div().h(px(0.)).into_any_element()
        };
        let sidebar_resize_handle = if self.sidebar_visible {
            let start_x = Arc::new(Mutex::new(None));
            let local_offset_x = Arc::new(Mutex::new(None));
            let drag = PanelResizeDrag {
                initial_width: self.sidebar_width,
                start_x: start_x.clone(),
                local_offset_x: local_offset_x.clone(),
            };
            let owner = entity.clone();
            div()
                .id("sidebar-resize-handle")
                .w(px(5.))
                .flex_shrink_0()
                .cursor_col_resize()
                .bg(theme_rgb(0x20242c))
                .on_drag(drag, move |drag, offset, _, cx| {
                    *drag.local_offset_x.lock().unwrap() = Some(f32::from(offset.x));
                    cx.new(|_| Empty)
                })
                .on_drag_move(move |event: &DragMoveEvent<PanelResizeDrag>, _, app| {
                    let drag = event.drag(app);
                    let start = {
                        let mut start = drag.start_x.lock().unwrap();
                        *start.get_or_insert_with(|| {
                            f32::from(event.bounds.origin.x)
                                + drag.local_offset_x.lock().unwrap().unwrap_or(0.)
                        })
                    };
                    let width = (drag.initial_width + f32::from(event.event.position.x) - start)
                        .clamp(180., 480.);
                    owner.update(app, |state, cx| {
                        state.sidebar_width = width;
                        cx.notify();
                    });
                })
                .into_any_element()
        } else {
            div().w(px(0.)).into_any_element()
        };
        let inspector_resize_handle = if self.inspector_visible {
            let start_x = Arc::new(Mutex::new(None));
            let local_offset_x = Arc::new(Mutex::new(None));
            let drag = PanelResizeDrag {
                initial_width: self.inspector_width,
                start_x: start_x.clone(),
                local_offset_x: local_offset_x.clone(),
            };
            let owner = entity.clone();
            div()
                .id("inspector-resize-handle")
                .w(px(5.))
                .flex_shrink_0()
                .cursor_col_resize()
                .bg(theme_rgb(0x20242c))
                .on_drag(drag, move |drag, offset, _, cx| {
                    *drag.local_offset_x.lock().unwrap() = Some(f32::from(offset.x));
                    cx.new(|_| Empty)
                })
                .on_drag_move(move |event: &DragMoveEvent<PanelResizeDrag>, _, app| {
                    let drag = event.drag(app);
                    let start = {
                        let mut start = drag.start_x.lock().unwrap();
                        *start.get_or_insert_with(|| {
                            f32::from(event.bounds.origin.x)
                                + drag.local_offset_x.lock().unwrap().unwrap_or(0.)
                        })
                    };
                    let width = (drag.initial_width - f32::from(event.event.position.x) + start)
                        .clamp(180., 480.);
                    owner.update(app, |state, cx| {
                        state.inspector_width = width;
                        cx.notify();
                    });
                })
                .into_any_element()
        } else {
            div().w(px(0.)).into_any_element()
        };
        let objects_tab_owner = entity.clone();
        let history_tab_owner = entity.clone();
        let sidebar_tabs = div()
            .flex()
            .gap_1()
            .mb_3()
            .child(
                div()
                    .id("sidebar-objects-tab")
                    .flex_1()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(if self.sidebar_history_tab {
                        theme_rgb(0x252a33)
                    } else {
                        theme_rgb(0x315cba)
                    })
                    .text_xs()
                    .text_center()
                    .cursor_pointer()
                    .child("Objects")
                    .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                        objects_tab_owner.update(app, |workspace, cx| {
                            workspace.sidebar_history_tab = false;
                            cx.notify();
                        });
                    }),
            )
            .child(
                div()
                    .id("sidebar-history-tab")
                    .flex_1()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(if self.sidebar_history_tab {
                        theme_rgb(0x315cba)
                    } else {
                        theme_rgb(0x252a33)
                    })
                    .text_xs()
                    .text_center()
                    .cursor_pointer()
                    .child("History")
                    .on_click(move |_: &ClickEvent, _: &mut Window, app: &mut App| {
                        history_tab_owner.update(app, |workspace, cx| {
                            workspace.sidebar_history_tab = true;
                            cx.notify();
                        });
                    }),
            );
        let mut root = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme_rgb(0x111318))
            .text_color(theme_rgb(0xe5e7eb))
            .child(
                div()
                    .h(px(42.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_4()
                    .bg(theme_rgb(0x1b1e25))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(div().font_semibold().child("Tabula"))
                            .child(connection_button)
                            .child(database_button),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(left_dock_button)
                            .child(right_dock_button)
                            .child(bottom_dock_button)
                            .child(theme_button)
                            .child(font_button)
                            .child(density_button)
                            .child(shortcut_button)
                            .child(plugin_button)
                            .child(palette_button),
                    ),
            )
            .when_some(
                self.active
                    .as_ref()
                    .map(|active| environment_color(&active.config.environment)),
                |root, color| root.child(div().h(px(3.)).bg(color)),
            )
            .child(palette)
            .child(plugin_panel)
            .child(shortcut_panel)
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_hidden()
                    .child(dock_area_element),
            )
            .child(
                div()
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .px_3()
                    .bg(theme_rgb(0x1b1e25))
                    .text_xs()
                    .text_color(theme_rgb(0x9ca3af))
                    .child(format!(
                        "● {connection_status} · {status}{mode_status}{server_status}"
                    ))
                    .when(!activity_metrics.is_empty(), |bar| {
                        bar.child(div().px_2().child(activity_metrics.clone()))
                    })
                    .when(exporting, |bar| {
                        bar.child(
                            div()
                                .id("status-export-progress")
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .w(px(68.))
                                        .h(px(5.))
                                        .rounded_sm()
                                        .overflow_hidden()
                                        .bg(theme_rgb(0x353b46))
                                        .child(
                                            div()
                                                .ml(px(export_marker_left))
                                                .w(px(18.))
                                                .h(px(5.))
                                                .rounded_sm()
                                                .bg(theme_rgb(0x74a7ff)),
                                        ),
                                )
                                .child(format!("{export_rows} rows")),
                        )
                        .child(cancel_export_button)
                    })
                    .when(self.danger_pending, |bar| bar.child(confirm_button))
                    .child(div().flex_1())
                    .when_some(active_environment, |bar, environment| {
                        bar.child(
                            div()
                                .px_2()
                                .py_1()
                                .rounded_sm()
                                .bg(environment_badge_color(&environment))
                                .text_color(environment_badge_text_color())
                                .font_semibold()
                                .child(environment),
                        )
                    }),
            );
        root = root.on_action(cx.listener(|this, _: &ToggleCommandPalette, window, cx| {
            this.palette_open = !this.palette_open;
            if this.palette_open {
                if let Some(input) = this.palette_input.clone() {
                    input.update(cx, |editor, cx| {
                        editor.set_value("", window, cx);
                        let focus = editor.presentation().focus_handle().clone();
                        window.focus(&focus, cx);
                    });
                }
            }
            cx.notify();
        }));
        root = root.on_action(cx.listener(|this, _: &NewQuery, window, cx| {
            this.new_query_tab(window, cx);
        }));
        root = root.on_action(cx.listener(|this, _: &CloseQueryTab, window, cx| {
            this.close_query_tab(this.active_tab_index, window, cx);
        }));
        root = root.on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| {
            if let Some(area) = this.dock_area.clone() {
                area.update(cx, |area, cx| {
                    area.toggle_dock(DockPlacement::Left, window, cx);
                });
            }
            cx.notify();
        }));
        root = root.on_action(cx.listener(|this, _: &ToggleInspector, window, cx| {
            this.inspector_visible = !this.inspector_visible;
            if let Some(area) = this.dock_area.clone() {
                area.update(cx, |area, cx| {
                    area.toggle_dock(DockPlacement::Right, window, cx);
                });
            }
            cx.notify();
        }));
        root = root.on_action(
            cx.listener(|this, _: &ExecuteQuery, window, cx| this.run_current_query(window, cx)),
        );
        root =
            root.on_action(cx.listener(|this, _: &ExecuteAllQuery, _, cx| this.run_all_query(cx)));
        root = root.on_action(cx.listener(|this, _: &CommitGridChanges, _, cx| {
            if this.grid_query && this.editing_cell.is_none() && this.has_grid_drafts() {
                this.commit_grid_changes(cx);
            }
        }));
        root =
            root.on_action(cx.listener(|this, _: &RefreshObjects, _, cx| this.refresh_objects(cx)));
        root = root.on_action(cx.listener(|this, _: &StopQuery, _, cx| {
            if this.palette_open {
                this.palette_open = false;
                cx.notify();
            } else {
                this.cancel_query();
            }
        }));
        crate::startup_trace::render_tree_ready();
        root
    }
}

#[cfg(test)]
mod tests {
    use super::{
        GridRowSelection, PluginRowsCacheKey, clear_query_result_sets, format_rows_copy,
        grid_cell_label, invalidate_plugin_rows_cache, visible_grid_columns,
    };
    use crate::{
        config::connection::DatabaseKind,
        db::{Column, QueryResultSet, value::DbValue},
    };
    use std::sync::{Arc, Mutex};

    #[test]
    fn grid_labels_distinguish_null_empty_and_whitespace_values() {
        assert_eq!(grid_cell_label(&DbValue::Null), "NULL");
        assert_eq!(grid_cell_label(&DbValue::Text(String::new())), "\"\"");
        assert_eq!(grid_cell_label(&DbValue::Text(" \t\n".into())), "␠⇥↵");
    }

    #[test]
    fn grid_copy_formats_escape_tsv_and_markdown_cells() {
        let columns = vec!["value".to_string()];
        let rows = vec![vec![DbValue::Text("a\tb|c".into())]];

        assert_eq!(
            format_rows_copy("tsv", &columns, &rows, &DatabaseKind::Sqlite).unwrap(),
            "\"a\tb|c\""
        );
        let markdown_rows = vec![vec![DbValue::Text("a|b".into())]];
        assert_eq!(
            format_rows_copy("markdown", &columns, &markdown_rows, &DatabaseKind::Sqlite).unwrap(),
            "| value |\n| --- |\n| a\\|b |"
        );
    }

    #[test]
    fn query_grid_row_selection_borrows_the_shared_result_row() {
        let rows = Arc::new(vec![vec![DbValue::Text("shared row".into())]]);
        let selection = GridRowSelection::Query {
            rows: rows.clone(),
            index: 0,
        };

        assert!(std::ptr::eq(selection.values().as_ptr(), rows[0].as_ptr()));
    }

    #[test]
    fn closing_a_query_tab_clears_results_while_workspace_handle_is_still_alive() {
        let rows = Arc::new(vec![vec![DbValue::Text("large result row".into())]]);
        let rows_weak = Arc::downgrade(&rows);
        let result_sets = Arc::new(Mutex::new(vec![QueryResultSet {
            columns: vec![Column {
                name: "value".into(),
            }],
            rows: rows.clone(),
            affected_rows: 0,
        }]));
        drop(rows);

        clear_query_result_sets(&result_sets);

        assert!(result_sets.lock().unwrap().is_empty());
        assert!(rows_weak.upgrade().is_none());
    }

    #[test]
    fn grid_columns_render_only_the_viewport_and_overscan_window() {
        let columns = (0..50)
            .map(|index| crate::db::Column {
                name: format!("column_{index}"),
            })
            .collect::<Vec<_>>();
        let hidden = ["column_3".to_string()].into_iter().collect();
        let frozen = ["column_0".to_string()].into_iter().collect();

        let (visible, leading, trailing) = visible_grid_columns(
            &columns,
            &hidden,
            &Default::default(),
            &frozen,
            1_200.,
            500.,
        );

        assert!(!visible.contains(&0));
        assert!(!visible.contains(&3));
        assert!(visible.contains(&8));
        assert!(visible.contains(&12));
        assert!(!visible.contains(&30));
        assert!(visible.len() <= 17, "rendered {visible:?}");
        assert!(leading > 0.);
        assert!(trailing > 0.);
    }

    #[test]
    fn replacing_plugin_result_invalidates_and_clears_the_previous_snapshot() {
        let mut cache_key = Some(PluginRowsCacheKey {
            result_sets: 1,
            selected_result: 0,
            columns: 2,
            column_count: 1,
            rows: 3,
            row_count: 1,
        });
        let rows = Arc::new(Mutex::new(vec![serde_json::json!({"value": "old"})]));

        invalidate_plugin_rows_cache(&mut cache_key, &rows);

        assert!(cache_key.is_none());
        assert!(rows.lock().unwrap().is_empty());
    }
}
