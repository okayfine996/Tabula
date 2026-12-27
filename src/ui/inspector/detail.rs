//! An expanded single-cell view. A successful edit creates exactly one grid
//! draft. Navigation, closing and stale-selection checks never submit SQL.
use std::{fmt, ops::Range, sync::Arc};

use anyhow::{Result, ensure};

use super::{
    content::{Content, unhex},
    files::{Format, MAX_SIZE},
    picture::{self, Picture},
    *,
};
use crate::{
    db::schema::TableColumn,
    i18n::{count_text, tf, tr},
};

mod view;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Value,
    Picture,
    Edit,
}

struct Target {
    field: TableColumn,
    format: Format,
    kind: DatabaseKind,
}

pub(in crate::ui) struct CellDetail {
    owner: WeakEntity<Workspace>,
    revision: u64,
    pick: GridPick,
    target: Option<Target>,
    label: String,
    implicit: bool,
    binary: bool,
    mode: Mode,
    page: usize,
    /// How many rows the text of the page takes in the compact dialog.
    rows: usize,
    image: Option<Picture>,
    loading: bool,
    zoom: Option<f32>,
    pan: ScrollHandle,
    page_number: Entity<InputState>,
    query: Entity<InputState>,
    input: Entity<TextareaState>,
    hit: Option<Range<usize>>,
    needle: Vec<u8>,
    discard: bool,
    error: Option<String>,
}

impl fmt::Debug for CellDetail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CellDetail")
            .field("page", &self.page)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

impl Workspace {
    pub(in crate::ui) fn show_cell_detail(
        &mut self,
        index: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_overlay()
            || self.editing_cell.is_some()
            || self.session.is_running
            || self.is_importing
        {
            return;
        }
        let Some(pick) = self.selected_cell.clone() else {
            *self.notice.lock() = tr("请先选择一个单元格").into();
            cx.notify();
            return;
        };
        let Some(value) = pick.values.values().get(pick.col) else {
            return;
        };
        if pick.columns.get(pick.col).is_none() {
            return;
        }
        let implicit = self.cell_uses_default(&pick);
        let revision = self.selection_revision;
        let target = self
            .file_target(revision)
            .map(|(active, field, format)| Target {
                field,
                format,
                kind: active.config.kind,
            });
        let binary = matches!(value, DbValue::Bytes(_))
            || (matches!(value, DbValue::Null)
                && target.as_ref().is_some_and(|t| t.format == Format::Bytes));
        let label = if implicit {
            "DEFAULT".to_owned()
        } else if matches!(value, DbValue::Null) {
            "NULL".to_owned()
        } else {
            format!(
                "{}  ·  {} B",
                results::value_kind(value),
                count_text(page(value, 0).1)
            )
        };
        let owner = cx.weak_entity();
        let runtime = self.runtime.clone();
        let loading = index == 0 && picture::possible(value);
        let show = target.is_some()
            || matches!(
                value,
                DbValue::Text(_) | DbValue::Json(_) | DbValue::Bytes(_) | DbValue::DateTime(_)
            );
        if !show {
            if !self.is_open(DockPlacement::Right, cx) {
                self.toggle_panel(DockPlacement::Right, w, cx);
            }
            return;
        }
        let first = Content::new(value, binary)
            .pages()
            .saturating_sub(1)
            .min(index);

        self.cell_detail = Some(cx.new(|cx: &mut Context<CellDetail>| {
            let query = cx.new(|cx| {
                InputState::new(w, cx).placeholder(if binary {
                    tr("查找字节，如 89 50 4e 47")
                } else {
                    tr("查找全文，区分大小写")
                })
            });
            let page_number = cx.new(|cx| InputState::new(w, cx));
            let input = cx.new(|cx| TextareaState::new(w, cx));
            cx.subscribe_in(&query, w, |s, _, event: &InputEvent, w, cx| {
                if let InputEvent::PressEnter { shift, .. } = event {
                    s.find(*shift, w, cx);
                }
            })
            .detach();
            cx.subscribe_in(&page_number, w, |s, _, event: &InputEvent, w, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    s.jump(w, cx);
                }
            })
            .detach();
            cx.on_release(|s, cx| {
                if let Some(image) = s.image.take() {
                    cx.drop_image(image.data, None);
                }
            })
            .detach();
            let mut state = CellDetail {
                owner,
                revision,
                pick,
                target,
                label,
                implicit,
                binary,
                page: first,
                rows: 0,
                mode: Mode::Value,
                pan: ScrollHandle::new(),
                loading,
                image: None,
                zoom: None,
                query,
                page_number,
                input,
                hit: None,
                needle: Vec::new(),
                discard: false,
                error: None,
            };
            state.load_page(first, None, w, cx);
            if loading {
                state.mode = Mode::Picture;
                state.decode_picture(runtime, cx);
            }
            w.focus(&state.query.read(cx).focus_handle(cx), cx);
            state
        }));
        cx.notify();
    }
}

impl CellDetail {
    fn decode_picture(&self, runtime: Arc<AppRuntime>, cx: &mut Context<Self>) {
        let pick = self.pick.clone();
        cx.spawn(async move |this, cx| {
            let image = runtime
                .run_blocking(move || {
                    Ok(pick
                        .values
                        .values()
                        .get(pick.col)
                        .and_then(|value| picture::decode(value, false)))
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.loading = false;
                s.image = image.ok().flatten();
                if s.image.is_none() && s.mode == Mode::Picture {
                    s.mode = Mode::Value;
                    s.error = Some(tr("图片损坏或超出预览限制，已显示十六进制内容").into());
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn content(&self) -> Content<'_> {
        self.pick
            .values
            .values()
            .get(self.pick.col)
            .map_or(Content::Text(""), |v| Content::new(v, self.binary))
    }
    fn can_edit(&self) -> bool {
        self.target.is_some() && self.content().bytes().len() as u64 <= MAX_SIZE
    }
    pub(in crate::ui) fn dirty(&self, cx: &App) -> bool {
        self.mode == Mode::Edit
            && self.input.read(cx).value().as_ref() != self.content().editor(self.page)
    }
    pub(in crate::ui) fn may_close(&mut self, cx: &mut Context<Self>) -> bool {
        if self.dirty(cx) {
            self.discard = true;
            cx.notify();
            return false;
        }
        true
    }
    fn dismiss(&self, w: &mut Window, cx: &mut Context<Self>) {
        let _ = self.owner.update(cx, |s, cx| {
            s.cell_detail = None;
            s.focus_grid(w, cx);
            s.overlay_was_open = false;
            cx.notify();
        });
    }
    fn load_page(
        &mut self,
        page: usize,
        hit: Option<Range<usize>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.page = page.min(self.content().pages() - 1);
        self.hit = hit;
        self.error = None;
        self.discard = false;
        self.mode = Mode::Value;
        let content = self.content();
        let bounds = content.range(self.page);
        let text = content.editor(self.page);
        let selected = self.hit.as_ref().and_then(|m| {
            if m.start >= bounds.end || m.end <= bounds.start {
                return None;
            }
            let a = m.start.saturating_sub(bounds.start);
            let b = m.end.min(bounds.end) - bounds.start;
            Some(if self.binary { a * 3..b * 3 - 1 } else { a..b })
        });
        self.page_number
            .update(cx, |i, cx| i.set_value((self.page + 1).to_string(), w, cx));
        self.rows = view::text_rows(&text);
        self.input.update(cx, |i, cx| {
            i.set_value(text, w, cx);
            if let Some(span) = selected {
                i.set_selected_range(span, cx);
            }
        });
        cx.notify();
    }
    fn navigate(&mut self, to: usize, w: &mut Window, cx: &mut Context<Self>) {
        if self.mode != Mode::Value {
            return;
        }
        self.load_page(to, self.hit.clone(), w, cx);
    }
    fn jump(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let pages = self.content().pages();
        match self.page_number.read(cx).value().trim().parse::<usize>() {
            Ok(n) if n > 0 && n <= pages => self.navigate(n - 1, w, cx),
            _ => {
                self.error = Some(tf!(
                    "请输入 1 到 {pages} 之间的页码",
                    "Enter a page number from 1 to {pages}"
                ));
                cx.notify();
            }
        }
    }
    fn find(&mut self, back: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.mode == Mode::Edit {
            return;
        }
        let text = self.query.read(cx).value();
        let parsed = if text.len() > 4096 {
            Err(anyhow::anyhow!(tr("查找内容不能超过 4096 字节")))
        } else if self.binary {
            unhex(&text)
        } else {
            Ok(text.as_bytes().to_vec())
        };
        let needle = match parsed {
            Ok(n) if !n.is_empty() => n,
            Ok(_) => {
                self.error = Some(tr("请输入查找内容").into());
                cx.notify();
                return;
            }
            Err(error) => {
                self.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let range = self.content().range(self.page);
        let start = match self
            .hit
            .as_ref()
            .filter(|m| self.needle == needle && range.contains(&m.start))
        {
            Some(m) if !back => m.start + 1,
            Some(m) => m.start,
            None if back => range.end,
            None => range.start,
        };
        self.needle = needle;
        if let Some(hit) = self.content().find(&self.needle, start, back) {
            let page = self.content().page_at(hit.start);
            self.load_page(page, Some(hit), w, cx);
        } else {
            self.load_page(self.page, None, w, cx);
            self.error = Some(tr("完整内容中没有匹配项").into());
            cx.notify();
        }
    }
    fn begin_edit(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.can_edit() || self.mode != Mode::Value {
            return;
        }
        self.mode = Mode::Edit;
        self.error = None;
        w.focus(self.input.read(cx).presentation().focus_handle(), cx);
        cx.notify();
    }
    fn stage(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.mode != Mode::Edit || !self.can_edit() {
            return;
        }
        if let Err(error) = self.try_stage(w, cx) {
            self.error = Some(error_text(&error));
            cx.notify();
        }
    }
    fn try_stage(&self, w: &mut Window, cx: &mut Context<Self>) -> Result<()> {
        let Some(target) = &self.target else {
            anyhow::bail!(tr("字段为只读"));
        };
        let value = self.input.read(cx).value();
        ensure!(
            value.len() <= 1024 * 1024,
            tr("单页编辑内容过大，请从检查器载入完整文件")
        );
        let result = self.content().replace(
            self.page,
            &value,
            target.format,
            &target.kind,
            &target.field,
        )?;
        let accepted = self
            .owner
            .update(cx, |s, cx| {
                if s.selection_revision != self.revision
                    || s.session.is_running
                    || s.is_importing
                    || s.selected_cell
                        .as_ref()
                        .is_none_or(|p| p.col != self.pick.col || p.row != self.pick.row)
                    || !s.grid_query
                    || s.grid_is_read_only()
                    || s.editing_cell.is_some()
                    || s.staged_row_deletions.contains_key(&self.pick.row)
                {
                    return false;
                }
                s.stage_typed_cell(self.pick.clone(), result, cx);
                s.cell_detail = None;
                s.focus_grid(w, cx);
                s.overlay_was_open = false;
                cx.notify();
                true
            })
            .unwrap_or_default();
        ensure!(accepted, tr("选区或连接已变化，未暂存本页"));
        Ok(())
    }
}
