use super::*;
use crate::i18n::{tf, tr};

impl Records {
    fn fields_view(&self, cx: &Context<Self>) -> Div {
        let mut list = column();
        // Only a table with references needs room for the button that picks one.
        let references = self
            .page
            .order
            .iter()
            .any(|&col| self.page.fk(col).is_some());
        for &col in self.page.order.iter() {
            let field = self.page.field(col);
            let name = self.page.names[col].clone();
            let value = &self.page.values(self.row)[col];
            let editing = self.fields.get(&col);
            let dirty = self.changes.contains_key(&(self.row, col));
            let fk = self.page.fk(col).is_some();
            let mut label = column().w(px(195.)).flex_shrink_0().child(
                row()
                    .gap_1()
                    .when(field.is_some_and(|f| f.primary_key), |r| {
                        r.child(glyph(I::KeyRound, 13.).text_color(warning()))
                    })
                    .child(
                        div()
                            .truncate()
                            .font_medium()
                            .when(dirty, |b| b.text_color(accent()))
                            .child(name.clone()),
                    ),
            );
            if let Some(field) = field {
                label = label.child(
                    row()
                        .gap_1()
                        .child(note(field.data_type.clone()).truncate())
                        .when(!dirty && self.page.missing(self.row, col), |r| {
                            r.child(note(tr("必填")).flex_shrink_0().text_color(warning()))
                        }),
                )
            }
            let input = if let Some(input) = editing {
                div().flex_1().child(
                    Input::new(input)
                        .aria_label(name)
                        .disabled(self.busy)
                        .when(dirty, |i| i.border_color(accent())),
                )
            } else {
                let label = if self.page.implicit(self.row, col) {
                    "DEFAULT".into()
                } else {
                    crate::studio::short_value(value)
                };
                div()
                    .flex_1()
                    .text_color(if matches!(value, DbValue::Null) {
                        muted()
                    } else {
                        ink()
                    })
                    .child(label)
            };
            list = list.child(
                row()
                    .px_4()
                    .py_2()
                    .gap_2()
                    .min_h(px(52.))
                    .border_b_1()
                    .border_color(hairline())
                    .when(self.col == col, |r| r.bg(stripe()))
                    .child(label)
                    .child(input)
                    .child(
                        row()
                            .w(px(if references { 99. } else { 64. }))
                            .gap_1()
                            .justify_end()
                            .when(fk && editing.is_some(), |r| {
                                r.child(
                                    icon_btn(("pick-reference", col), I::Link2, tr("从引用表选择"))
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.open_lookup(col, w, cx)
                                        })),
                                )
                            })
                            .when(dirty, |r| {
                                r.child(
                                    icon_btn(("restore-record", col), I::Undo2, tr("恢复字段"))
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.changes.remove(&(s.row, col));
                                            s.load_fields(w, cx);
                                            s.find.hits = None;
                                            s.error = None;
                                            cx.notify()
                                        })),
                                )
                            })
                            .child(
                                icon_btn(("copy-record", col), I::Copy, tr("复制值")).on_click(
                                    cx.listener(move |s, _, _, cx| {
                                        let value =
                                            s.changes.get(&(s.row, col)).cloned().unwrap_or_else(
                                                || s.page.values(s.row)[col].display(),
                                            );
                                        cx.write_to_clipboard(value.into())
                                    }),
                                ),
                            ),
                    ),
            );
        }
        div()
            .flex_1()
            .overflow_hidden()
            .child(list.size_full().overflow_y_scrollbar())
    }
    fn pager(&self, cx: &Context<Self>) -> Div {
        let row = self.row;
        let n = self.page.len();
        let offset = self.page.offset;
        let mut r = bar()
            .child(
                icon_btn("record-first", I::ChevronsLeft, tr("第一条"))
                    .disabled(row == 0)
                    .on_click(cx.listener(|s, _, w, cx| s.move_to(0, w, cx))),
            )
            .child(
                icon_btn("record-back", I::ChevronLeft, tr("上一条"))
                    .disabled(row == 0)
                    .on_click(cx.listener(|s, _, w, cx| s.move_to(s.row.saturating_sub(1), w, cx))),
            )
            .child(div().font_medium().child(format!("{} / {}", row + 1, n)))
            .child(
                icon_btn("record-next", I::ChevronRight, tr("下一条"))
                    .disabled(row + 1 >= n)
                    .on_click(cx.listener(|s, _, w, cx| s.move_to(s.row + 1, w, cx))),
            )
            .child(
                icon_btn("record-last", I::ChevronsRight, tr("最后一条"))
                    .disabled(row + 1 >= n)
                    .on_click(cx.listener(move |s, _, w, cx| s.move_to(n - 1, w, cx))),
            )
            .when(offset > 0, |r| {
                r.child(note(tf!("第 {} 行", "Row {}", offset + row + 1)))
            });
        let deleted = self.page.deleted(row);
        if deleted {
            r = r.child(note(tr("已标记删除")).text_color(danger()));
        } else if row >= self.page.set.rows.len() {
            r = r.child(note(tr("新记录")).text_color(accent()));
        } else if self.page.drafts.edits.contains_key(&(offset + row)) {
            r = r.child(note(tr("已暂存修改")).text_color(accent()));
        }
        r.child(div().flex_1())
            .when(self.page.writable, |r| {
                r.child(
                    tool("record-insert-row", I::Plus, tr("新增记录"))
                        .disabled(self.busy)
                        .on_click(cx.listener(|s, _, w, cx| s.insert_new_row(w, cx))),
                )
                .child(
                    if deleted {
                        tool("record-delete-row", I::Undo2, tr("取消删除记录"))
                    } else {
                        tool("record-delete-row", I::Trash, tr("删除记录"))
                    }
                    .disabled(self.busy)
                    .on_click(cx.listener(|s, _, w, cx| s.delete_current_row(w, cx))),
                )
                .child(separator())
            })
            .child(note(if self.page.writable {
                tr("可编辑")
            } else {
                tr("只读")
            }))
    }
}
impl Render for Records {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = (f32::from(w.viewport_size().width) - 68.).min(838.);
        let height = (f32::from(w.viewport_size().height) - 80.).min(704.);
        let mut body = column()
            .track_focus(&self.focus)
            .w(px(width))
            .h(px(height))
            .overflow_hidden()
            .text_size(px(13.))
            .child(
                bar()
                    .h(px(55.))
                    .child(glyph(I::PanelTopOpen, 17.).text_color(accent()))
                    .child(
                        div()
                            .text_size(px(16.))
                            .font_semibold()
                            .child(tr("记录表单")),
                    )
                    .child(
                        note(
                            self.page
                                .schema
                                .as_ref()
                                .map(|s| s.name.clone())
                                .unwrap_or_else(|| tr("查询结果").into()),
                        )
                        .flex_1()
                        .truncate(),
                    )
                    .when(self.lookup.is_none(), |r| {
                        r.child(
                            tool(
                                "toggle-record-find",
                                if self.find.open {
                                    I::ArrowLeft
                                } else {
                                    I::Search
                                },
                                if self.find.open {
                                    tr("返回表单")
                                } else {
                                    tr("查找与替换")
                                },
                            )
                            .disabled(self.busy)
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.find.open = !s.find.open;
                                if s.find.open {
                                    s.find.focus(w, cx)
                                } else {
                                    w.focus(&s.focus, cx)
                                }
                                s.status = None;
                                s.error = None;
                                cx.notify()
                            })),
                        )
                    })
                    .child(
                        icon_btn("close-record", I::X, tr("关闭  Esc"))
                            .on_click(cx.listener(|s, _, _, cx| s.close(cx))),
                    ),
            );
        if let Some(error) = &self.error {
            body = body.child(
                div()
                    .id("record-error")
                    .flex_shrink_0()
                    .max_h(px(64.))
                    .bg(faint_danger())
                    .px_4()
                    .py_2()
                    .text_color(danger())
                    .overflow_y_scroll()
                    .child(error.clone()),
            );
        } else if let Some(status) = &self.status {
            body = body.child(
                div()
                    .px_4()
                    .py_2()
                    .text_color(accent())
                    .bg(selected())
                    .child(status.clone()),
            );
        }
        if self.lookup.is_some() {
            return body.child(self.lookup_body(cx));
        }
        if self.find.open {
            body = body.child(self.find_body(cx));
        } else {
            body = body.child(self.pager(cx)).child(self.fields_view(cx));
        }
        let mut footer = bar().h(px(56.)).border_b_0().border_t_1();
        if self.discard {
            footer = footer
                .child(
                    note(tf!(
                        "放弃表单中的 {} 处修改？",
                        "Discard the changes in the form ({})?",
                        self.changes.len()
                    ))
                    .text_color(warning()),
                )
                .child(div().flex_1())
                .child(
                    tool("discard-record", I::Trash, tr("放弃修改"))
                        .on_click(cx.listener(|s, _, _, cx| s.dismiss(cx))),
                )
                .child(
                    action_btn("keep-record", I::Pencil, tr("继续编辑")).on_click(cx.listener(
                        |s, _, _, cx| {
                            s.discard = false;
                            cx.notify()
                        },
                    )),
                );
        } else {
            let text = if self.dirty() {
                tf!(
                    "{} 处修改 · 暂存后可在表格中预览并提交",
                    "Changes: {} · preview and commit them in the table after staging",
                    self.changes.len()
                )
            } else if self.find.open {
                // The hints below are about the fields of the form.
                String::new()
            } else if self.page.writable {
                tr(r"输入 NULL 设为空值，输入 \NULL 保存同名文本。").into()
            } else {
                tr("可复制字段值，或在表格中定位当前记录。").into()
            };
            footer = footer
                .child(note(text).flex_1().truncate())
                .child(
                    tool(
                        "cancel-record",
                        I::X,
                        if self.dirty() {
                            tr("取消")
                        } else {
                            tr("关闭")
                        },
                    )
                    .on_click(cx.listener(|s, _, _, cx| s.close(cx))),
                )
                // The search has its own main button until there is something to stage.
                .when(self.dirty() || !self.find.open, |footer| {
                    footer.child(
                        action_btn(
                            "accept-record",
                            if self.dirty() { I::Check } else { I::Table2 },
                            if self.dirty() {
                                tr("暂存到表格")
                            } else {
                                tr("定位到表格")
                            },
                        )
                        .disabled(self.busy)
                        .on_click(cx.listener(|s, _, w, cx| s.accept(w, cx))),
                    )
                });
        }
        body.child(footer)
    }
}
