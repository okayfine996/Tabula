//! A searchable outline of the active result. Column names match grid headings,
//! including duplicate aliases. Navigation never issues a query.
use super::*;

fn dimensions(columns: usize, rows: usize) -> String {
    let column_unit = english_unit(columns, "column", "columns");
    let row_unit = english_unit(rows, "row", "rows");
    tf!(
        "{} 列 · {} 行",
        "{} {column_unit} · {} {row_unit}",
        count_text(columns),
        count_text(rows),
    )
}

pub(in crate::ui) struct Outline {
    search: Entity<InputState>,
    scroll: UniformListScrollHandle,
    cursor: usize,
    source: Option<(EntityId, usize)>,
    headings: Vec<String>,
}

impl Outline {
    pub(in crate::ui) fn new(w: &mut Window, cx: &mut Context<CellInspectorDockPanel>) -> Self {
        let search = cx.new(|cx| InputState::new(w, cx).placeholder(tr("搜索结果列")));
        cx.subscribe(&search, |inspector, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                inspector.outline.reset();
            }
            if matches!(
                event,
                InputEvent::Change | InputEvent::Blur | InputEvent::Focus
            ) {
                cx.notify();
            }
        })
        .detach();
        Self {
            search,
            scroll: UniformListScrollHandle::new(),
            cursor: 0,
            source: None,
            headings: Vec::new(),
        }
    }

    fn reset(&mut self) {
        self.cursor = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }
}

/// Rows are shared. Their identity also protects a click sent just as a new
/// query replaces the result in the very same tab.
struct Columns {
    editor: EntityId,
    result: usize,
    set: QueryResultSet,
    order: Vec<usize>,
    hidden: BTreeSet<String>,
    frozen: BTreeSet<String>,
    rows: usize,
}

impl Columns {
    fn read(owner: &Workspace) -> Option<Self> {
        let tab = owner.query_tabs.get(owner.active_tab_index)?;
        if !owner.is_grid_tab()
            && (!tab.is_sql() || owner.show_messages || tab.execution_plan.lock().is_some())
        {
            return None;
        }
        let result = owner.selected_result;
        let set = owner
            .results
            .lock()
            .get(result)
            .cloned()
            .map(results::for_display)?;
        if set.columns.is_empty() {
            return None;
        }
        let mut order =
            results::column_order(&set.columns, &owner.hidden_columns, &owner.frozen_columns);
        order.extend(
            set.columns
                .iter()
                .enumerate()
                .filter_map(|(i, c)| owner.hidden_columns.contains(&c.name).then_some(i)),
        );
        let rows = set.rows.len().saturating_add(if owner.grid_query {
            owner.staged_row_inserts.len()
        } else {
            0
        });
        Some(Self {
            editor: tab.state.entity_id(),
            result,
            set,
            order,
            rows,
            hidden: owner.hidden_columns.clone(),
            frozen: owner.frozen_columns.clone(),
        })
    }

    fn select(
        &self,
        index: usize,
        owner: &mut Workspace,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let Some(tab) = owner.query_tabs.get(owner.active_tab_index) else {
            return;
        };
        if tab.state.entity_id() != self.editor
            || owner.selected_result != self.result
            || owner.editing_cell.is_some()
            || owner.has_overlay()
        {
            return;
        }
        let focus = tab.presentation.focus.clone();
        let Some(column) = self.set.columns.get(index) else {
            return;
        };
        if !owner
            .results
            .lock()
            .get(self.result)
            .is_some_and(|set| Arc::ptr_eq(&set.rows, &self.set.rows))
        {
            return;
        }
        if let Some(tab) = owner.query_tabs.get_mut(owner.active_tab_index) {
            tab.presentation.results_mode = ResultsMode::Expanded;
        }
        if owner.hidden_columns.contains(&column.name) {
            owner.toggle_column(&column.name, cx);
        }
        let order = results::column_order(
            &self.set.columns,
            &owner.hidden_columns,
            &owner.frozen_columns,
        );
        owner.reveal_result_cell(&self.set, order, (0, index), false, cx);
        w.focus(&focus, cx);
    }

    fn button(
        self: &Rc<Self>,
        index: usize,
        pointed: bool,
        owner: WeakEntity<Workspace>,
    ) -> Option<Button> {
        let name = &self.set.columns.get(index)?.name;
        let hidden = self.hidden.contains(name);
        let pinned = self.frozen.contains(name);
        let label = if hidden {
            tf!("显示并定位列 {name}", "Show and reveal column {name}")
        } else {
            tf!("定位列 {name}", "Reveal column {name}")
        };
        let data = self.clone();
        Some(
            Button::new(format!("inspector-column-{name}"))
                .ghost()
                .small()
                .w_full()
                .h(rems(1.875))
                .px_2()
                .justify_start()
                .accessibility_label(label.clone())
                .tooltip(label)
                .when(pointed, |b| b.bg(selected()).text_color(accent()))
                .child(
                    row()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .text_color(if hidden {
                            muted()
                        } else if pointed {
                            accent()
                        } else {
                            subtext()
                        })
                        .child(
                            glyph(results::header_icon(&self.set, index), 14.).text_color(muted()),
                        )
                        .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                        .when(pinned, |r| r.child(glyph(I::Pin, 13.).text_color(accent())))
                        .when(hidden, |r| {
                            r.child(glyph(I::EyeOff, 13.).text_color(muted()))
                        })
                        .when(pointed, |r| r.child(glyph(I::CornerDownLeft, 13.))),
                )
                .on_click(move |_, w, cx| {
                    let _ = owner.update(cx, |s, cx| data.select(index, s, w, cx));
                }),
        )
    }
}

impl CellInspectorDockPanel {
    pub(super) fn outline_view(&mut self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let Some(mut data) = self
            .workspace
            .read_with(cx, |s, _| Columns::read(s))
            .ok()
            .flatten()
        else {
            return blank(
                I::Columns2,
                tr("暂无结果列"),
                tr("打开数据表或运行查询后，在这里搜索列和查看单元格。"),
            );
        };
        let source = Some((data.editor, data.result));
        // Keep a filter while paging the same columns. A new projection in the same
        // editor must not appear empty just because the last query was filtered.
        let names = data.set.columns.iter().map(|column| &column.name);
        if self.outline.source != source || self.outline.headings.iter().ne(names.clone()) {
            self.outline.headings = names.cloned().collect();
            self.outline.source = source;
            self.outline.reset();
            if !self.outline.search.read(cx).value().is_empty() {
                self.outline
                    .search
                    .update(cx, |s, cx| s.set_value("", w, cx));
            }
        }
        let search = &self.outline.search;
        let needle = search.read(cx).value().trim().to_lowercase();
        if !needle.is_empty() {
            data.order.retain(|&index| {
                data.set
                    .columns
                    .get(index)
                    .is_some_and(|c| c.name.to_lowercase().contains(&needle))
            });
        }
        let count = data.order.len();
        self.outline.cursor = self.outline.cursor.min(count.saturating_sub(1));
        let pointed = search
            .focus_handle(cx)
            .is_focused(w)
            .then_some(self.outline.cursor);
        let data = Rc::new(data);
        let kb = data.clone();
        let owner = self.workspace.clone();
        let counts = dimensions(data.set.columns.len(), data.rows);
        let list = uniform_list(
            ("inspector-columns", data.editor),
            count,
            move |range, _, _| {
                range
                    .filter_map(|i| {
                        data.button(*data.order.get(i)?, pointed == Some(i), owner.clone())
                    })
                    .collect::<Vec<_>>()
            },
        )
        .track_scroll(&self.outline.scroll)
        .size_full();
        column()
            .size_full()
            .overflow_hidden()
            .child(
                row()
                    .px_3()
                    .h(rems(2.125))
                    .flex_shrink_0()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_medium()
                            .child(tr("结果列")),
                    )
                    .child(div().text_xs().text_color(muted()).child(counts)),
            )
            .child(
                div()
                    .mx_2()
                    .mb_1()
                    .flex_shrink_0()
                    .capture_key_down(cx.listener(move |s, event: &KeyDownEvent, w, cx| {
                        s.outline_key(event, &kb, w, cx)
                    }))
                    .child(
                        text_field(search)
                            .aria_label(tr("搜索结果列"))
                            .prefix(glyph(I::Search, 14.).text_color(muted()))
                            .cleanable(true),
                    ),
            )
            .when(count == 0, |panel| {
                panel.child(div().p_3().text_color(muted()).child(tr("没有匹配的列")))
            })
            .child(
                div()
                    .px_1()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(list),
            )
    }

    fn outline_key(
        &mut self,
        event: &KeyDownEvent,
        data: &Columns,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = &event.keystroke;
        if self.outline.search.read(cx).is_composing() || key.modifiers.modified() {
            return;
        }
        let cursor = &mut self.outline.cursor;
        match key.key.as_str() {
            "up" => *cursor = cursor.saturating_sub(1),
            "down" => {
                *cursor = cursor
                    .saturating_add(1)
                    .min(data.order.len().saturating_sub(1))
            }
            "enter" => {
                if let Some(&index) = data.order.get(*cursor) {
                    let _ = self
                        .workspace
                        .update(cx, |s, cx| data.select(index, s, w, cx));
                }
            }
            "escape" => {
                if self.outline.search.read(cx).value().is_empty() {
                    if let Ok(Some(handle)) = self.workspace.read_with(cx, |s, _| {
                        s.query_tabs
                            .get(s.active_tab_index)
                            .map(|t| t.presentation.focus.clone())
                    }) {
                        w.focus(&handle, cx);
                    }
                } else {
                    self.outline
                        .search
                        .update(cx, |s, cx| s.set_value("", w, cx));
                }
            }
            _ => return,
        }
        if !data.order.is_empty() {
            self.outline
                .scroll
                .scroll_to_item(*cursor, ScrollStrategy::Nearest);
        }
        w.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn columns_button(&self) -> Button {
        icon_btn("inspector-back", I::ArrowLeft, tr("返回结果列")).on_click({
            let owner = self.workspace.clone();
            let search = self.outline.search.clone();
            move |_, w, cx| {
                let _ = owner.update(cx, |s, cx| {
                    if s.editing_cell.is_some() {
                        *s.notice.lock() = tr("请先完成当前单元格编辑").into();
                    } else {
                        s.clear_cell_selection();
                        search.update(cx, |field, cx| field.focus(w, cx));
                    }
                    cx.notify();
                });
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::dimensions;
    use crate::i18n::{Locale, set_current};

    #[test]
    fn test_should_pluralize_each_result_dimension_independently() {
        set_current(Locale::EnUs);
        assert_eq!(dimensions(1, 0), "1 column · 0 rows");
        assert_eq!(dimensions(2, 1), "2 columns · 1 row");
        set_current(Locale::ZhCn);
        assert_eq!(dimensions(1, 1500), "1 列 · 1,500 行");
    }
}
