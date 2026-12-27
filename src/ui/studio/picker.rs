//! Paged selection shared by tools that can operate on a subset of a large catalog.
use super::*;
use crate::i18n::{tf, tr};
const PAGE: usize = 60;

pub(super) struct TablePicker {
    names: Vec<String>,
    selected: BTreeSet<String>,
    cap: usize,
    filter: Entity<InputState>,
    page: usize,
    only_selected: bool,
    scroll: ScrollHandle,
}

impl TablePicker {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        let filter = text_input(tr("按名称筛选"), "", w, cx);
        cx.subscribe(&filter, |s, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                s.picker.reset_page();
                cx.notify()
            }
        })
        .detach();
        Self {
            names: vec![],
            selected: BTreeSet::new(),
            cap: 600,
            filter,
            page: 0,
            only_selected: false,
            scroll: ScrollHandle::new(),
        }
    }
    pub(super) fn clear_filter(&mut self, w: &mut Window, cx: &mut Context<Studio>) {
        self.filter.update(cx, |i, cx| i.set_value("", w, cx));
    }
    pub(super) fn set(&mut self, mut names: Vec<String>, initial: Vec<String>, cap: usize) {
        names.sort();
        names.dedup();
        self.selected = initial
            .into_iter()
            .filter(|n| names.binary_search(n).is_ok())
            .take(cap)
            .collect();
        self.names = names;
        self.cap = cap;
        self.only_selected = false;
        self.reset_page();
    }
    pub(super) fn selection(&self) -> Vec<String> {
        self.selected.iter().cloned().collect()
    }
    pub(super) fn empty(&self) -> bool {
        self.selected.is_empty()
    }
    fn reset_page(&mut self) {
        self.page = 0;
        self.scroll.set_offset(point(px(0.), px(0.)));
    }
    fn apply(&mut self, values: &[String], checked: bool) {
        if checked {
            for n in values {
                if self.selected.len() >= self.cap {
                    break;
                }
                self.selected.insert(n.clone());
            }
        } else {
            for n in values {
                self.selected.remove(n);
            }
        }
    }
}
impl Studio {
    fn clear_picks(&mut self) {
        self.picker.selected.clear();
        self.picker.only_selected = false;
        self.picker.reset_page();
    }
    pub(super) fn table_picker(&self, cx: &Context<Self>) -> Div {
        let p = &self.picker;
        let filter = p.filter.read(cx).value().trim().to_lowercase();
        let names = p
            .names
            .iter()
            .filter(|n| {
                (!p.only_selected || p.selected.contains(*n))
                    && (filter.is_empty() || n.to_lowercase().contains(&filter))
            })
            .collect::<Vec<_>>();
        let total = names.len();
        let pages = total.div_ceil(PAGE).max(1);
        let page = p.page.min(pages - 1);
        let visible = names
            .into_iter()
            .skip(page * PAGE)
            .take(PAGE)
            .cloned()
            .collect::<Vec<_>>();
        let full = !visible.is_empty() && visible.iter().all(|v| p.selected.contains(v));
        let page_state = if full {
            Toggled::True
        } else if visible.iter().any(|name| p.selected.contains(name)) {
            Toggled::Mixed
        } else {
            Toggled::False
        };
        let no_room = p.selected.len() >= p.cap;
        let mut body = column().w_full();
        for (i, name) in visible.iter().enumerate() {
            let on = p.selected.contains(name);
            let enabled = on || !no_room;
            let is_view = self.views.contains(name);
            let name = name.clone();
            body =
                body.child(
                    table_row()
                        .id(("pick-item", i))
                        .when(enabled, |r| {
                            r.map(pressable).cursor_pointer().hover(|r| r.bg(hover()))
                        })
                        .when(!enabled, |r| r.opacity(0.5))
                        .child(
                            glyph(if on { I::SquareCheck } else { I::Square }, 15.)
                                .text_color(if on { accent() } else { muted() }),
                        )
                        .child(
                            glyph(object_icon(Some(self.kind().info().model), is_view), 15.)
                                .text_color(soft_icon()),
                        )
                        .child(cell(0., name.clone()))
                        // The icons of a table and a view look alike at this size.
                        .when(is_view, |r| r.child(caption(tr("视图")).flex_shrink_0()))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if enabled && s.busy.is_none() {
                                s.picker.apply(std::slice::from_ref(&name), !on);
                                cx.notify()
                            }
                        })),
                );
        }
        let tools = toolbar()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(text_field(&p.filter).aria_label(tr("按名称筛选"))),
            )
            .child(
                switch("pick-only", tr("只看已选"), p.only_selected).on_click(cx.listener(
                    |s, _, _, cx| {
                        s.picker.only_selected = !s.picker.only_selected;
                        s.picker.reset_page();
                        cx.notify()
                    },
                )),
            )
            .child(
                tool("pick-clear", I::X, tr("清空选择"))
                    .disabled(p.empty())
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.clear_picks();
                        cx.notify()
                    })),
            );
        let head = table_header()
            .child(
                check_all_chip("pick-all", tr("本页"), page_state)
                    .gap_1()
                    .ml_neg_2()
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if s.busy.is_none() {
                            s.picker.apply(&visible, !full);
                            cx.notify()
                        }
                    })),
            )
            .child(caption(tf!(
                "已选 {} / {} · 匹配 {total}",
                "{} / {} selected · {total} match",
                p.selected.len(),
                p.cap
            )))
            .child(div().flex_1())
            .child(
                icon_btn("pick-prev", I::ChevronLeft, tr("上一页"))
                    .disabled(page == 0)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.picker.reset_page();
                        s.picker.page = page.saturating_sub(1);
                        cx.notify()
                    })),
            )
            .child(caption(format!("{} / {pages}", page + 1)))
            .child(
                icon_btn("pick-next", I::ChevronRight, tr("下一页"))
                    .disabled(page + 1 >= pages)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.picker.reset_page();
                        s.picker.page = page + 1;
                        cx.notify()
                    })),
            );
        column()
            .flex_1()
            .min_h_0()
            .child(tools)
            .child(head)
            .child(if total > 0 {
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .overflow_hidden()
                    .child(
                        body.id("pick-visible")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&p.scroll),
                    )
                    .vertical_scrollbar(&p.scroll)
            } else {
                blank(
                    I::Search,
                    tr("没有匹配的表"),
                    tr("请更换筛选词或查看全部表。"),
                )
            })
    }
}
