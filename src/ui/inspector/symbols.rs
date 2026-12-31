//! The SQL outline follows the source relation at the caret. Keyboard browsing
//! moves a separate cursor and changes the editor only when a location opens.
use super::{
    context::{Snapshot, heading},
    *,
};
use crate::{
    db::sql_tools::document::Kind,
    sql_completion::{Navigation, Target},
};

#[derive(Debug, Default)]
pub(in crate::ui) struct Symbols {
    scroll: UniformListScrollHandle,
    followed: Option<(EntityId, usize)>,
    cursor: usize,
}

impl Symbols {
    pub(super) fn reset(&mut self) {
        self.followed = None;
        self.cursor = 0;
    }

    fn point(&mut self, index: usize) {
        self.cursor = index;
        self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
    }

    fn follow(&mut self, editor: EntityId, source: &Navigation, offset: usize, focused: bool) {
        let outline = &source.document.outline;
        let index = outline
            .partition_point(|item| item.range.start <= offset)
            .saturating_sub(1);
        let location = Some((editor, index));
        if self.followed != location
            || self.cursor >= outline.len()
            || (!focused && self.cursor != index)
        {
            self.followed = location;
            self.point(index);
        }
    }
}

impl Workspace {
    fn visit_symbol(
        &mut self,
        editor: EntityId,
        source: &Navigation,
        item: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(symbol) = source.document.outline.get(item) else {
            return;
        };
        let Some(index) = self.tab_index(editor) else {
            return;
        };
        if self
            .query_tabs
            .get(index)
            .is_none_or(|tab| tab.state.read(cx).text() != source.document.sql.as_str())
        {
            *self.notice.lock() = tf!(
                "查询已更改，请解锁检查器",
                "Query changed. Unlock the inspector."
            );
            cx.notify();
            return;
        }
        if index == self.active_tab_index {
            self.jump_to_sql(symbol.range.clone(), w, cx);
        } else {
            self.select_tab(index, w, cx);
            if self.active_tab_index == index
                && let Some(input) = &self.input
            {
                input.update(cx, |e, cx| e.set_selected_range(symbol.range.clone(), cx));
            }
        }
    }
}

impl CellInspectorDockPanel {
    fn return_to_query(&self, w: &mut Window, cx: &mut Context<Self>) {
        if let Ok(Some(editor)) = self.workspace.read_with(cx, |ws, _| ws.input.clone()) {
            w.focus(editor.read(cx).presentation().focus_handle(), cx);
        }
    }

    pub(super) fn symbol_keys(&self, body: Div, cx: &Context<Self>) -> Div {
        body.track_focus(&self.focus_handle)
            .on_action(cx.listener(|s, _: &StopQuery, w, cx| s.return_to_query(w, cx)))
            .capture_key_down(cx.listener(|s, event: &KeyDownEvent, w, cx| {
                let key = &event.keystroke;
                if key.modifiers.modified() || !s.focus_handle.is_focused(w) {
                    return;
                }
                if key.key == "escape" {
                    s.return_to_query(w, cx);
                } else {
                    let snapshot = s.current_snapshot(cx);
                    let Some(Snapshot::Sql(editor, source, _, _)) = snapshot.as_deref() else {
                        return;
                    };
                    let Some(last) = source.document.outline.len().checked_sub(1) else {
                        return;
                    };
                    let cursor = s.symbols.cursor.min(last);
                    match key.key.as_str() {
                        "up" => s.symbols.point(cursor.saturating_sub(1)),
                        "down" => s.symbols.point(cursor.saturating_add(1).min(last)),
                        "home" => s.symbols.point(0),
                        "end" => s.symbols.point(last),
                        "enter" => {
                            let editor = *editor;
                            let source = source.clone();
                            let owner = s.workspace.clone();
                            w.defer(cx, move |w, cx| {
                                let _ = owner.update(cx, |ws, cx| {
                                    ws.visit_symbol(editor, &source, cursor, w, cx)
                                });
                            });
                        }
                        _ => return,
                    }
                }
                cx.notify();
                w.prevent_default();
                cx.stop_propagation();
            }))
    }

    fn symbol_list(
        &self,
        editor: EntityId,
        data: Rc<Navigation>,
        focused: bool,
    ) -> impl IntoElement + use<> {
        let owner = self.workspace.clone();
        let active = self.symbols.cursor;
        uniform_list(
            ("sql-outline", editor),
            data.document.outline.len(),
            move |range, _, _| {
                range
                    .filter_map(|i| {
                        let item = data.document.outline.get(i)?;
                        let icon = match item.kind {
                            Kind::Statement => I::SquareTerminal,
                            Kind::Cte => I::Braces,
                            Kind::Subquery => I::ListTree,
                            Kind::Parameter => I::Variable,
                            Kind::Relation => I::Table2,
                        };
                        let line = item.line;
                        let label = tf!("第 {line} 行 · {}", "Line {line} · {}", item.label);
                        let owner = owner.clone();
                        let source = data.clone();
                        let offset = item.range.start;
                        Some(
                            Button::new(("sql-symbol", offset))
                                .ghost()
                                .small()
                                .w_full()
                                .h_7()
                                .justify_start()
                                .pl(rems(0.5 + 0.75 * item.depth.min(5) as f32))
                                .pr_2()
                                .accessibility_label(label.clone())
                                .tooltip(label)
                                .when(active == i, |b| {
                                    b.bg(selected())
                                        .text_color(accent())
                                        .when(focused, |b| b.border_1().border_color(accent()))
                                })
                                .child(
                                    row()
                                        .min_w_0()
                                        .flex_1()
                                        .gap_1p5()
                                        .child(glyph(icon, 14.))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .truncate()
                                                .child(item.label.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted())
                                                .child(line.to_string()),
                                        ),
                                )
                                .on_click(move |_, w, cx| {
                                    let _ = owner.update(cx, |s, cx| {
                                        s.visit_symbol(editor, &source, i, w, cx);
                                    });
                                }),
                        )
                    })
                    .collect::<Vec<_>>()
            },
        )
        .track_scroll(&self.symbols.scroll)
        .size_full()
    }

    pub(super) fn sql_view(
        &mut self,
        editor: EntityId,
        analysis: &Rc<Navigation>,
        cursor: usize,
        target: Option<&Target>,
        window: &Window,
    ) -> Div {
        let locked = self.locked.is_some();
        let focused = self.focus_handle.is_focused(window);
        self.symbols.follow(
            editor,
            analysis,
            target.map_or(cursor, |t| t.relation),
            focused,
        );
        let list = self.symbol_list(editor, analysis.clone(), focused);
        column()
            .size_full()
            .overflow_hidden()
            .text_sm()
            .child(heading(
                if locked { I::Pin } else { I::ListTree },
                tf!("SQL 大纲", "SQL outline"),
            ))
            .when_some(target, |body, target| {
                let title = target.field.as_ref().map_or_else(
                    || target.table.clone(),
                    |name| format!("{}.{name}", target.table),
                );
                let owner = self.workspace.clone();
                let offset = target.origin.start;
                let source = analysis.clone();
                body.child(
                    column()
                        .border_b_1()
                        .border_color(hairline())
                        .flex_shrink_0()
                        .child(
                            Button::new("sql-open-definition")
                                .ghost()
                                .small()
                                .h_7()
                                .w_full()
                                .justify_start()
                                .icon(glyph(I::Columns3, 14.))
                                .disabled(locked)
                                .accessibility_label(tf!(
                                    "查看 {title} 定义",
                                    "Show definition of {title}"
                                ))
                                .tooltip(target.summary())
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .truncate()
                                        .font_medium()
                                        .child(title),
                                )
                                .when(!locked, |b| {
                                    b.child(glyph(I::ChevronRight, 13.).text_color(muted()))
                                })
                                .on_click(move |_, w, cx| {
                                    let _ = owner.update(cx, |s, cx| {
                                        if s.input.as_ref().is_some_and(|e| e.entity_id() == editor)
                                            && s.analysis_is_current(&source, cx)
                                            && let Some(target) = source.target(offset)
                                        {
                                            s.open_definition(target, w, cx);
                                        }
                                    });
                                }),
                        )
                        .when_some(target.schema.as_ref(), |panel, schema| {
                            let field = target
                                .field
                                .as_ref()
                                .and_then(|n| schema.columns.iter().find(|c| c.name == *n));
                            panel.child(
                                div()
                                    .max_h(rems(11.))
                                    .overflow_y_scrollbar()
                                    .child(schema::definition(schema, field)),
                            )
                        }),
                )
            })
            .when(analysis.document.limited, |panel| {
                panel.child(
                    div()
                        .px_3()
                        .text_xs()
                        .text_color(muted())
                        .child(tf!("仅显示部分大纲", "Partial outline")),
                )
            })
            .child(div().flex_1().min_h_0().px_1().child(list))
    }
}
