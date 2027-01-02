//! Workspace navigation and panel layouts. Visits identify live editors, never SQL text,
//! credentials or a connection to reopen.
use std::{cmp::Reverse, ops::Range};

use gpui_kit::{base::Placement, component::input::Position};

use super::*;
use crate::i18n::tr;

const VISIT_LIMIT: usize = 100;

/// Observe just the editor. Moving the caret should not redraw the object
/// tree, result sets or the other side of a split.
pub(super) struct CursorStatus {
    owner: WeakEntity<Workspace>,
    editor: WeakEntity<EditorState>,
    position: Position,
}

impl CursorStatus {
    pub(super) fn new(
        owner: WeakEntity<Workspace>,
        editor: &Entity<EditorState>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(editor, |s, editor, cx| {
            let position = editor.read(cx).cursor_position();
            if position != s.position {
                s.position = position;
                let _ = s.owner.update(cx, |workspace, cx| {
                    if workspace.input.as_ref() == Some(&editor)
                        && let Some(tab) = workspace.query_tabs.get_mut(workspace.active_tab_index)
                    {
                        tab.presentation.inspect_sql = true;
                        if let Some(panel) = &workspace.inspector_panel {
                            panel.update(cx, |_, cx| cx.notify());
                        }
                    }
                });
                cx.notify();
            }
        })
        .detach();
        Self {
            owner,
            editor: editor.downgrade(),
            position: editor.read(cx).cursor_position(),
        }
    }
}

impl Render for CursorStatus {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let line = self.position.line.saturating_add(1);
        let col = self.position.character.saturating_add(1);
        let owner = self.owner.clone();
        let id = self.editor.entity_id();
        Button::new("editor-position")
            .ghost()
            .small()
            .h(rems(1.5))
            .px_1p5()
            .text_xs()
            .label(format!("{line}:{col}"))
            .accessibility_label(tf!(
                "第 {line} 行，第 {col} 列，跳转到行",
                "Line {line}, column {col}, go to line"
            ))
            .tooltip(tr("跳转到行"))
            .on_click(move |_, w, cx| {
                let _ = owner.update(cx, |s, cx| {
                    if s.input.as_ref().is_some_and(|e| e.entity_id() == id) && !s.has_overlay() {
                        s.open_palette(false, w, cx);
                        s.fields
                            .palette
                            .update(cx, |state, cx| state.set_value(":", w, cx));
                    }
                });
            })
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Direction {
    Back,
    Forward,
}

#[derive(Clone, Debug)]
struct Location {
    selection: Range<usize>,
    reversed: bool,
    scroll: Point<Pixels>,
}

#[derive(Debug)]
struct Visit {
    editor: EntityId,
    location: Option<Location>,
}

#[derive(Default, Debug)]
pub(super) struct Visits {
    documents: Vec<Visit>,
    cursor: usize,
    // Activation recency survives branching the Back/Forward history.
    recent: Vec<EntityId>,
}

impl Visits {
    pub(super) fn record(&mut self, id: EntityId) {
        self.touch(id);
        if self
            .documents
            .get(self.cursor)
            .is_some_and(|v| v.editor == id)
        {
            return;
        }
        self.push(id);
    }

    fn touch(&mut self, id: EntityId) {
        self.recent.retain(|old| *old != id);
        self.recent.push(id);
    }

    pub(super) fn forget(&mut self, id: EntityId) {
        self.recent.retain(|old| *old != id);
    }

    fn push(&mut self, editor: EntityId) {
        self.documents.truncate(self.cursor.saturating_add(1));
        if self.documents.len() == VISIT_LIMIT {
            self.documents.remove(0);
        }
        self.cursor = self.documents.len();
        self.documents.push(Visit {
            editor,
            location: None,
        });
    }
}

impl Workspace {
    pub(super) fn recent_documents(&self) -> Vec<&QueryTab> {
        let mut tabs = self
            .query_tabs
            .iter()
            .filter(|t| !t.is_welcome)
            .collect::<Vec<_>>();
        let recency = self
            .visits
            .recent
            .iter()
            .enumerate()
            .map(|(i, id)| (*id, i))
            .collect::<HashMap<_, _>>();
        tabs.sort_by_key(|t| Reverse(recency.get(&t.state.entity_id()).copied()));
        tabs
    }

    pub(super) fn remember_location(&mut self, cx: &App) {
        let Some(tab) = self
            .query_tabs
            .get(self.active_tab_index)
            .filter(|t| t.is_sql())
        else {
            return;
        };
        let Some(visit) = self
            .visits
            .documents
            .get_mut(self.visits.cursor)
            .filter(|v| v.editor == tab.state.entity_id())
        else {
            return;
        };
        let editor = tab.state.read(cx);
        visit.location = Some(Location {
            selection: editor.selected_range(),
            reversed: editor.is_selection_reversed(),
            scroll: editor.scroll_offset(),
        });
    }

    /// Bracket an explicit jump in the same SQL document with two visits.
    pub(super) fn begin_jump(&mut self, cx: &App) {
        self.remember_location(cx);
        if let Some(editor) = &self.input {
            self.visits.push(editor.entity_id());
        }
    }
}

/// The sidebar hosts two mutually exclusive views. Any launcher can ask for a
/// specific view without needing to know which dock currently holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Panel {
    Objects,
    History,
    Inspector,
    Log,
}

impl Panel {
    pub(super) const LEFT: [Self; 2] = [Self::Objects, Self::History];
    pub(super) const RIGHT: [Self; 2] = [Self::Log, Self::Inspector];

    pub(super) fn control(self) -> (&'static str, I, &'static str, &'static str) {
        match self {
            Self::Objects => ("left-dock", I::Database, tr("数据库"), "toggle_sidebar"),
            Self::History => (
                "history-dock",
                I::ClockArrowLeft,
                tr("查询历史"),
                "toggle_history",
            ),
            Self::Log => ("bottom-dock", I::PanelBottom, tr("查询日志"), "toggle_log"),
            Self::Inspector => (
                "right-dock",
                I::PanelRight,
                tr("检查器"),
                "toggle_inspector",
            ),
        }
    }

    pub(super) fn command(self) -> (&'static str, &'static str) {
        match self {
            Self::Objects => (tr("切换数据库侧栏"), "database objects sidebar"),
            Self::History => (tr("切换查询历史"), "query history favorites"),
            Self::Log => (tr("切换查询日志"), "query log"),
            Self::Inspector => (tr("切换单元格检查器"), "inspector result columns"),
        }
    }

    fn dock(self) -> DockPlacement {
        match self {
            Self::Objects | Self::History => DockPlacement::Left,
            Self::Log => DockPlacement::Bottom,
            Self::Inspector => DockPlacement::Right,
        }
    }

    pub(super) fn visible(self, ws: &Workspace, cx: &App) -> bool {
        ws.is_open(self.dock(), cx)
            && match self {
                Self::Objects => !ws.sidebar_history_tab,
                Self::History => ws.sidebar_history_tab,
                Self::Log => ws
                    .raw_log_panel
                    .as_ref()
                    .is_some_and(|p| p.read(cx).buffers.mode == Output::Log),
                Self::Inspector => true,
            }
    }
}

/// Presets only change visibility. The dock owns sizes, splits and the selected documents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Layout {
    Query,
    Data,
    Diagnostics,
}

impl Layout {
    pub(super) const ALL: [Self; 3] = [Self::Query, Self::Data, Self::Diagnostics];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Query => tr("查询布局"),
            Self::Data => tr("数据浏览布局"),
            Self::Diagnostics => tr("查询日志布局"),
        }
    }

    pub(super) fn icon(self) -> I {
        match self {
            Self::Query => I::PanelLeft,
            Self::Data => I::PanelRight,
            Self::Diagnostics => I::PanelBottom,
        }
    }

    fn panels(self) -> [(DockPlacement, bool); 3] {
        [
            (DockPlacement::Left, true),
            (DockPlacement::Right, self == Self::Data),
            (DockPlacement::Bottom, self == Self::Diagnostics),
        ]
    }
}

impl Workspace {
    pub(super) fn destination(&self, direction: Direction) -> Option<(usize, usize)> {
        let visits = &self.visits;
        let locate = |slot: usize| {
            let visit = visits.documents.get(slot)?;
            let index = self.tab_index(visit.editor)?;
            (index != self.active_tab_index || visit.location.is_some()).then_some((slot, index))
        };
        match direction {
            Direction::Back => (0..visits.cursor).rev().find_map(locate),
            Direction::Forward => (visits.cursor + 1..visits.documents.len()).find_map(locate),
        }
    }

    pub(super) fn navigate(
        &mut self,
        direction: Direction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((slot, index)) = self.destination(direction) else {
            return;
        };
        // Set the cursor first so activation won't record the same visit a second time.
        self.remember_location(cx);
        let previous = self.visits.cursor;
        self.visits.cursor = slot;
        self.select_tab(index, w, cx);
        if self.active_tab_index != index {
            self.visits.cursor = previous;
            return;
        }
        if let Some(location) = self
            .visits
            .documents
            .get(slot)
            .and_then(|v| v.location.as_ref())
            && let Some(editor) = &self.input
        {
            editor.update(cx, |state, cx| {
                state.set_selected_range_with_direction(
                    location.selection.clone(),
                    location.reversed,
                    cx,
                );
                state.set_scroll_offset(location.scroll, cx);
            });
        }
    }

    pub(super) fn navigation_buttons(&self, cx: &Context<Self>) -> Div {
        row().flex_shrink_0().children(
            [
                (
                    "workspace-back",
                    Direction::Back,
                    I::ArrowLeft,
                    tr("后退"),
                    "go_back",
                ),
                (
                    "workspace-forward",
                    Direction::Forward,
                    I::ArrowRight,
                    tr("前进"),
                    "go_forward",
                ),
            ]
            .into_iter()
            .map(|(id, direction, icon, name, key)| {
                let hint = self.shortcut_hint(key, cx);
                icon_btn(id, icon, name)
                    .size(rems(1.625))
                    .tooltip(format!("{name}  {hint}"))
                    .disabled(self.destination(direction).is_none())
                    .on_click(cx.listener(move |s, _, w, cx| s.navigate(direction, w, cx)))
            }),
        )
    }

    pub(super) fn use_layout(&mut self, layout: Layout, w: &mut Window, cx: &mut Context<Self>) {
        let Some(area) = self.dock_area.clone() else {
            return;
        };
        self.focus_layout = None;
        self.sidebar_history_tab = false;
        if layout == Layout::Diagnostics
            && let Some(panel) = &self.raw_log_panel
        {
            panel.update(cx, |panel, cx| panel.set_output(Output::Log, cx));
        }
        area.update(cx, |dock, cx| {
            if dock.is_zoomed() {
                dock.set_zoomed_out(w, cx);
            }
            for (position, show) in layout.panels() {
                if dock.is_dock_open(position) != show {
                    dock.toggle_dock(position, w, cx);
                }
            }
        });
        cx.notify();
    }

    pub(super) fn layout_menu(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let focus = self.focus_layout.is_some();
        let owner = cx.entity();
        let layouts = self.memory.names().cloned().collect::<Vec<_>>();
        let current = Layout::ALL.into_iter().find(|layout| {
            !focus
                && !self.sidebar_history_tab
                && (*layout != Layout::Diagnostics || Panel::Log.visible(self, cx))
                && layout
                    .panels()
                    .into_iter()
                    .all(|(position, show)| self.is_open(position, cx) == show)
        });
        let hint = self.shortcut_hint("focus_mode", cx);
        let label = if focus {
            tr("退出专注模式")
        } else {
            tr("进入专注模式")
        };
        icon_btn("workspace-layout", I::PanelsTopLeft, tr("工作区布局"))
            .size(rems(1.5))
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, w, _| {
                let mut menu = menu
                    .min_w(rems(13.).to_pixels(w.rem_size()))
                    .label(tr("工作区布局"));
                for layout in Layout::ALL {
                    menu = menu.item(
                        option_item(&owner, layout.label(), move |s, w, cx| {
                            s.use_layout(layout, w, cx)
                        })
                        .checked(current == Some(layout)),
                    );
                }
                if !layouts.is_empty() {
                    menu = menu.separator();
                    for name in &layouts {
                        let saved = name.clone();
                        menu = menu.item(item(
                            &owner,
                            name.clone(),
                            I::PanelsTopLeft,
                            move |s, w, cx| s.apply_named_layout(&saved, w, cx),
                        ));
                    }
                }
                menu = menu.separator().item(item(
                    &owner,
                    tf!("保存布局…", "Save layout…"),
                    I::Save,
                    |s, w, cx| s.layout_prompt(false, w, cx),
                ));
                if !layouts.is_empty() {
                    menu = menu.item(item(
                        &owner,
                        tf!("删除布局…", "Delete layout…"),
                        I::Trash,
                        |s, w, cx| s.layout_prompt(true, w, cx),
                    ));
                }
                menu.max_h(rems(28.).to_pixels(w.rem_size()))
                    .scrollable(true)
                    .separator()
                    .item(item(
                        &owner,
                        tr("向右新建查询"),
                        I::Columns2,
                        |s, w, cx| s.split_query(Placement::Right, w, cx),
                    ))
                    .item(item(
                        &owner,
                        tr("向下新建查询"),
                        I::Rows2,
                        |s, w, cx| s.split_query(Placement::Bottom, w, cx),
                    ))
                    .separator()
                    .item(item(
                        &owner,
                        format!("{label}  {hint}"),
                        if focus { I::Minimize2 } else { I::Maximize2 },
                        |s, w, cx| s.toggle_focus(w, cx),
                    ))
            })
    }

    pub(super) fn toggle_view(&mut self, panel: Panel, w: &mut Window, cx: &mut Context<Self>) {
        if panel == Panel::Log && !panel.visible(self, cx) {
            self.show_output(Output::Log, w, cx);
            return;
        }
        let dock = panel.dock();
        let toggle = !self.is_open(dock, cx) || panel.visible(self, cx);
        if dock == DockPlacement::Left {
            self.sidebar_history_tab = panel == Panel::History;
        }
        if toggle {
            self.toggle_panel(dock, w, cx);
        } else {
            cx.notify();
        }
    }

    pub(super) fn split_query(
        &mut self,
        placement: Placement,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // An empty workbench has no document to split. Keep one fresh editor
        // in each pane when the command was invoked from the welcome page.
        if self
            .query_tabs
            .get(self.active_tab_index)
            .is_some_and(|t| t.is_welcome)
        {
            self.new_query_tab(w, cx);
            if !self
                .query_tabs
                .get(self.active_tab_index)
                .is_some_and(QueryTab::is_sql)
            {
                return;
            }
        }
        self.new_query_in(Some(placement), w, cx);
    }
}

impl SqlEditorDockPanel {
    pub(super) fn pane_buttons(&self, window: &Window, cx: &Context<Self>) -> Option<Vec<Button>> {
        let workspace = self.workspace.upgrade()?;
        let compact = self.compact_strip_width(window, cx).is_some();
        let state = workspace.read(cx);
        let new_key = state.shortcut_hint("new_query", cx);
        let split_key = state.shortcut_hint("split_query", cx);
        let editor = self.editor.entity_id();
        let button = |id: &'static str, icon, label: &'static str, hint: String, side| {
            let owner = self.workspace.clone();
            icon_btn(id, icon, label)
                .when(compact, |b| b.size(rems(1.25)))
                .tooltip(format!("{label}  {hint}"))
                .on_click(move |_, w, cx| {
                    let _ = owner.update(cx, |s, cx| {
                        if let Some(index) = s.tab_index(editor) {
                            s.activate_dock_tab(index, w, cx);
                            if s.active_tab_index == index {
                                s.new_query_in(side, w, cx);
                            }
                        }
                    });
                })
        };
        let mut buttons = vec![button(
            "workspace-new-query",
            I::Plus,
            tr("新建查询"),
            new_key,
            None,
        )];
        // In a short tab strip the document menu needs this slot. Split remains
        // available in the layout menu and through its keyboard shortcut.
        if self.title != "Welcome" && (!compact || self.group_tab_count == 1) {
            buttons.push(button(
                "split-query",
                I::Columns2,
                tr("向右新建查询"),
                split_key,
                Some(Placement::Right),
            ));
        }
        Some(buttons)
    }
}
