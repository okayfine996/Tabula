//! Store view state next to GPUI's dock tree. Draft text is still written by
//! the existing credential-aware draft store. Results, pins, edits, credentials
//! and the contents of the inspector and search box never enter a layout.
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::*;
use crate::config::settings;

mod layout;
use layout::Named;
use table_query::{TableLayout, VisualCondition};

const MAX_TABS: usize = 1_024;
const MAX_COLUMNS: usize = 4_096;
const MAX_CONDITIONS: usize = 128;
const MAX_FILTER_BYTES: usize = 16 * 1024;
const MAX_NAME_BYTES: usize = 1024;
const MAX_SCROLL: f32 = 100_000_000.;

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Memory {
    active: String,
    tabs: BTreeMap<String, SavedTab>,
    history: bool,
    output: Output,
    layouts: BTreeMap<String, Named>,
}

#[derive(Serialize)]
struct Snapshot {
    #[serde(flatten)]
    dock: DockAreaState,
    tabula: Memory,
}

// Read the two parts independently. Flattening through Serde's intermediate
// value loses the JSON number deserializer needed by fractional dock sizes
// with arbitrary_precision. Old layouts have no Tabula view state.
#[derive(Deserialize)]
struct Views {
    #[serde(default)]
    tabula: Memory,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SavedTab {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    caret: Option<Caret>,
    layout: TableLayout,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    table: Option<Filter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    structure: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    script_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    saved_query_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    saved_query_name: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Caret {
    start: usize,
    end: usize,
    reversed: bool,
    x: f32,
    y: f32,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Filter {
    page_size: u32,
    text: String,
    conditions: Vec<VisualCondition>,
}

impl Caret {
    fn capture(editor: &EditorState) -> Self {
        let range = editor.selected_range();
        let offset = editor.scroll_offset();
        Self {
            start: range.start,
            end: range.end,
            reversed: editor.is_selection_reversed(),
            x: offset.x.into(),
            y: offset.y.into(),
        }
    }

    fn restore(self, editor: &mut EditorState, cx: &mut Context<EditorState>) {
        if self.start > self.end
            || self.end > editor.text().len()
            || !(-MAX_SCROLL..=0.).contains(&self.x)
            || !(-MAX_SCROLL..=0.).contains(&self.y)
        {
            return;
        }
        // GPUI snaps to valid character boundaries if a draft changed between writes.
        editor.set_selected_range_with_direction(self.start..self.end, self.reversed, cx);
        editor.set_scroll_offset(point(px(self.x), px(self.y)), cx);
    }
}

fn name_ok(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_NAME_BYTES && !name.contains('\0')
}

fn valid_filter(text: &str) -> bool {
    text.len() <= MAX_FILTER_BYTES
        && !text.contains('\0')
        && !crate::engine::redis::driver::draft_has_credentials(text)
}

impl SavedTab {
    fn valid(&self) -> bool {
        let layout = &self.layout;
        layout.widths.len() <= MAX_COLUMNS
            && layout.hidden.len() <= MAX_COLUMNS
            && layout.frozen.len() <= MAX_COLUMNS
            && layout.order_by.len() <= MAX_COLUMNS
            && layout
                .hidden
                .iter()
                .chain(&layout.frozen)
                .chain(layout.widths.keys())
                .chain(layout.order_by.iter().map(|(col, _)| col))
                .all(|name| name_ok(name))
            && layout.widths.values().all(|w| (60.0..=1000.0).contains(w))
            && self.structure.is_none_or(|n| n <= 5)
            && self.script_path.as_deref().is_none_or(name_ok)
            && self.saved_query_name.as_deref().is_none_or(name_ok)
            && self.table.as_ref().is_none_or(|f| {
                matches!(f.page_size, 50 | 100 | 200 | 500 | 1000)
                    && valid_filter(&f.text)
                    && f.conditions.len() <= MAX_CONDITIONS
                    && f.conditions.iter().all(|c| valid_filter(&c.expr))
            })
    }

    fn capture(ws: &Workspace, tab: &QueryTab, active: bool, cx: &App) -> Self {
        let view = &tab.presentation;
        let mut layout = if active {
            TableLayout {
                hidden: ws.hidden_columns.clone(),
                frozen: ws.frozen_columns.clone(),
                widths: ws.column_widths.clone(),
                ..TableLayout::default()
            }
        } else {
            TableLayout {
                hidden: view.hidden.clone(),
                frozen: view.frozen.clone(),
                widths: view.widths.clone(),
                ..TableLayout::default()
            }
        };
        let table = tab.grid_context.as_ref().map(|grid| {
            if active
                && ws
                    .session
                    .active
                    .as_ref()
                    .is_some_and(|a| grid.source.matches(&a.config))
                && ws.selected_table.lock().as_deref() == Some(&grid.table)
            {
                layout.order_by.clone_from(&ws.order_by);
                Filter {
                    page_size: ws.page_size,
                    text: ws.fields.filter.read(cx).value().to_string(),
                    conditions: ws.visual_conditions.clone(),
                }
            } else {
                let stored = &grid.session;
                layout = TableLayout {
                    order_by: stored.order_by.clone(),
                    hidden: stored.hidden_columns.clone(),
                    frozen: stored.frozen_columns.clone(),
                    widths: stored.column_widths.clone(),
                };
                Filter {
                    page_size: stored.page_size,
                    text: stored.filter.clone(),
                    conditions: stored.visual_conditions.clone(),
                }
            }
        });
        let structure = tab.structure_context.as_ref().map(|t| {
            if active
                && ws
                    .session
                    .active
                    .as_ref()
                    .is_some_and(|a| t.source.matches(&a.config))
            {
                ws.structure_tab
            } else {
                t.structure_tab
            }
        });
        let script_path = tab
            .is_sql()
            .then(|| {
                tab.panel
                    .read(cx)
                    .script_path
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
            })
            .flatten();
        let (saved_query_id, saved_query_name) = if tab.is_sql() {
            match tab.panel.read(cx).saved_query.as_ref() {
                Some((id, name)) => (Some(*id), Some(name.clone())),
                None => (None, None),
            }
        } else {
            (None, None)
        };
        Self {
            caret: tab.is_sql().then(|| Caret::capture(tab.state.read(cx))),
            layout,
            table,
            structure,
            script_path,
            saved_query_id,
            saved_query_name,
        }
    }

    fn apply(self, tab: &mut QueryTab, cx: &mut App) {
        if let Some(grid) = tab.grid_context.as_mut() {
            let Some(filters) = self.table else { return };
            grid.session = GridTabSession {
                awaiting_refresh: true,
                page_size: filters.page_size,
                order_by: self.layout.order_by,
                hidden_columns: self.layout.hidden.clone(),
                frozen_columns: self.layout.frozen.clone(),
                column_widths: self.layout.widths.clone(),
                filter: filters.text,
                visual_conditions: filters.conditions,
                ..GridTabSession::default()
            };
        } else if let Some(object) = tab.structure_context.as_mut() {
            if let Some(index) = self.structure {
                object.structure_tab = index;
            }
        } else if tab.is_sql() {
            if let Some(caret) = self.caret {
                tab.state.update(cx, |e, cx| caret.restore(e, cx));
            }
            if let Some(path) = self.script_path {
                tab.panel.update(cx, |p, _| {
                    p.script_path = Some(std::path::PathBuf::from(path));
                });
            }
            if let (Some(id), Some(name)) = (self.saved_query_id, self.saved_query_name) {
                tab.panel.update(cx, |p, _| {
                    p.saved_query = Some((id, name));
                });
            }
        }
        tab.presentation.hidden = self.layout.hidden;
        tab.presentation.widths = self.layout.widths;
        tab.presentation.frozen = self.layout.frozen;
    }
}

impl Memory {
    pub(super) fn load() -> (Option<DockAreaState>, Self) {
        let Some(text) = settings::load_dock_layout() else {
            return (None, Self::default());
        };
        Self::decode(&text)
    }

    fn decode(text: &str) -> (Option<DockAreaState>, Self) {
        let Ok(dock) = serde_json::from_str::<DockAreaState>(text) else {
            return (None, Self::default());
        };
        let Ok(Views { mut tabula }) = serde_json::from_str::<Views>(text) else {
            return (Some(dock), Self::default());
        };
        if tabula.tabs.len() > MAX_TABS || !name_ok(&tabula.active) {
            tabula.tabs.clear();
            tabula.active.clear();
        }
        tabula.tabs.retain(|title, t| name_ok(title) && t.valid());
        tabula.validate_layouts();
        (Some(dock), tabula)
    }

    pub(super) fn output(&self) -> Output {
        self.output
    }
}

impl Workspace {
    pub(super) fn restore_views(&mut self, cx: &mut Context<Self>) {
        self.sidebar_history_tab = self.memory.history;
        let mut saved = std::mem::take(&mut self.memory.tabs);
        for tab in &mut self.query_tabs {
            if let Some(view) = saved.remove(&tab.title) {
                view.apply(tab, cx);
            }
            // Also protect tables restored from older versions without view state.
            if let Some(grid) = tab.grid_context.as_mut() {
                grid.session.awaiting_refresh = true;
            }
        }
        let index = self
            .query_tabs
            .iter()
            .position(|t| t.title == self.memory.active)
            .unwrap_or_default();
        self.activate_query_tab(index);
        if let Some(tab) = self.query_tabs.get(index) {
            self.hidden_columns.clone_from(&tab.presentation.hidden);
            self.frozen_columns.clone_from(&tab.presentation.frozen);
            self.column_widths.clone_from(&tab.presentation.widths);
        }
    }

    pub(super) fn encode_layout(&self, area: &DockArea, cx: &App) -> anyhow::Result<String> {
        let active = self
            .query_tabs
            .get(self.active_tab_index)
            .map(|t| t.title.clone())
            .unwrap_or_default();
        let tabs = self
            .query_tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| !t.is_welcome)
            .take(MAX_TABS)
            .filter_map(|(i, t)| {
                let view = SavedTab::capture(self, t, i == self.active_tab_index, cx);
                view.valid().then(|| (t.title.clone(), view))
            })
            .collect();
        let snapshot = Snapshot {
            dock: self.persisted_layout(area.dump(cx)),
            tabula: Memory {
                active,
                tabs,
                history: self.sidebar_history_tab,
                output: self
                    .raw_log_panel
                    .as_ref()
                    .map(|p| p.read(cx).buffers.mode)
                    .unwrap_or_default(),
                layouts: self.memory.layouts.clone(),
            },
        };
        serde_json::to_string(&snapshot).context("encoding workspace layout")
    }

    pub(super) fn schedule_layout_save(&mut self, cx: &mut Context<Self>) {
        if self.perf_scroll_config.is_some() || self.dock_area.is_none() {
            return;
        }
        let revision = self
            .dock_layout_revision
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let latest = self.dock_layout_revision.clone();
        let runtime = self.runtime.clone();
        // Coalesce resize events before walking the dock and all editors.
        self.layout_write = Some(cx.spawn(async move |owner, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(350))
                .await;
            if latest.load(Ordering::Relaxed) != revision {
                return;
            }
            let snapshot = owner.read_with(cx, |s, cx| {
                let dock = s.dock_area.as_ref()?;
                Some(s.encode_layout(dock.read(cx), cx))
            });
            let Ok(Some(snapshot)) = snapshot else { return };
            let result = runtime
                .run_blocking(move || {
                    settings::save_dock_layout_if_current(&snapshot?, revision, &latest)
                })
                .await;
            if let Err(error) = result {
                let _ = owner.update(cx, |s, cx| {
                    *s.notice.lock() = tf!(
                        "保存布局失败 · {error}",
                        "Could not save the layout · {error}"
                    );
                    cx.notify();
                });
            }
        }));
    }
}
