//! A single-record editor over the current result or table page. Values are
//! validated together and transferred to the grid as one undoable draft.
use data::{Changes, Page};

use super::*;
use crate::{
    i18n::{tf, tr},
    studio::Source,
};
mod data;
mod find;
mod lookup;
mod view;

pub(super) struct Records {
    owner: WeakEntity<Workspace>,
    runtime: Arc<AppRuntime>,
    source: Option<Source>,
    editor: EntityId,
    page: Arc<Page>,
    row: usize,
    col: usize,
    fields: BTreeMap<usize, Entity<InputState>>,
    changes: Changes,
    error: Option<String>,
    status: Option<String>,
    busy: bool,
    discard: bool,
    find: find::Find,
    lookup: Option<lookup::Lookup>,
    focus: FocusHandle,
}
impl Workspace {
    pub(super) fn show_records(&mut self, search: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.has_overlay()
            || self.session.is_running
            || self.is_importing
            || self.session.export_cancel.is_some()
            || self.editing_cell.is_some()
        {
            *self.notice.lock() = tr("请先完成当前操作").into();
            cx.notify();
            return;
        }
        let Some(editor) = self.input.as_ref().map(|e| e.entity_id()) else {
            return;
        };
        let Some(set) = self.results.lock().get(self.selected_result).cloned() else {
            return;
        };
        let order = results::column_order(&set.columns, &self.hidden_columns, &self.frozen_columns);
        if order.is_empty() || set.rows.is_empty() && self.staged_row_inserts.is_empty() {
            *self.notice.lock() = tr("当前没有可查看的记录").into();
            cx.notify();
            return;
        }
        let names = Arc::new(set.columns.iter().map(|c| c.name.clone()).collect());
        let source = self.session.active.as_ref().map(|a| Source {
            driver: a.driver.clone(),
            kind: a.config.kind.clone(),
            namespace: a.config.catalog_namespace().to_owned(),
        });
        let schema = self
            .grid_query
            .then(|| self.schema.lock().clone())
            .flatten();
        let writable = self.grid_query && schema.is_some() && !self.grid_is_read_only();
        let page = Arc::new(Page {
            set,
            schema,
            names,
            order: Arc::new(order),
            offset: if self.grid_query {
                self.page_offset as usize
            } else {
                0
            },
            drafts: self.grid_snapshot(),
            writable,
            kind: source.as_ref().map(|a| a.kind.clone()).unwrap_or_default(),
        });
        let row = self
            .selected_cell
            .as_ref()
            .and_then(|pick| pick.row.checked_sub(page.offset))
            .filter(|r| *r < page.len())
            .unwrap_or(0);
        let col = self
            .selected_cell
            .as_ref()
            .map(|p| p.col)
            .filter(|c| page.order.contains(c))
            .unwrap_or(page.order[0]);
        let owner = cx.weak_entity();
        let runtime = self.runtime.clone();
        self.records = Some(cx.new(|cx| {
            let focus = cx.focus_handle();
            w.focus(&focus, cx);
            let mut panel = Records {
                owner,
                runtime,
                source,
                editor,
                page,
                row,
                col,
                fields: BTreeMap::new(),
                changes: Changes::new(),
                error: None,
                status: None,
                busy: false,
                discard: false,
                find: find::Find::new(search, w, cx),
                lookup: None,
                focus,
            };
            panel.load_fields(w, cx);
            if search {
                panel.find.focus(w, cx)
            }
            panel
        }));
        cx.notify();
    }
}
impl Records {
    pub(super) fn dirty(&self) -> bool {
        !self.changes.is_empty()
    }
    pub(super) fn may_close(&mut self, cx: &mut Context<Self>) -> bool {
        if self.lookup.take().is_some() {
            self.busy = false;
            cx.notify();
            return false;
        }
        if self.dirty() {
            self.discard = true;
            cx.notify();
            return false;
        }
        true
    }
    fn close(&mut self, cx: &mut Context<Self>) {
        if self.may_close(cx) {
            self.dismiss(cx)
        }
    }
    fn dismiss(&self, cx: &mut Context<Self>) {
        let _ = self.owner.update(cx, |s, cx| {
            s.records = None;
            cx.notify()
        });
    }
    fn load_fields(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.fields.clear();
        let row = self.row;
        for &col in self.page.order.iter() {
            if !self.page.writable(row, col) {
                continue;
            }
            let value = &self.page.values(row)[col];
            if matches!(value, DbValue::Bytes(_))
                || matches!(value, DbValue::Text(s) | DbValue::Json(s) | DbValue::DateTime(s) if s.len() > 65_536)
            {
                continue;
            }
            let original = self.page.text(row, col);
            let text = self
                .changes
                .get(&(row, col))
                .cloned()
                .unwrap_or_else(|| original.clone());
            let input = cx.new(|cx| InputState::new(w, cx).default_value(text));
            cx.subscribe(&input, move |s, input, e: &InputEvent, cx| {
                if !matches!(e, InputEvent::Change)
                    || s.row != row
                    || s.fields.get(&col) != Some(&input)
                {
                    return;
                }
                let value = input.read(cx).value().to_string();
                if value == original {
                    s.changes.remove(&(row, col));
                } else {
                    s.changes.insert((row, col), value);
                }
                s.error = None;
                s.status = None;
                s.discard = false;
                s.col = col;
                s.find.hits = None;
                cx.notify()
            })
            .detach();
            self.fields.insert(col, input);
        }
    }
    fn move_to(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy || index >= self.page.len() {
            return;
        }
        self.row = index;
        self.error = None;
        self.status = None;
        self.discard = false;
        self.load_fields(w, cx);
        w.focus(&self.focus, cx);
        cx.notify()
    }

    fn insert_new_row(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy || !self.page.writable {
            return;
        }
        let owner = self.owner.clone();
        let ok = owner.update(cx, |ws, cx| {
            ws.duplicate_grid_row(w, cx);
            ws.grid_snapshot()
        });
        if let Ok(drafts) = ok {
            let mut next_page = (*self.page).clone_meta(drafts);
            let target = next_page.len().saturating_sub(1);
            next_page.order = self.page.order.clone();
            self.page = Arc::new(next_page);
            self.move_to(target, w, cx);
            self.status = Some(tr("已新增空白记录草稿").into());
        }
        cx.notify();
    }

    fn delete_current_row(&mut self, cx: &mut Context<Self>) {
        if self.busy || !self.page.writable {
            return;
        }
        let target_global = self.page.offset + self.row;
        let owner = self.owner.clone();
        let res = owner.update(cx, |ws, cx| {
            if let Some(pick) = &mut ws.selected_cell {
                pick.row = target_global;
            }
            ws.stage_grid_row_delete(cx);
            ws.grid_snapshot()
        });
        if let Ok(drafts) = res {
            self.page = Arc::new(self.page.clone_meta(drafts));
            self.status = Some(tr("已切换当前记录的删除标记").into());
        }
        cx.notify();
    }

    fn accept(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.discard {
            return;
        }
        let next = if self.dirty() {
            match self.page.stage(&self.changes) {
                Ok(drafts) => Some(drafts),
                Err(e) => {
                    self.error = Some(error_text(&e));
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };
        let local = self.row;
        let row = local + self.page.offset;
        let col = self.col;
        let published = self
            .owner
            .update(cx, |s, cx| {
                if s.input
                    .as_ref()
                    .is_none_or(|i| i.entity_id() != self.editor)
                    || s.results
                        .lock()
                        .get(s.selected_result)
                        .is_none_or(|r| !Arc::ptr_eq(&r.rows, &self.page.set.rows))
                    || s.session.is_running
                    || s.is_importing
                    || s.session.export_cancel.is_some()
                    || next.is_some() && (!s.grid_query || s.grid_is_read_only())
                {
                    return false;
                }
                if let Some(drafts) = next {
                    let prior = s.grid_snapshot();
                    s.query_tabs[s.active_tab_index].edit_history.record(prior);
                    s.staged_row_edits = drafts.edits;
                    s.staged_row_inserts = drafts.inserts;
                    s.staged_row_deletions = drafts.deletions;
                    s.grid_sql_preview = None;
                    *s.notice.lock() = tf!(
                        "已暂存 {} 个字段 · 尚未提交",
                        "Fields staged: {} · not committed yet",
                        self.changes.len()
                    );
                }
                let values = if let Some(i) = local.checked_sub(self.page.set.rows.len()) {
                    GridRowSelection::Owned(s.staged_row_inserts[i].values.clone())
                } else if let Some(edit) = s.staged_row_edits.get(&row) {
                    GridRowSelection::Owned(edit.updated.clone())
                } else {
                    GridRowSelection::Query {
                        rows: self.page.set.rows.clone(),
                        index: local,
                    }
                };
                s.records = None;
                s.pick_cell(
                    &GridPick {
                        row,
                        col,
                        values,
                        columns: self.page.names.clone(),
                        order: self.page.order.clone(),
                    },
                    false,
                    cx,
                );
                s.grid_vertical_scroll
                    .scroll_to_item(local, ScrollStrategy::Nearest);
                s.reveal_grid_column(&self.page.set, &self.page.order, col);
                s.focus_grid(w, cx);
                s.overlay_was_open = false;
                cx.notify();
                true
            })
            .unwrap_or_default();
        if !published {
            self.error = Some(tr("当前数据源已更改，请重新打开表单").into());
            cx.notify();
        }
    }
}
fn input(hint: &'static str, w: &mut Window, cx: &mut Context<Records>) -> Entity<InputState> {
    cx.new(|cx| InputState::new(w, cx).placeholder(hint))
}
fn note(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.))
        .text_color(muted())
        .child(text.into())
}
fn bar() -> Div {
    row()
        .w_full()
        .h(px(49.))
        .px_4()
        .gap_2()
        .border_b_1()
        .border_color(line())
        .flex_shrink_0()
}
