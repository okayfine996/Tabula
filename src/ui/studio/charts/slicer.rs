//! Page-owned slicers. A toggle edits the same preview as chart drill-down and
//! filter conditions. Discard and persistence therefore affect the whole page.
use dbtools::charts::{
    board::Page as DashboardPage,
    scene::short,
    slicer::{Choice, MAX_CHOICES, MAX_SELECTED, MAX_SLICERS, Slicer, label},
};
use gpui_kit::component::Selectable as _;

use super::*;
use crate::i18n::{list_separator, tf, tr};

enum Change {
    Add,
    Toggle(Choice),
    Clear,
    Remove,
}

impl Studio {
    fn change_slicer(&mut self, field: &str, change: Change, cx: &mut Context<Self>) {
        if self.page != Page::Dashboard
            || self.busy.is_some()
            || self.charts.editing_controls()
            || self.charts.deleting.is_some()
        {
            return;
        }
        if self.charts.presenting && matches!(change, Change::Add | Change::Remove) {
            return;
        }
        let Some(page) = self.charts.current_page() else {
            return;
        };
        let mut next = page.slicers.clone();
        let room = next.len() < MAX_SLICERS;
        let current = next.iter_mut().find(|s| s.field == field);
        match (change, current) {
            (Change::Add, None) if page.matches_field(field) > 0 && room => {
                next.push(Slicer {
                    field: field.to_owned(),
                    ..Default::default()
                });
            }
            (Change::Toggle(value), Some(control)) => {
                if !control.selected.remove(&value) {
                    if control.selected.len() >= MAX_SELECTED
                        || !control
                            .choices
                            .as_ref()
                            .is_some_and(|c| c.contains_key(&value))
                    {
                        return;
                    }
                    control.selected.insert(value);
                }
            }
            (Change::Clear, Some(control)) => control.selected.clear(),
            (Change::Remove, Some(_)) => next.retain(|s| s.field != field),
            _ => return,
        }
        self.preview_controls(page.filters.clone(), next, cx);
    }

    pub(super) fn slicer_menu(
        &self,
        page: &DashboardPage,
        compact: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let owner = cx.weak_entity();
        let action = if compact {
            icon_btn("board-slicer", I::SlidersHorizontal, tr("添加切片器"))
        } else {
            tool("board-slicer", I::SlidersHorizontal, tr("切片器")).dropdown_caret(true)
        };
        let full = page.slicers.len() >= MAX_SLICERS;
        action
            .disabled(
                full || self.busy.is_some()
                    || self.charts.editing_controls()
                    || self.charts.deleting.is_some(),
            )
            .accessibility_label(tr("添加切片器"))
            .tooltip(if full {
                tf!(
                    "每页最多添加 {MAX_SLICERS} 个切片器",
                    "At most {MAX_SLICERS} slicers per page"
                )
            } else {
                tr("添加切片器，按字段多选并联动图表").into()
            })
            .dropdown_menu(move |menu, w, app| {
                let Some(entity) = owner.upgrade() else {
                    return menu;
                };
                let Some(page) = entity.read(app).charts.current_page() else {
                    return menu;
                };
                let mut menu = menu
                    .min_w(w.rem_size() * 13.)
                    .max_w(w.rem_size() * 24.)
                    .max_h(w.rem_size() * 19.)
                    .scrollable(true)
                    .label(tr("选择切片字段"));
                for field in page.fields() {
                    let weak = owner.clone();
                    let existing = page.slicers.iter().any(|s| s.field == field);
                    let title = tf!(
                        "{}  ·  {} 幅图",
                        "{}  ·  Charts: {}",
                        short(&field, 30),
                        page.matches_field(&field)
                    );
                    menu = menu.item(
                        PopupMenuItem::new(title)
                            .checked(existing)
                            .disabled(existing)
                            .on_click(move |_, _, app| {
                                let _ = weak
                                    .update(app, |s, cx| s.change_slicer(&field, Change::Add, cx));
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    pub(super) fn slicers(&self, page: &DashboardPage, compact: bool, cx: &Context<Self>) -> Div {
        let busy =
            self.busy.is_some() || self.charts.editing_controls() || self.charts.deleting.is_some();
        let narrow = self.narrow_pane();
        let mut group = column()
            .flex_shrink_0()
            .w_full()
            .rounded_lg()
            .bg(paper())
            .border_1()
            .border_color(line());
        for (n, slicer) in page.slicers.iter().enumerate() {
            let field = &slicer.field;
            let clear = field.clone();
            let remove = field.clone();
            let selected = slicer.selected.len();
            let name = div().truncate().font_medium().child(field.clone());
            let values = self.slicer_values(slicer, compact, busy, cx);
            let mut entry = row().w_full().gap_2().map(|r| {
                if narrow {
                    r.child(name.flex_1().min_w_0())
                } else {
                    r.child(name.w(rems(if compact { 6. } else { 8. })))
                }
            });
            // Beside a query the values take a line of their own.
            let below = if narrow {
                Some(row().w_full().child(values))
            } else {
                entry = entry.child(values);
                None
            };
            entry = entry
                .when(slicer.truncated, |r| {
                    r.child(caption(tf!(
                        "限 {MAX_CHOICES} 项",
                        "Limited to {MAX_CHOICES}"
                    )))
                })
                .child(caption(if selected == 0 {
                    tr("全部").to_owned()
                } else {
                    tf!("已选 {selected}", "{selected} selected")
                }))
                .child(
                    icon_btn(
                        SharedString::from(format!("slicer-clear-{field}")),
                        I::Eraser,
                        tf!("清空 {field} 的选择", "Clear selection of {field}"),
                    )
                    .disabled(busy || selected == 0)
                    .on_click(
                        cx.listener(move |s, _, _, cx| s.change_slicer(&clear, Change::Clear, cx)),
                    ),
                );
            if !self.charts.presenting {
                entry =
                    entry.child(
                        icon_btn(
                            SharedString::from(format!("slicer-remove-{field}")),
                            I::X,
                            tf!("移除 {field} 切片器", "Remove slicer {field}"),
                        )
                        .disabled(busy)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.change_slicer(&remove, Change::Remove, cx)
                        })),
                    );
            }
            group = group.child(
                column()
                    .w_full()
                    .px_3()
                    .py_1()
                    .flex_shrink_0()
                    .when(n > 0, |r| r.border_t_1().border_color(hairline()))
                    .child(entry)
                    .children(below),
            );
        }
        group
    }

    fn slicer_values(&self, slicer: &Slicer, compact: bool, busy: bool, cx: &Context<Self>) -> Div {
        let field = &slicer.field;
        let row = row().flex_1().min_w_0().gap_1();
        let Some(choices) = &slicer.choices else {
            let values = slicer
                .selected
                .iter()
                .map(label)
                .collect::<Vec<_>>()
                .join(list_separator());
            return row
                .child(
                    tool(
                        SharedString::from(format!("slicer-load-{field}")),
                        I::RefreshCw,
                        tr("载入选项"),
                    )
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, _, cx| s.refresh_board(true, cx))),
                )
                .child(caption(values).truncate());
        };
        if choices.is_empty() {
            return row.child(caption(tr("当前样本没有可选值")));
        }
        let at_limit = slicer.selected.len() >= MAX_SELECTED;
        let count = if compact { 3 } else { 5 };
        // The line of its own in a narrow pane fits a whole date and time.
        let length = if self.narrow_pane() {
            19
        } else if compact {
            10
        } else {
            16
        };
        let mut inline = div()
            .id(SharedString::from(format!("slicer-options-{field}")))
            .flex()
            .items_center()
            .flex_1()
            .min_w_0()
            .gap_1()
            .overflow_x_scroll();
        for (key, n) in choices.iter().take(count) {
            let text = label(key);
            let chosen = slicer.selected.contains(key);
            let title = tf!("{field} · {text} · {n} 行", "{field} · {text} · Rows: {n}");
            let value = key.clone();
            let name = field.clone();
            let id = SharedString::from(format!("slicer-{}-{field}-{key:?}", field.len()));
            inline = inline.child(
                Button::new(id)
                    .small()
                    .ghost()
                    .flex_shrink_0()
                    .label(format!("{}  {n}", short(&text, length)))
                    .accessibility_label(title.clone())
                    .tooltip(title)
                    .selected(chosen)
                    .toggled(chosen)
                    .when(chosen, |b| {
                        b.icon(glyph(I::Check, 13.))
                            .text_color(accent())
                            .bg(selected())
                    })
                    .disabled(busy || at_limit && !chosen)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.change_slicer(&name, Change::Toggle(value.clone()), cx)
                    })),
            );
        }
        row.child(inline).when(choices.len() > count, |r| {
            r.child(self.all_slicer_values(slicer, busy, cx))
        })
    }

    fn all_slicer_values(&self, slicer: &Slicer, busy: bool, cx: &Context<Self>) -> AnyElement {
        let owner = cx.weak_entity();
        let field = slicer.field.clone();
        Button::new(SharedString::from(format!("slicer-more-{field}")))
            .small()
            .ghost()
            .label(tr("更多"))
            .dropdown_caret(true)
            .accessibility_label(tf!(
                "查看 {field} 全部切片选项",
                "View all slicer options of {field}"
            ))
            .disabled(busy)
            .dropdown_menu(move |menu, w, app| {
                let Some(entity) = owner.upgrade() else {
                    return menu;
                };
                let Some(slicer) = entity
                    .read(app)
                    .charts
                    .current_page()
                    .and_then(|p| p.slicers.iter().find(|s| s.field == field))
                else {
                    return menu;
                };
                let Some(choices) = &slicer.choices else {
                    return menu;
                };
                let mut menu = menu
                    .min_w(w.rem_size() * 13.)
                    .max_w(w.rem_size() * 24.)
                    .max_h(w.rem_size() * 18.)
                    .scrollable(true)
                    .label(tf!(
                        "{} · 最多选 {MAX_SELECTED} 项",
                        "{} · select at most {MAX_SELECTED}",
                        short(&field, 20)
                    ));
                for (value, n) in choices {
                    let weak = owner.clone();
                    let chosen = slicer.selected.contains(value);
                    let key = value.clone();
                    let name = field.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!("{}  ·  {n}", short(&label(value), 36)))
                            .checked(chosen)
                            .disabled(!chosen && slicer.selected.len() >= MAX_SELECTED)
                            .on_click(move |_, _, app| {
                                let _ = weak.update(app, |s, cx| {
                                    s.change_slicer(&name, Change::Toggle(key.clone()), cx)
                                });
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }
}
