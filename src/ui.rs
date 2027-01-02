use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use anyhow::Context as _;
use gpui_kit::{
    StatefulInteractiveElement as _,
    assets::IconName as I,
    base::StyledExt,
    component::{
        Disableable as _, FocusTrapElement as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        dock::{
            BasePanel as DockBasePanel, DockArea, DockAreaState, DockEvent, DockLayout,
            DockPlacement, Panel as DockPanel, PanelEvent, PanelId, PanelInfo, PanelState,
            TabGroup, panel_handle, register_panel,
        },
        input::{Editor, EditorState, Input, InputEvent, InputState, Textarea, TextareaState},
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
        scroll::ScrollableElement,
        tab::{Tab, TabBar},
    },
    prelude::FluentBuilder as _,
    *,
};
use parking_lot::Mutex;

use crate::{
    config::{
        ai::AgentRules,
        connection::{self, ConnectionConfig, DatabaseKind},
        keyring,
        settings::DEFAULT_GRID_ROW_HEIGHT,
    },
    db::{
        DatabaseDriver, QueryResultSet,
        ddl::{ColumnChange as DdlColumnChange, FieldAction, NewColumn, TableDraft},
        schema::TableSchema,
        value::DbValue,
    },
    engine::{NameQuotes, Namespace},
    error_text::{error_report, error_text},
    export,
    i18n::{tf, tr},
    import,
    runtime::AppRuntime,
    sql_completion::{self, SqlCompletionProvider},
    state::{AppState, HistoryEntry, SqlSnippet},
    studio::{
        agent::plugin::{Access as PluginAccess, Shelf},
        assistant::BuiltIn,
    },
};

mod lifecycle;
mod memory;
mod session;
mod sessions;
mod style;
use session::TabSource;
mod agent;
pub(crate) fn bind_agent_keys(cx: &mut App) {
    agent::bind_agent_keys(cx);
    inline::bind_keys(cx);
    #[cfg(target_os = "macos")]
    cx.bind_keys([KeyBinding::new(
        "ctrl-enter",
        editor::InlineAssist,
        Some("TabulaSqlEditor"),
    )]);
}
mod ai_input;
mod ai_parts;
mod ai_settings;
mod batch;
mod buffers;
use buffers::Output;
mod catalog;
mod chrome;
mod collections;
mod comparison;
mod confirm;
mod connection_sync;
pub(crate) mod connections;
mod ddl;
mod designer;
mod diagram;
mod dock;
mod editor;
mod editor_commands;
mod editor_menu;
mod edits;
mod exchange;
mod exports;
mod field_editor;
mod fields;
mod grid;
mod imports;
mod inline;
mod inspector;
mod links;
mod metadata;
mod motion;
mod overlays;
mod panels;
mod parameters;
mod paste;
mod pinned;
mod pins;
mod plan;
mod plugins;
mod preferences;
mod profiles;
mod query;
mod records;
mod results;
mod saved_queries;
mod scripts;
mod sidebar;
mod sql_insight;
mod sql_text;
mod status;
mod structure;
mod studio;
#[cfg(target_os = "macos")]
pub(crate) use studio::{Page as ToolPage, ToolScope};
mod table_menu;
mod table_query;
mod tabs;
#[cfg(test)]
mod tests;
mod transactions;
mod transfer;
mod workbench;
mod workspace;
use sql_text::SqlText;
use style::*;
use transactions::TransactionAction;
use workbench::{Direction, Layout as WorkspaceLayout, Panel as WorkspacePanel, Visits};

gpui_kit::actions!([
    ToggleCommandPalette,
    OpenPreferences,
    ShowAbout,
    CheckForUpdates,
    OpenGuide,
    ReportIssue,
    OpenLogs,
    NewConnection,
    ToggleQueryLog,
    ToggleHistory,
    NavigateBack,
    NavigateForward,
    NextDocument,
    PreviousDocument,
    SplitQuery,
    NewQuery,
    OpenScript,
    CloseQueryTab,
    ReopenQuery,
    QuitWorkspace,
    SearchObjects,
    ToggleFocus,
    ToggleSidebar,
    ToggleInspector,
    ShowOutline,
    ShowProblems,
    SearchQueries,
    ExecuteQuery,
    ExecuteAllQuery,
    EditWithAi,
    AddSqlToAgent,
    NewAgent,
    ToggleAgentFocus,
    FocusAgentThreads,
    CommitGridChanges,
    FindInGrid,
    EditNextCell,
    EditPreviousCell,
    CancelGridEdit,
    RefreshObjects,
    StopQuery
]);
/// Registers the help commands, which also work while a dialog is open.
pub fn init_help(cx: &mut App) {
    preferences::about::init(cx);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TableChange {
    Create,
    Alter,
    Drop,
    Truncate,
}
#[derive(Clone)]
enum QueryIntent {
    Editor,
    Explain(bool),
    Transaction(TransactionAction),
    Table { name: String, change: TableChange },
}
impl QueryIntent {
    fn is_designer_action(&self) -> bool {
        matches!(
            self,
            Self::Table {
                change: TableChange::Create | TableChange::Alter,
                ..
            }
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResultsMode {
    Auto,
    Collapsed,
    Expanded,
}

/// Presentation state is local to one tab even when two dock groups
/// remain visible. Row storage is shared with the async query task.
struct TabPresentation {
    /// One unmodified object preview may be replaced in each group.
    preview: bool,
    analysis: Option<Rc<sql_completion::Navigation>>,
    draft_task: Option<Task<()>>,
    analysis_task: Option<Task<()>>,
    inspect_sql: bool,
    horizontal: ScrollHandle,
    vertical: UniformListScrollHandle,
    selection: Option<results::SavedSelection>,
    focus: FocusHandle,
    hidden: BTreeSet<String>,
    widths: BTreeMap<String, f32>,
    frozen: BTreeSet<String>,
    messages: bool,
    results_mode: ResultsMode,
    batch: Option<Rc<batch::BatchReport>>,
    pins: Vec<pins::Pin>,
    source: Option<sql_completion::Source>,
    comparison: Option<Entity<comparison::View>>,
    schema: Option<TableSchema>,
    inspected_field: Option<String>,
}
impl TabPresentation {
    fn new(cx: &mut App) -> Self {
        Self {
            preview: false,
            analysis: None,
            draft_task: None,
            analysis_task: None,
            inspect_sql: false,
            horizontal: ScrollHandle::new(),
            vertical: UniformListScrollHandle::new(),
            selection: None,
            focus: cx.focus_handle(),
            hidden: BTreeSet::new(),
            widths: BTreeMap::new(),
            frozen: BTreeSet::new(),
            messages: false,
            results_mode: ResultsMode::Auto,
            batch: None,
            pins: vec![],
            source: None,
            comparison: None,
            schema: None,
            inspected_field: None,
        }
    }
}

struct QueryTab {
    presentation: TabPresentation,
    edit_history: edits::GridHistory,
    title: String,
    is_welcome: bool,
    /// The connection that an SQL tab runs on. An object tab has it in its context.
    connection: Option<String>,
    grid_context: Option<GridTabContext>,
    structure_context: Option<ObjectTabContext>,
    state: Entity<EditorState>,
    panel: Entity<SqlEditorDockPanel>,
    results: Arc<Mutex<Vec<QueryResultSet>>>,
    output: Arc<Mutex<String>>,
    execution_plan: plan::Shared,
    selected_result: usize,
    ai: inline::Slot,
}

impl QueryTab {
    fn is_sql(&self) -> bool {
        !self.is_welcome && self.grid_context.is_none() && self.structure_context.is_none()
    }
    /// The connection that the tab belongs to, open or not.
    fn connection(&self) -> Option<&str> {
        self.object()
            .map(|(source, _)| source.connection_id.as_str())
            .or(self.connection.as_deref())
    }
    fn object(&self) -> Option<(&TabSource, &str)> {
        self.grid_context
            .as_ref()
            .map(|g| (&g.source, g.table.as_str()))
            .or_else(|| {
                self.structure_context
                    .as_ref()
                    .map(|t| (&t.source, t.table.as_str()))
            })
    }
}

fn clear_query_result_sets(results: &Arc<Mutex<Vec<QueryResultSet>>>) -> usize {
    let mut results = results.lock();
    let cell_count = results.iter().fold(0usize, |count, result| {
        count.saturating_add(result.rows.len().saturating_mul(result.columns.len()))
    });
    results.clear();
    cell_count
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct ObjectTabContext {
    #[serde(flatten)]
    source: TabSource,
    table: String,
    is_view: bool,
    structure_tab: usize,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct GridTabContext {
    #[serde(flatten)]
    source: TabSource,
    table: String,
    is_view: bool,
    #[serde(skip)]
    session: GridTabSession,
}
#[derive(Clone)]
struct GridTabSession {
    awaiting_refresh: bool,
    loaded: bool,
    page_size: u32,
    page_offset: u64,
    grid_total_rows: Option<u64>,
    grid_has_more: bool,
    estimated_count: bool,
    order_by: Vec<(String, bool)>,
    hidden_columns: BTreeSet<String>,
    column_widths: BTreeMap<String, f32>,
    frozen_columns: BTreeSet<String>,
    filter: String,
    visual_conditions: Vec<table_query::VisualCondition>,
    condition_column: Option<String>,
    condition_operator: usize,
}
#[derive(Clone, Default)]
struct PluginCatalogItem {
    id: String,
    name: String,
    version: String,
    access: PluginAccess,
    manifest_error: Option<String>,
    load_error: Option<String>,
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
    rows.lock().clear();
}
struct SqlEditorDockPanel {
    cursor_status: Option<Entity<workbench::CursorStatus>>,
    saved_query: Option<(i64, String)>,
    script_path: Option<std::path::PathBuf>,
    /// Saved with the layout, so that a restored query keeps its connection.
    connection: Option<String>,
    panel_size: Option<Size<Pixels>>,
    /// The strip shares its width between the tabs of this group only.
    group_tab_count: usize,
    /// Only the displayed panel is measured when a split is resized.
    visible_peer: Option<WeakEntity<Self>>,
    _group_changes: Option<Subscription>,
    _draft_changes: Option<Subscription>,
    title: String,
    grid_context: Option<GridTabContext>,
    structure_context: Option<ObjectTabContext>,
    editor: Entity<EditorState>,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
}
#[derive(Clone, Copy)]
enum ObjectCatalogCategory {
    Tables,
    Indexes,
    Functions,
}
enum LoadedObjectCategory {
    Tables(TableNames),
    Indexes(Vec<String>),
    Functions(Vec<String>),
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
                if let (Some(title), Some(context)) = (title, info.get("grid_context"))
                    && let Ok(context) = serde_json::from_value::<GridTabContext>(context.clone())
                {
                    tabs.push((title.to_owned(), Some(context), None));
                }
            }
            Some("structure") => {
                if let (Some(title), Some(context)) = (title, info.get("structure_context"))
                    && let Ok(context) = serde_json::from_value::<ObjectTabContext>(context.clone())
                {
                    tabs.push((title.to_owned(), None, Some(context)));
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

/// The connections of the saved SQL tabs, by tab title.
fn saved_tab_connections(state: &DockAreaState) -> HashMap<String, String> {
    fn collect(state: &PanelState, found: &mut HashMap<String, String>) {
        if state.panel_name == "sql_editor"
            && let PanelInfo::Panel(info) = &state.info
            && let Some(title) = info.get("title").and_then(serde_json::Value::as_str)
            && let Some(id) = info.get("connection").and_then(serde_json::Value::as_str)
        {
            found.insert(title.to_owned(), id.to_owned());
        }
        for child in &state.children {
            collect(child, found);
        }
    }

    let mut found = HashMap::new();
    collect(&state.center, &mut found);
    for dock in [&state.left_dock, &state.right_dock, &state.bottom_dock]
        .into_iter()
        .flatten()
    {
        collect(dock.panel(), &mut found);
    }
    found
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
        if let Some(connection) = &self.connection {
            info["connection"] = connection.as_str().into();
        }
        if let Some(context) = &self.grid_context {
            info["tab_type"] = "data_grid".into();
            info["grid_context"] = serde_json::to_value(context).unwrap_or_default();
        }
        if let Some(context) = &self.structure_context {
            info["tab_type"] = "structure".into();
            info["structure_context"] = serde_json::to_value(context).unwrap_or_default();
        }
        state.info = PanelInfo::panel(info);
        state
    }
    fn on_added_to(
        &mut self,
        group: WeakEntity<TabGroup>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The group cannot be read yet: it is still taking the panel in.
        cx.defer_in(window, move |panel, _, cx| {
            let Some(group) = group.upgrade() else {
                return;
            };
            panel.note_group_size(&group, cx);
            panel._group_changes = Some(cx.observe(&group, |panel, group, cx| {
                panel.note_group_size(&group, cx);
            }));
            // A tab that opens while the window is drawn, as after connecting, changes the group
            // without telling its observers. The tabs beside it learn of it here.
            group.update(cx, |_, cx| cx.notify());
        });
    }
    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !active {
            return;
        }
        let editor_id = self.editor.entity_id();
        let _ = self.workspace.update(cx, |workspace, cx| {
            if workspace.restoring_layout {
                return;
            }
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
        None
    }
    fn title(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.tab_caption(window, cx)
    }
    fn inner_padding(&self, _: &App) -> bool {
        false
    }
    fn toolbar_buttons(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Vec<Button>> {
        self.pane_buttons(window, cx)
    }
    fn zoom_control(&self, _: &App) -> Option<gpui_kit::component::dock::PanelControl> {
        Some(gpui_kit::component::dock::PanelControl::Toolbar)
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
        let viewport = window.viewport_size();
        // Dock bounds update after prepaint. Constrain the previous frame's
        // measurement immediately when resizing down, including compact layouts.
        let max_height =
            (viewport.height - WINDOW_TITLE_HEIGHT - TAB_STRIP_HEIGHT - STATUS_HEIGHT).max(px(0.));
        let mut bounds = self
            .panel_size
            .unwrap_or_else(|| size(viewport.width - px(250.), max_height));
        bounds.height = bounds.height.min(max_height);
        bounds.width = bounds.width.min(viewport.width);
        let width = f32::from(bounds.width);
        let editor = self.editor.clone();
        let editor_id = editor.entity_id();
        let owner = self.workspace.clone();
        let content = self
            .workspace
            .update(cx, |workspace, cx| {
                let Some(index) = workspace
                    .query_tabs
                    .iter()
                    .position(|t| t.state.entity_id() == editor_id)
                else {
                    return div().size_full();
                };
                let tab = &workspace.query_tabs[index];
                if self.title == "Welcome" {
                    workspace.render_welcome(window, cx)
                } else if index != workspace.active_tab_index && !tab.is_sql() {
                    workspace.render_background_object(tab, width, window, cx)
                } else if let Some(context) = &self.grid_context {
                    workspace.render_grid_tab(context, width, window, cx)
                } else if let Some(context) = &self.structure_context {
                    workspace.render_structure_tab(context, width, window, cx)
                } else {
                    workspace.render_sql_console(tab, width, f32::from(bounds.height), window, cx)
                }
            })
            .unwrap_or_else(|_| div().size_full());
        let panel = cx.weak_entity();
        let last_size = self.panel_size;
        let content = motion::enter_fade_slide(
            ("tab-panel-enter", editor_id),
            content,
            px(0.),
            px(8.),
            0.15,
            std::time::Duration::from_millis(180),
            cx,
        );
        let document = div()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .bg(paper())
            .child(content)
            .capture_any_mouse_down(move |_, w, cx| {
                let _ = owner.update(cx, |s, cx| {
                    if s.has_overlay() {
                        cx.stop_propagation();
                        return;
                    }
                    let Some(index) = s
                        .query_tabs
                        .iter()
                        .position(|t| t.state.entity_id() == editor_id)
                    else {
                        return;
                    };
                    if index != s.active_tab_index {
                        let object = !s.query_tabs[index].is_sql();
                        s.activate_dock_tab(index, w, cx);
                        if s.active_tab_index != index || object {
                            cx.stop_propagation();
                            w.prevent_default();
                        }
                    }
                });
            })
            .on_children_prepainted(move |children, window, cx| {
                if let Some(bounds) = children.first()
                    && bounds.size.width > px(0.)
                    && bounds.size.height > px(0.)
                    && last_size != Some(bounds.size)
                {
                    let size = bounds.size;
                    let panel = panel.clone();
                    window.defer(cx, move |_, cx| {
                        let _ = panel.update(cx, |p, cx| {
                            if p.panel_size != Some(size) {
                                p.panel_size = Some(size);
                                cx.notify();
                            }
                        });
                    });
                }
            });
        column()
            .id(("document-pane", editor_id))
            .test_support()
            .size_full()
            .bg(paper())
            .child(document)
    }
}
struct RawLogDockPanel {
    workspace: WeakEntity<Workspace>,
    buffers: buffers::Buffers,
    state: AppState,
    focus_handle: FocusHandle,
    watch_started: bool,
    /// Whether the panel is too narrow to show the connection beside the SQL.
    narrow: bool,
    expanded: Option<(String, String)>,
}
struct CellInspectorDockPanel {
    workspace: WeakEntity<Workspace>,
    outline: inspector::columns::Outline,
    symbols: inspector::symbols::Symbols,
    locked: Option<inspector::context::Locked>,
    edit_input: Entity<TextareaState>,
    focus_handle: FocusHandle,
    last_cell: Option<u64>,
    page: usize,
    thumbnail: Option<inspector::picture::Picture>,
    show_raw: bool,
    collapsed_json: BTreeSet<String>,
}
struct SidebarDockPanel {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    object_scroll: UniformListScrollHandle,
    connections: sidebar::ConnectionList,
    tree: sidebar::TreeCache,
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
        Some(tr("数据库").into())
    }
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().child(tr("数据库"))
    }
    fn title_bar(&self, _: &App) -> bool {
        false
    }
    fn inner_padding(&self, _: &App) -> bool {
        false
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
struct ColumnResizeDrag {
    column: String,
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
    file: import::FileSettings,
    sample: usize,
    path: std::path::PathBuf,
    table: String,
    schema: TableSchema,
    source_data: Arc<import::ImportData>,
    mapping: Vec<Option<String>>,
}
#[derive(Clone)]
struct StagedRowEdit {
    columns: Arc<Vec<String>>,
    original: GridRowSelection,
    updated: Arc<Vec<DbValue>>,
}
type StagedRowDelete = (Arc<Vec<String>>, GridRowSelection);
#[derive(Clone)]
struct StagedRowInsert {
    columns: Arc<Vec<String>>,
    values: Arc<Vec<DbValue>>,
    explicit_values: Vec<bool>,
}
#[derive(Default, Clone)]
struct GridDraftSnapshot {
    edits: BTreeMap<usize, StagedRowEdit>,
    deletions: BTreeMap<usize, StagedRowDelete>,
    inserts: Vec<StagedRowInsert>,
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
fn grid_edit_text(value: &DbValue) -> String {
    let text = value.display();
    if matches!(value, DbValue::Text(_))
        && text.trim_start_matches('\\').eq_ignore_ascii_case("NULL")
    {
        format!("\\{text}")
    } else {
        text
    }
}

fn parse_grid_input(
    input: &str,
    original: &DbValue,
    kind: &DatabaseKind,
    field: Option<&crate::db::schema::TableColumn>,
) -> anyhow::Result<DbValue> {
    if let Some(field) = field {
        anyhow::ensure!(
            !import::is_non_importable_column(kind, field),
            tr("该字段由数据库生成，不能直接修改")
        );
        if input.eq_ignore_ascii_case("NULL") {
            return Ok(DbValue::Null);
        }
        if input == grid_edit_text(original) && !matches!(original, DbValue::Null) {
            return Ok(original.clone());
        }
        let lower = field.data_type.to_ascii_lowercase();
        let ty = lower.split(['(', ' ']).next().unwrap_or_default();
        // SQLite stores whole DECIMAL values as INTEGER. Keep exact user-entered
        // decimal digits through SQL generation instead of rounding a float.
        if matches!(ty, "decimal" | "numeric") {
            let value = DbValue::Text(input.trim().to_owned());
            import::validate_numeric_value(kind, field, &value)?;
            return Ok(value);
        }
        if matches!(ty, "real" | "float" | "float4" | "float8" | "double") {
            return parse_grid_value(input, &DbValue::Float(0.));
        }
        if matches!(ty, "boolean" | "bool") {
            return parse_grid_value(input, &DbValue::Bool(false));
        }
        if matches!(
            ty,
            "blob"
                | "bytea"
                | "binary"
                | "varbinary"
                | "image"
                | "tinyblob"
                | "mediumblob"
                | "longblob"
        ) && matches!(original, DbValue::Null)
        {
            return parse_grid_value(input, &DbValue::Bytes(Vec::new()));
        }
        if matches!(ty, "json" | "jsonb") {
            return parse_grid_value(input, &DbValue::Json(String::new()));
        }
        let value = parse_grid_value(input, original)?;
        import::validate_numeric_value(kind, field, &value)?;
        return Ok(value);
    }
    parse_grid_value(input, original)
}

fn parse_grid_value(input: &str, original: &DbValue) -> anyhow::Result<DbValue> {
    if input.eq_ignore_ascii_case("NULL") {
        return Ok(DbValue::Null);
    }
    let text = input
        .strip_prefix('\\')
        .filter(|text| text.trim_start_matches('\\').eq_ignore_ascii_case("NULL"))
        .unwrap_or(input);
    Ok(match original {
        DbValue::Null | DbValue::Text(_) => DbValue::Text(text.to_string()),
        DbValue::Bool(_) => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "1" => DbValue::Bool(true),
            "false" | "0" => DbValue::Bool(false),
            _ => anyhow::bail!(tr("请输入 true 或 false")),
        },
        DbValue::Int(_) => DbValue::Int(text.trim().parse().context(tr("请输入整数"))?),
        DbValue::Float(_) => {
            let value = text.trim().parse::<f64>().context(tr("请输入数字"))?;
            if !value.is_finite() {
                anyhow::bail!(tr("数值必须是有限数"));
            }
            DbValue::Float(value)
        }
        DbValue::Json(_) => {
            let parsed: serde_json::Value =
                serde_json::from_str(text).context(tr("请输入有效的 JSON"))?;
            DbValue::Json(parsed.to_string())
        }
        DbValue::Bytes(_) => {
            let text = text.trim();
            if !text.is_ascii() || !text.len().is_multiple_of(2) {
                anyhow::bail!(tr("二进制值需要偶数个十六进制字符"));
            }
            let bytes = (0..text.len())
                .step_by(2)
                .map(|index| {
                    u8::from_str_radix(&text[index..index + 2], 16)
                        .context(tr("请输入有效的十六进制字节"))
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
    settings: &mut crate::config::settings::AppSettings,
    cx: &mut App,
) {
    settings.editor_font_family = installed_font(settings.editor_font_family.trim(), cx)
        .unwrap_or_else(|| "monospace".into());
    let light = if settings.follow_system {
        matches!(
            appearance,
            gpui_kit::WindowAppearance::Light | gpui_kit::WindowAppearance::VibrantLight
        )
    } else {
        settings.light_theme
    };
    apply_theme(light, cx);
    motion::apply_motion_preference(settings.motion, cx);
}

fn history_database_name(config: &ConnectionConfig) -> String {
    match config.kind.info().namespace {
        Namespace::Fixed(name) => config.sqlite_path.clone().unwrap_or_else(|| name.into()),
        Namespace::Database(fallback) => config.database.clone().unwrap_or_else(|| fallback.into()),
        Namespace::Schema { .. } => config.database.clone().unwrap_or_default(),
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
impl Active {
    fn dialect(&self) -> &DatabaseKind {
        self.driver.sql_dialect().unwrap_or(&self.config.kind)
    }
}
/// What the sidebar lists under tables and views.
struct TableNames {
    /// Tables and views of every kind, in order.
    all: Vec<String>,
    views: BTreeSet<String>,
    /// The views that keep their rows.
    materialized: BTreeSet<String>,
}
impl TableNames {
    async fn load(driver: &dyn DatabaseDriver, database: &str) -> anyhow::Result<Self> {
        let (mut all, views, materialized) = tokio::try_join!(
            driver.list_tables(database),
            driver.list_views(database),
            driver.list_materialized_views(database),
        )?;
        let materialized: BTreeSet<_> = materialized.into_iter().collect();
        let mut views: BTreeSet<_> = views.into_iter().collect();
        views.extend(materialized.iter().cloned());
        all.extend(views.iter().cloned());
        all.sort_unstable();
        all.dedup();
        Ok(Self {
            all,
            views,
            materialized,
        })
    }
}
struct ObjectCatalog {
    tables: TableNames,
    indexes: Vec<String>,
    functions: Vec<String>,
    databases: Vec<String>,
    schemas: Vec<String>,
}

async fn load_object_catalog(
    driver: &dyn DatabaseDriver,
    database: &str,
) -> anyhow::Result<ObjectCatalog> {
    let (tables, indexes, functions, databases, schemas) = tokio::try_join!(
        TableNames::load(driver, database),
        driver.list_indexes(database),
        driver.list_functions(database),
        driver.list_databases(),
        driver.list_schemas(),
    )?;
    Ok(ObjectCatalog {
        tables,
        indexes,
        functions,
        databases,
        schemas,
    })
}

fn export_cancelled_notice(operation: &str, error: &anyhow::Error) -> String {
    let detail = error_text(error);
    if detail.contains("database cancellation failed") {
        tf!(
            "已取消{operation}并移除临时文件。数据库查询可能仍在运行 · {detail}",
            "Canceled {operation} and removed the temporary file. The database query may still be \
             running · {detail}"
        )
    } else {
        tf!(
            "已取消{operation}，临时文件已清理",
            "Canceled {operation} and removed the temporary file"
        )
    }
}

/// The result and its column names are shared until a cell is edited.
/// Rows added on a locked page follow its database rows in display order.
#[derive(Clone)]
struct GridPick {
    order: Arc<Vec<usize>>,
    columns: Arc<Vec<String>>,
    values: GridRowSelection,
    row: usize,
    col: usize,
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
            Self::Query { rows, index } => rows.get(*index).map(Vec::as_slice).unwrap_or_default(),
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
    for (index, width) in &scrollable {
        let start = cursor;
        let end = start + width;
        if end >= left && start <= right {
            visible.insert(*index);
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
            .map(|(index, _)| *index);
        visible.extend(nearest);
    }
    let (Some(&first_index), Some(&last_index)) = (visible.first(), visible.last()) else {
        return (visible, 0., 0.);
    };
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
    (visible, leading, trailing)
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
    // A cell is at most 1000 px wide. Avoid shaping megabytes of text on
    // every scroll. The inspector, clipboard and exporters use the raw value.
    match value {
        DbValue::Bytes(bytes) if bytes.len() > 12 => {
            let prefix = DbValue::Bytes(bytes[..12].to_vec()).display();
            format!("{} B · {}…", bytes.len(), prefix)
        }
        DbValue::Text(text) | DbValue::Json(text) | DbValue::DateTime(text) if text.len() > 192 => {
            match text.char_indices().nth(192) {
                Some((end, _)) => format!("{}…", &text[..end]),
                None => text.clone(),
            }
        }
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
    let rules = kind.rules();
    let lexical = &rules.lexical;
    let brackets_quote = rules.text.quotes == NameQuotes::Bracket;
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
            || (bytes[index] == b'#' && lexical.hash_comments && !hash_operator)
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
        if brackets_quote && bytes[index] == b'[' {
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
        if lexical.dollar_quotes && bytes[index] == b'$' {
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
            backslash_escapes_quote = match bytes[index] {
                b'"' => lexical.backslash_double_quotes,
                b'`' => lexical.backslash_backticks,
                _ => {
                    lexical.backslash_strings
                        || lexical.escape_strings
                            && index > 0
                            && matches!(bytes[index - 1], b'E' | b'e')
                            && (index < 2
                                || !(bytes[index - 2].is_ascii_alphanumeric()
                                    || matches!(bytes[index - 2], b'_' | b'$')
                                    || bytes[index - 2] >= 0x80))
                }
            };
            index += 1;
            continue;
        }
        if matches!(bytes[index], b'(' | b'[' | b'{') {
            stack.push((bytes[index], index));
        } else if let Some(open) = opening_for(bytes[index])
            && let Some((_, opening)) = stack.pop_if(|(candidate, _)| *candidate == open)
            && (opening == target || index == target)
        {
            return Some((opening..opening + 1, index..index + 1));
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
        _ => anyhow::bail!(tr("不支持的复制格式")),
    }
}
pub struct Workspace {
    fields: fields::Fields,
    settings_snapshot: crate::config::settings::AppSettings,
    ai_panel: Entity<ai_settings::AiPanel>,
    about: preferences::about::State,
    configs: Vec<ConnectionConfig>,
    collapsed_connection_folders: BTreeSet<String>,
    /// The connection of the selected tab.
    session: sessions::Session,
    /// The other open connections, by connection ID.
    parked: BTreeMap<String, sessions::Session>,
    opening: BTreeMap<String, sessions::Opening>,
    connection_errors: BTreeMap<String, String>,
    /// The connection to show as soon as it is open.
    wanted_connection: Option<String>,
    runtime: Arc<AppRuntime>,
    job_hub: crate::studio::jobs::Hub,
    copied_table: Option<studio::CopiedTable>,
    /// Finds the plugins. It opens none.
    plugin_manager: Option<gpui_shell::plugin::PluginManager>,
    /// Each open plugin has a manager of its own, because the interface of a manager is the same
    /// for all its plugins, and a plugin must not speak for another one.
    open_plugins: Vec<plugins::OpenPlugin>,
    agent_plugins: Shelf,
    plugin_formatters: crate::plugin_api::SharedCellFormatters,
    plugin_rows: crate::plugin_api::SharedRows,
    plugin_rows_cache_key: Option<PluginRowsCacheKey>,
    plugin_catalog: Vec<PluginCatalogItem>,
    plugin_refreshing: bool,
    plugin_manager_error: Option<String>,
    shortcut_draft: crate::shortcuts::Overrides,
    shortcut_capture: Option<preferences::ShortcutCapture>,
    vim_mode_enabled: bool,
    vim_insert_mode: bool,
    bracket_decorations: Option<gpui_kit::component::input::RangeDecorationCollection>,
    /// Marks the match while the find field has the focus: an editor without it draws no
    /// selection.
    found_decoration: Option<gpui_kit::component::input::RangeDecorationCollection>,
    dock_area: Option<Entity<DockArea>>,
    sidebar_panel: Option<Entity<SidebarDockPanel>>,
    structure_request_revision: Arc<AtomicU64>,
    raw_log_panel: Option<Entity<RawLogDockPanel>>,
    inspector_panel: Option<Entity<CellInspectorDockPanel>>,
    dock_layout_state: Option<DockAreaState>,
    memory: memory::Memory,
    restoring_layout: bool,
    layout_write: Option<Task<()>>,
    focus_layout: Option<DockAreaState>,
    dock_layout_revision: Arc<AtomicU64>,
    dock_layout_subscription: Option<Subscription>,
    input: Option<Entity<EditorState>>,
    query_tabs: Vec<QueryTab>,
    closed_queries: Vec<tabs::ClosedQuery>,
    close_warning: Option<lifecycle::CloseWarning>,
    active_tab_index: usize,
    visits: Visits,
    next_tab_number: usize,
    connection_form_open: bool,
    remove_connection_id: Option<String>,
    form_test: Option<tokio_util::sync::DropGuard>,
    form_revision: u64,
    form_connect_on_save: bool,
    connection_form_kind: DatabaseKind,
    odbc_sources: Vec<(String, String)>,
    redis_form: Option<connections::RedisForm>,
    oracle_form: Option<connections::OracleForm>,
    snowflake_form: Option<connections::SnowflakeForm>,
    connection_ssl_mode: u8,
    connection_form_read_only: bool,
    /// When the agent asks before it uses the connection in the form.
    agent_rules: AgentRules,
    /// Whether the agent may write to it although it is production.
    agent_production: bool,
    editing_connection_id: Option<String>,
    login_request: Option<connections::LoginRequest>,
    prompt_password: bool,
    object_cursor: Option<usize>,
    /// The single search bar belongs to its document even when another split has focus.
    find_editor: Option<EntityId>,
    find_whole_word: bool,
    find_regex: bool,
    find_case_sensitive: bool,
    condition_column: Option<String>,
    condition_operator: usize,
    visual_conditions: Vec<table_query::VisualCondition>,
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
    file_dialog: Option<exchange::FileDialog>,
    import_preview: Option<ImportPreview>,
    import_error_log: Option<Vec<u8>>,
    import_conflict: import::ConflictStrategy,
    sql_dump_mode: export::SqlDumpMode,
    selected_result: usize,
    notice: Arc<Mutex<String>>,
    status_detail: Option<String>,
    status_focus: FocusHandle,
    state: AppState,
    history_entries: Vec<HistoryEntry>,
    favorite_entries: Vec<HistoryEntry>,
    snippet_entries: Vec<SqlSnippet>,
    saved_queries: Vec<crate::state::SavedQuery>,
    requested_saved_queries: Option<(String, String, u64)>,
    saved_queries_load_revision: Arc<AtomicU64>,
    saved_query_dialog: Option<saved_queries::SavedQueryDialog>,
    requested_history: Option<(String, u64)>,
    history_load_revision: Arc<AtomicU64>,
    links: links::Links,
    selected_cell: Option<GridPick>,
    selection_revision: u64,
    selected_grid_anchor: Option<(usize, usize)>,
    grid_drag: Option<EntityId>,
    selected_grid_range: Option<results::GridRange>,
    grid_query: bool,
    editing_cell: Option<(usize, usize)>,
    ddl_flags: [bool; 3],
    ddl_section: usize,
    ddl_field_edit: Option<(String, FieldAction)>,
    ddl_index_columns: Vec<String>,
    ddl_index_unique: bool,
    import_proposal: Option<transfer::ProposedTable>,
    ddl_draft_open: bool,
    completed_table_change: Option<(String, TableChange)>,
    ddl_new_table: bool,
    ddl_draft: TableDraft,
    ddl_form: ddl::DdlDesignerForm,
    staged_row_edits: BTreeMap<usize, StagedRowEdit>,
    staged_row_deletions: BTreeMap<usize, StagedRowDelete>,
    staged_row_inserts: Vec<StagedRowInsert>,
    grid_sql_preview: Option<edits::preview::GridPreview>,
    grid_conflict: Option<edits::conflict::Conflict>,
    danger_pending: bool,
    pending_sql: Option<(String, QueryIntent)>,
    pending_restore_path: Option<std::path::PathBuf>,
    schema: Arc<Mutex<Option<TableSchema>>>,
    schema_diffs: Arc<Mutex<Option<Vec<crate::db::schema_diff::SchemaDiff>>>>,
    schema_diff_revision: Arc<AtomicU64>,
    er_diagram: Arc<Mutex<Option<crate::db::erd::ErDiagram>>>,
    er_diagram_revision: Arc<AtomicU64>,
    diagram_focus: Option<String>,
    structure_tab: usize,
    structure_ddl_editor: Option<(String, String, Entity<EditorState>)>,
    palette_open: bool,
    studio: Option<Entity<studio::Studio>>,
    tools: BTreeMap<EntityId, studio::host::Mounted>,
    /// The open conversations. Their tabs own them.
    agents: Vec<WeakEntity<agent::Agent>>,
    agent_sidebar: bool,
    /// A drag overrides the configured width only for this workspace session.
    agent_sidebar_width: Option<Rems>,
    agent_return_focus: Option<FocusHandle>,
    model_drafts: studio::Drafts,
    param_prompt: Option<parameters::Prompt>,
    records: Option<Entity<records::Records>>,
    cell_detail: Option<Entity<inspector::detail::CellDetail>>,
    last_export: Option<std::path::PathBuf>,
    execution_plan: plan::Shared,
    is_importing: bool,
    restore_cancel: Option<tokio_util::sync::CancellationToken>,
    sidebar_history_tab: bool,
    history_favorites_only: bool,
    connection_page: connections::ConnectionPage,
    ssh_form: connections::SshForm,
    tunnel_form: connections::TunnelForm,
    form_uri_mode: bool,
    preferences_page: usize,
    settings_ui: preferences::SettingsUiState,
    /// The status message from before the settings page opened. Only a newer one belongs to it.
    preferences_notice: String,
    overlay_feedback: Option<String>,
    /// The field of the connection dialog that the feedback is about.
    invalid_field: Option<EntityId>,
    live_inputs: Vec<Subscription>,
    palette_index: usize,
    palette_scroll: ScrollHandle,
    palette_scope: overlays::Scope,
    tool_source: Option<studio::Page>,
    pending_tool: Option<(studio::Page, String)>,
    grid_conditions_open: bool,
    /// The condition was added without the value it needs.
    condition_incomplete: bool,
    /// Why the text of the cell being edited was not taken.
    cell_error: Option<String>,
    show_messages: bool,
    workspace_focus: Option<FocusHandle>,
    overlay_was_open: bool,
    /// Keeps the Tab key inside the open overlay.
    overlay_focus: FocusHandle,
    /// The overlay that took the focus last.
    focused_overlay: std::cell::Cell<Option<&'static str>>,
    last_overlay: std::cell::Cell<Option<overlays::ClosingOverlay>>,
    result_panel_height: f32,
    light_theme: bool,
    follow_system_theme: bool,
    formatter_lowercase_keywords: bool,
    formatter_indent_width: u8,
    editor_font_size: u8,
    grid_row_height: u8,
    editor_font_family: String,
    perf_scroll_config: Option<crate::perf_harness::ScrollConfig>,
    draft_revision: Arc<AtomicU64>,
    settings_revision: Arc<AtomicU64>,
    grid_request_revision: Arc<AtomicU64>,
    connection_revision: u64,
    catalog_revisions: u64,
    connection_persist_revision: Arc<AtomicU64>,
    sync_monitor_started: bool,
    sync_file_stamp: Arc<Mutex<Option<crate::config::sync::FileStamp>>>,
    filter_subscription: Option<Subscription>,
    restored_drafts: Vec<String>,
}
impl Workspace {
    pub fn from_settings(
        settings: crate::config::settings::AppSettings,
        runtime: AppRuntime,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        #[cfg(target_os = "macos")]
        cx.observe_self(|workspace, cx| {
            crate::app_menu::sync_connection(workspace.tool_scope(), cx);
        })
        .detach();
        // Load small local configuration before the first frame. Deferring this
        // to an async task can leave GPUI parked on the loading view on startup.
        let settings_snapshot = settings.clone();
        let agent_sidebar = settings.ai.preferences.open_thread_list;
        let runtime = Arc::new(runtime);
        let agent_plugins = Shelf::default();
        let ai_panel = {
            let plugins = agent_plugins.clone();
            let (saved, runtime) = (settings.ai.clone(), runtime.clone());
            cx.new(|cx| ai_settings::AiPanel::new(saved, plugins, runtime, window, cx))
        };
        cx.observe(&ai_panel, |s, _, cx| {
            if s.settings_ui.is_open() && s.preferences_page == 3 {
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(&ai_panel, |s, _, changed: &ai_settings::Changed, cx| {
            s.apply_ai_settings(&changed.0, cx);
        })
        .detach();
        cx.subscribe_in(
            &ai_panel,
            window,
            |s, _, edit: &ai_settings::EditRules, w, cx| {
                s.edit_agent_rules(&edit.0, w, cx);
            },
        )
        .detach();
        cx.subscribe_in(
            &ai_panel,
            window,
            |s, _, section: &ai_settings::Section, w, cx| {
                s.ai_preferences(*section, w, cx);
            },
        )
        .detach();
        cx.subscribe(&ai_panel, |s, _, _: &ai_settings::ActionsChanged, cx| {
            s.offer_ai_actions(cx);
        })
        .detach();
        let perf_scroll_config = crate::perf_harness::scroll_config();

        let mut configs = connection::load_connections().unwrap_or_default();
        configs.insert(0, ConnectionConfig::demo());
        let (dock_layout_state, memory) = if perf_scroll_config.is_some() {
            (None, memory::Memory::default())
        } else {
            memory::Memory::load()
        };
        let restored_drafts = if perf_scroll_config.is_some() {
            vec!["-- Tabula synthetic scroll benchmark".into()]
        } else {
            crate::config::settings::load_drafts()
        };
        let editor_font_family = if settings.editor_font_family.trim().is_empty() {
            "monospace".into()
        } else {
            settings.editor_font_family.clone()
        };
        let workspace = Self {
            fields: fields::Fields::new(&settings, &editor_font_family, window, cx),
            settings_snapshot,
            ai_panel,
            about: preferences::about::State::default(),
            configs,
            collapsed_connection_folders: BTreeSet::new(),
            session: sessions::Session::default(),
            parked: BTreeMap::new(),
            opening: BTreeMap::new(),
            connection_errors: BTreeMap::new(),
            wanted_connection: None,
            runtime,
            job_hub: crate::studio::jobs::Hub::default(),
            copied_table: None,
            plugin_manager: None,
            open_plugins: Vec::new(),
            agent_plugins,
            plugin_formatters: Arc::new(Mutex::new(Vec::new())),
            plugin_rows: Arc::new(Mutex::new(Vec::new())),
            plugin_rows_cache_key: None,
            plugin_catalog: Vec::new(),
            plugin_refreshing: false,
            plugin_manager_error: None,
            shortcut_draft: BTreeMap::new(),
            shortcut_capture: None,
            vim_mode_enabled: settings.vim_mode_enabled,
            vim_insert_mode: false,
            bracket_decorations: None,
            found_decoration: None,
            dock_area: None,
            sidebar_panel: None,
            structure_request_revision: Arc::new(AtomicU64::new(0)),
            raw_log_panel: None,
            inspector_panel: None,
            dock_layout_state,
            memory,
            restoring_layout: false,
            layout_write: None,
            focus_layout: None,
            dock_layout_revision: Arc::new(AtomicU64::new(0)),
            dock_layout_subscription: None,
            input: None,
            query_tabs: Vec::new(),
            closed_queries: Vec::new(),
            close_warning: None,
            active_tab_index: 0,
            visits: Visits::default(),
            next_tab_number: 0,
            connection_form_open: false,
            remove_connection_id: None,
            form_test: None,
            form_revision: 0,
            odbc_sources: Vec::new(),
            form_connect_on_save: false,
            connection_form_kind: DatabaseKind::Postgres,
            redis_form: None,
            oracle_form: None,
            snowflake_form: None,
            connection_ssl_mode: 0,
            connection_form_read_only: false,
            agent_rules: AgentRules::default(),
            agent_production: false,
            editing_connection_id: None,
            login_request: None,
            prompt_password: false,
            object_cursor: None,
            find_editor: None,
            find_whole_word: false,
            find_regex: false,
            find_case_sensitive: true,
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
            file_dialog: None,
            import_preview: None,
            import_error_log: None,
            import_conflict: import::ConflictStrategy::Abort,
            sql_dump_mode: export::SqlDumpMode::StructureAndData,
            selected_result: 0,
            notice: Arc::new(Mutex::new(tr("未连接").into())),
            status_detail: None,
            status_focus: cx.focus_handle().tab_stop(true),
            state: AppState::default(),
            history_entries: Vec::new(),
            favorite_entries: Vec::new(),
            snippet_entries: Vec::new(),
            saved_queries: Vec::new(),
            requested_saved_queries: None,
            saved_queries_load_revision: Arc::new(AtomicU64::new(0)),
            saved_query_dialog: None,
            requested_history: None,
            history_load_revision: Arc::new(AtomicU64::new(0)),
            links: Default::default(),
            selected_cell: None,
            selection_revision: 0,
            selected_grid_anchor: None,
            grid_drag: None,
            selected_grid_range: None,
            grid_query: false,
            editing_cell: None,
            ddl_flags: [false; 3],
            ddl_section: 0,
            ddl_field_edit: None,
            ddl_index_columns: Vec::new(),
            ddl_index_unique: false,
            import_proposal: None,
            ddl_draft_open: false,
            completed_table_change: None,
            ddl_new_table: false,
            ddl_draft: TableDraft::default(),
            ddl_form: ddl::DdlDesignerForm::new(window, cx),
            staged_row_edits: BTreeMap::new(),
            staged_row_deletions: BTreeMap::new(),
            staged_row_inserts: Vec::new(),
            grid_sql_preview: None,
            grid_conflict: None,
            danger_pending: false,
            pending_sql: None,
            pending_restore_path: None,
            schema: Arc::new(Mutex::new(None)),
            schema_diffs: Arc::new(Mutex::new(None)),
            schema_diff_revision: Arc::new(AtomicU64::new(0)),
            er_diagram: Arc::new(Mutex::new(None)),
            er_diagram_revision: Arc::new(AtomicU64::new(0)),
            diagram_focus: None,
            structure_tab: 0,
            structure_ddl_editor: None,
            palette_open: false,
            studio: None,
            tools: BTreeMap::new(),
            agents: Vec::new(),
            agent_sidebar,
            agent_sidebar_width: None,
            agent_return_focus: None,
            model_drafts: Default::default(),
            param_prompt: None,
            records: None,
            cell_detail: None,
            last_export: None,
            execution_plan: Arc::new(Mutex::new(None)),
            is_importing: false,
            restore_cancel: None,
            sidebar_history_tab: false,
            history_favorites_only: false,
            connection_page: connections::ConnectionPage::General,
            ssh_form: connections::SshForm::new(None, window, cx),
            tunnel_form: connections::TunnelForm::new(None, window, cx),
            form_uri_mode: false,
            preferences_page: 0,
            settings_ui: preferences::SettingsUiState::new(cx),
            preferences_notice: String::new(),
            overlay_feedback: None,
            invalid_field: None,
            live_inputs: Vec::new(),
            palette_index: 0,
            palette_scroll: ScrollHandle::new(),
            palette_scope: overlays::Scope::Commands,
            tool_source: None,
            pending_tool: None,
            grid_conditions_open: false,
            condition_incomplete: false,
            cell_error: None,
            show_messages: false,
            workspace_focus: None,
            overlay_was_open: false,
            overlay_focus: cx.focus_handle(),
            focused_overlay: Default::default(),
            last_overlay: std::cell::Cell::new(None),
            result_panel_height: settings.result_panel_height.min(800) as f32,
            light_theme: settings.light_theme,
            follow_system_theme: settings.follow_system,
            formatter_lowercase_keywords: settings.formatter_lowercase_keywords,
            formatter_indent_width: settings.formatter_indent_width.clamp(1, 8),
            editor_font_size: settings.editor_font_size.clamp(10, 18),
            grid_row_height: match settings.grid_row_height {
                28 | 36 | 44 => settings.grid_row_height,
                _ => DEFAULT_GRID_ROW_HEIGHT,
            },
            editor_font_family,
            perf_scroll_config,
            draft_revision: Arc::new(AtomicU64::new(0)),
            settings_revision: Arc::new(AtomicU64::new(0)),
            grid_request_revision: Arc::new(AtomicU64::new(0)),
            connection_revision: 0,
            catalog_revisions: 0,
            connection_persist_revision: Arc::new(AtomicU64::new(0)),
            sync_monitor_started: false,
            sync_file_stamp: Arc::new(Mutex::new(None)),
            filter_subscription: None,
            restored_drafts,
        };
        #[cfg(target_os = "macos")]
        crate::app_menu::sync_connection(workspace.tool_scope(), cx);
        workspace
    }
}
#[cfg(test)]
mod grid_tests {
    use std::sync::Arc;

    use parking_lot::Mutex;

    use super::{
        GridRowSelection, PluginRowsCacheKey, clear_query_result_sets, format_rows_copy,
        grid_cell_label, invalidate_plugin_rows_cache, matching_sql_brackets, visible_grid_columns,
    };
    use crate::{
        config::connection::DatabaseKind,
        db::{Column, QueryResultSet, value::DbValue},
    };

    #[test]
    fn test_should_pair_the_bracket_beside_the_cursor() {
        let pair = |sql: &str, cursor| {
            matching_sql_brackets(sql, cursor, &DatabaseKind::Sqlite)
                .map(|(left, right)| (left.start, right.start))
        };
        let nested = "select (1 + (2))";
        assert_eq!(pair(nested, 13), Some((12, 14)));
        assert_eq!(pair(nested, 7), Some((7, 15)));
        assert_eq!(pair(nested, 16), Some((7, 15)));
        assert_eq!(pair(nested, 3), None);
        // Brackets in text and comments do not count, nor does one without a partner.
        assert_eq!(pair("(')')", 0), Some((0, 4)));
        assert_eq!(pair("( -- )\n)", 0), Some((0, 7)));
        assert_eq!(pair("(1", 0), None);
    }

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

        assert!(result_sets.lock().is_empty());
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
        assert!(rows.lock().is_empty());
    }
}
