use data::Matches;

use super::*;
use crate::i18n::{tf, tr};

pub(super) struct Find {
    pub open: bool,
    query: Entity<InputState>,
    replacement: Entity<InputState>,
    selected: Option<usize>,
    sensitive: bool,
    exact: bool,
    regex: bool,
    pub hits: Option<Matches>,
}
impl Find {
    pub fn new(open: bool, w: &mut Window, cx: &mut Context<Records>) -> Self {
        let query = input(tr("查找当前页中的值"), w, cx);
        let replacement = input(tr("替换为，留空即删除匹配文本"), w, cx);
        cx.subscribe(&query, |s, _, e: &InputEvent, cx| match e {
            InputEvent::PressEnter { .. } => s.search(cx),
            InputEvent::Change => {
                s.find.hits = None;
                s.status = None;
                s.error = None;
                cx.notify()
            }
            _ => {}
        })
        .detach();
        Self {
            open,
            query,
            replacement,
            selected: None,
            sensitive: false,
            exact: false,
            regex: false,
            hits: None,
        }
    }
    pub fn focus(&self, w: &mut Window, cx: &mut Context<Records>) {
        w.focus(self.query.read(cx).presentation().focus_handle(), cx)
    }
}

impl Records {
    fn search(&mut self, cx: &mut Context<Self>) {
        if self.busy || !self.find.open {
            return;
        }
        let page = self.page.clone();
        let pending = self.changes.clone();
        let needle = self.find.query.read(cx).value().to_string();
        let (column, exact, case, use_regex) = (
            self.find.selected,
            self.find.exact,
            self.find.sensitive,
            self.find.regex,
        );
        let runtime = self.runtime.clone();
        self.busy = true;
        self.find.hits = None;
        self.error = None;
        self.status = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || {
                    Matches::find_with_mode(
                        &page, &pending, &needle, column, exact, case, use_regex,
                    )
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.busy = false;
                match result {
                    Ok(hits) => s.find.hits = Some(hits),
                    Err(e) => s.error = Some(e.to_string()),
                }
                cx.notify()
            });
        })
        .detach();
    }

    fn replace(&mut self, index: Option<usize>, w: &mut Window, cx: &mut Context<Self>) {
        let Some(hits) = &self.find.hits else {
            return;
        };
        let value = self.find.replacement.read(cx).value().to_string();
        match hits.replace(&self.page, &mut self.changes, &value, index) {
            Ok(n) => {
                if let Some(i) = index.and_then(|i| hits.hits.get(i)) {
                    self.row = i.row;
                    self.col = i.col;
                }
                self.find.hits = None;
                self.discard = false;
                self.error = None;
                self.status = Some(tf!(
                    "已替换 {n} 个字段，暂存后可在表格中撤销。",
                    "{n} fields replaced. You can undo in the table after staging."
                ));
                self.load_fields(w, cx);
            }
            Err(e) => self.error = Some(e.to_string()),
        }
        cx.notify()
    }
    pub(super) fn find_body(&self, cx: &Context<Self>) -> Div {
        let f = &self.find;
        let owner = cx.weak_entity();
        let names = self.page.names.clone();
        let order = self.page.order.clone();
        let scope_index = f.selected;
        let scope = Button::new("find-column")
            .small()
            .w(px(151.))
            .h(px(30.))
            .label(
                scope_index
                    .map(|i| names[i].clone())
                    .unwrap_or_else(|| tr("全部可见列").into()),
            )
            .dropdown_caret(true)
            .disabled(self.busy)
            .dropdown_menu(move |mut menu, _, _| {
                for col in std::iter::once(None).chain(order.iter().copied().map(Some)) {
                    let owner = owner.clone();
                    let title = col
                        .map(|c| names[c].clone())
                        .unwrap_or_else(|| tr("全部可见列").into());
                    menu = menu.item(
                        PopupMenuItem::new(title)
                            .checked(col == scope_index)
                            .on_click(move |_, _, app| {
                                let _ = owner.update(app, |s, cx| {
                                    s.find.selected = col;
                                    s.find.hits = None;
                                    cx.notify()
                                });
                            }),
                    );
                }
                menu.max_h(px(300.)).scrollable(true)
            });
        let mut body = column().flex_1().overflow_hidden().child(
            bar()
                .h(px(58.))
                .child(scope)
                .child(
                    div().flex_1().child(
                        Input::new(&f.query)
                            .aria_label(tr("查找值"))
                            .disabled(self.busy),
                    ),
                )
                .child(
                    chip("find-case")
                        .child(tr("区分大小写"))
                        .when(f.sensitive, |r| r.bg(selected()).text_color(accent()))
                        .on_click(cx.listener(|s, _, _, cx| {
                            if !s.busy {
                                s.find.sensitive = !s.find.sensitive;
                                s.find.hits = None;
                                cx.notify()
                            }
                        })),
                )
                .child(
                    chip("find-exact")
                        .child(tr("完全匹配"))
                        .when(f.exact, |r| r.bg(selected()).text_color(accent()))
                        .on_click(cx.listener(|s, _, _, cx| {
                            if !s.busy {
                                s.find.exact = !s.find.exact;
                                s.find.hits = None;
                                cx.notify()
                            }
                        })),
                )
                .child(
                    chip("find-regex")
                        .child(tr("正则"))
                        .when(f.regex, |r| r.bg(selected()).text_color(accent()))
                        .on_click(cx.listener(|s, _, _, cx| {
                            if !s.busy {
                                s.find.regex = !s.find.regex;
                                s.find.hits = None;
                                cx.notify()
                            }
                        })),
                )
                .child(
                    action_btn("search-records", I::Search, tr("查找"))
                        .disabled(self.busy)
                        .on_click(cx.listener(|s, _, _, cx| s.search(cx))),
                ),
        );
        let can_edit = f
            .hits
            .as_ref()
            .map_or(0, |m| m.hits.iter().filter(|h| h.replaceable).count());
        if self.page.writable {
            body = body.child(
                bar()
                    .h(px(55.))
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&f.replacement).aria_label(tr("替换为"))),
                    )
                    .child(note(tr("支持文本、数值、日期与 JSON 字段")))
                    .child(
                        tool(
                            "replace-all-records",
                            I::ReplaceAll,
                            tf!("全部替换 ({can_edit})", "Replace all ({can_edit})"),
                        )
                        .disabled(can_edit == 0 || f.hits.as_ref().is_some_and(|m| m.truncated))
                        .on_click(cx.listener(|s, _, w, cx| s.replace(None, w, cx))),
                    ),
            );
        }
        let Some(result) = &f.hits else {
            return body.child(div().p_4().child(note(if self.busy {
                tr("正在查找…").into()
            } else {
                tf!(
                    "查找已加载的 {} 条记录，不含标记删除的行和二进制字段。",
                    "Searches the {} loaded records, without rows marked for deletion and binary \
                     columns.",
                    self.page.len()
                )
            })));
        };
        let count = result.hits.len();
        let owner = cx.entity();
        let list = uniform_list("record-find-list", count, move |range, _, app| {
            let s = owner.read(app);
            let Some(hits) = &s.find.hits else {
                return Vec::<Div>::new();
            };
            range
                .filter_map(|i| {
                    let h = hits.hits.get(i)?;
                    let (row_idx, col) = (h.row, h.col);
                    let reveal = owner.clone();
                    let replace = owner.clone();
                    Some(
                        bar()
                            .h(px(41.))
                            .child(
                                note(tf!("第 {} 行", "Row {}", s.page.offset + row_idx + 1))
                                    .w(px(75.)),
                            )
                            .child(
                                div()
                                    .w(px(134.))
                                    .truncate()
                                    .child(s.page.names[col].clone()),
                            )
                            .child(div().truncate().flex_1().child(h.label.clone()))
                            .when(h.replaceable, |r| {
                                r.child(tool(("replace-hit", i), I::Replace, tr("替换")).on_click(
                                    move |_, w, app| {
                                        replace.update(app, |s, cx| s.replace(Some(i), w, cx))
                                    },
                                ))
                            })
                            .child(tool(("reveal-hit", i), I::ArrowRight, tr("查看")).on_click(
                                move |_, w, app| {
                                    reveal.update(app, |s, cx| {
                                        s.find.open = false;
                                        s.col = col;
                                        s.move_to(row_idx, w, cx);
                                    })
                                },
                            )),
                    )
                })
                .collect()
        })
        .size_full();
        body.child(
            bar()
                .h(px(35.))
                .bg(panel())
                .child(note(if result.truncated {
                    tr("仅显示前 10,000 项，请缩小查找范围").into()
                } else {
                    tf!("匹配 {count} 个字段", "{count} matching fields")
                })),
        )
        .child(div().flex_1().overflow_hidden().child(list))
    }
}
