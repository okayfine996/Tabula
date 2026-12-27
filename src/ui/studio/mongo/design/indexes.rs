//! Browse definitions beside their metadata and review index changes in place.
use gpui_kit::component::checkbox::Checkbox;

use super::*;
use crate::i18n::{tf, tr};

pub(super) struct Form {
    pub(super) name: Entity<InputState>,
    keys: Entity<InputState>,
    ttl: Entity<InputState>,
    options: Entity<EditorState>,
    unique: bool,
    sparse: bool,
}

impl Form {
    fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        Self {
            name: text_input(tr("索引名称"), "", w, cx),
            keys: text_input(tr(r#"有序键，例如 {"region": 1, "amount": -1}"#), "", w, cx),
            ttl: text_input(tr("过期秒数，可留空"), "", w, cx),
            options: editor("{}".into(), w, cx),
            unique: false,
            sparse: false,
        }
    }

    fn proposal(&self, catalog: &Catalog, cx: &App) -> Result<Change> {
        catalog.create_index(
            IndexDraft {
                label: &value(&self.name, cx),
                key: &value(&self.keys, cx),
                unique: self.unique,
                sparse: self.sparse,
                ttl: &value(&self.ttl, cx),
            },
            self.options.read(cx).value().as_str(),
        )
    }
}

impl Studio {
    fn draft_index(&self, form: &Form, cx: &Context<Self>) -> Div {
        let blocked = self.design_locked();
        let check = |id: &'static str, label: &'static str, checked: bool, unique: bool| {
            Checkbox::new(id)
                .small()
                .checked(checked)
                .label(label)
                .disabled(blocked)
                .on_change(cx.listener(move |s, checked, _, cx| {
                    if let Some(f) = &mut s.mongo.design.form {
                        if unique {
                            f.unique = *checked
                        } else {
                            f.sparse = *checked
                        }
                        cx.notify();
                    }
                }))
        };
        // In a narrow pane the keys take a line of their own.
        let (name_width, keys_width) = if self.narrow_pane() {
            (0., 300.)
        } else {
            (166., 0.)
        };
        column()
            .flex_1()
            .min_h_0()
            .child(
                self.page_toolbar()
                    .child(heading(I::Layers, tr("新建索引")))
                    .child(field(&form.name, tr("索引名称"), name_width).min_w(px(150.)))
                    .child(field(&form.keys, tr("有序索引键"), 0.).min_w(px(keys_width))),
            )
            .child(
                self.page_toolbar()
                    .child(check("index-unique", tr("唯一"), form.unique, true))
                    .child(check("index-sparse", tr("稀疏"), form.sparse, false))
                    .child(div().flex_1())
                    .child(row().gap_2().child(caption("TTL")).child(field(
                        &form.ttl,
                        tr("过期秒数"),
                        232.,
                    ))),
            )
            .child(table_header().child(cell(
                0.,
                tr("高级选项 · 可填写 partialFilterExpression、collation、hidden 等"),
            )))
            .child(editor_body(&form.options, tr("高级索引选项"), blocked))
            .child(
                footer()
                    .child(footer_note(if value(&form.ttl, cx).is_empty() {
                        tr("按键顺序建立索引")
                    } else {
                        tr("TTL 会自动删除过期文档")
                    }))
                    .child(
                        tool("index-discard", I::X, tr("取消"))
                            .disabled(self.busy.is_some())
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.back_from_design(w, cx);
                            })),
                    )
                    .child(
                        action_btn("index-check", I::Check, tr("检查索引"))
                            .disabled(blocked)
                            .on_click(cx.listener(|s, _, w, cx| {
                                let d = &s.mongo.design;
                                if let (Some(c), Some(f)) = (&d.catalog, &d.form) {
                                    s.check_design(f.proposal(c, cx), w, cx);
                                }
                            })),
                    ),
            )
    }

    fn index_picker(&self, catalog: &Catalog, compact: bool, cx: &Context<Self>) -> Div {
        let current = self.mongo.design.selected();
        let rows = column()
            .gap_1()
            .p_1()
            .children(catalog.indexes.iter().map(|i| {
                let key = i.name.clone();
                let active = current.is_some_and(|c| c.name == key);
                Button::new(SharedString::from(format!("design-index-{key}")))
                    .small()
                    .ghost()
                    .toggled(active)
                    .selected(active)
                    .h_12()
                    .w_full()
                    .px_2()
                    .disabled(self.busy.is_some())
                    .tooltip(key.clone())
                    .accessibility_label(key.clone())
                    .when(active, |b| b.bg(selected()).text_color(accent()))
                    .child(
                        column()
                            .w_full()
                            .min_w_0()
                            .gap_1()
                            .child(div().font_semibold().truncate().child(key.clone()))
                            .child(caption(i.summary()).truncate()),
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.mongo.design.selected = Some(key.clone());
                        s.mongo.design.expires = None;
                        s.error = None;
                        cx.notify();
                    }))
            }));
        self.list_pane(if compact { 192. } else { 240. })
            .child(
                table_header()
                    .px_2()
                    .child(cell(
                        0.,
                        tf!("{} 个索引", "Indexes: {}", catalog.indexes.len()),
                    ))
                    .child(
                        icon_btn("index-new", I::Plus, tr("新建索引…"))
                            .disabled(self.design_locked())
                            .on_click(cx.listener(|s, _, w, cx| {
                                let form = Form::new(w, cx);
                                w.focus(form.name.read(cx).presentation().focus_handle(), cx);
                                s.mongo.design.form = Some(form);
                                s.mongo.design.expires = None;
                                s.message = None;
                                s.error = None;
                                cx.notify();
                            })),
                    ),
            )
            .child(scroll_body(rows))
    }

    fn propose_index(&mut self, action: IndexAction<'_>, w: &mut Window, cx: &mut Context<Self>) {
        let d = &self.mongo.design;
        if let (Some(c), Some(i)) = (&d.catalog, d.selected()) {
            self.check_design(c.alter_index(&i.name, action), w, cx);
        }
    }

    fn index_actions(&self, index: &Index, cx: &Context<Self>) -> Div {
        let locked = self.design_locked() || index.protected();
        if let Some(input) = &self.mongo.design.expires {
            return toolbar()
                .child(caption(tr("TTL 秒数")))
                .child(field(input, tr("修改过期秒数"), 0.))
                .child(
                    tool("index-ttl-back", I::X, tr("取消")).on_click(cx.listener(
                        |s, _, w, cx| {
                            s.back_from_design(w, cx);
                        },
                    )),
                )
                .child(
                    action_btn("index-ttl-check", I::Check, tr("检查"))
                        .disabled(locked)
                        .on_click(cx.listener(|s, _, w, cx| {
                            if let Some(input) = &s.mongo.design.expires {
                                let text = value(input, cx);
                                s.propose_index(IndexAction::Expiration(&text), w, cx);
                            }
                        })),
                );
        }
        let visibility = if index.hidden() {
            tr("显示…")
        } else {
            tr("隐藏…")
        };
        toolbar()
            .gap_1()
            .child(cell(0., index.name.clone()).font_medium())
            .child(
                tool("index-visibility", I::Eye, visibility)
                    .disabled(locked)
                    .on_click(
                        cx.listener(|s, _, w, cx| s.propose_index(IndexAction::Visibility, w, cx)),
                    ),
            )
            .child(
                tool("index-ttl", I::Clock, "TTL…")
                    .disabled(locked || !index.ttl_capable())
                    .on_click(cx.listener(|s, _, w, cx| {
                        let ttl = s
                            .mongo
                            .design
                            .selected()
                            .and_then(|i| i.spec.get("expireAfterSeconds"))
                            .map(ToString::to_string)
                            .unwrap_or_default();
                        let input = text_input(tr("0 至 2147483647"), &ttl, w, cx);
                        w.focus(input.read(cx).presentation().focus_handle(), cx);
                        s.mongo.design.expires = Some(input);
                        cx.notify();
                    })),
            )
            .child(
                icon_btn("index-drop", I::Trash, tr("删除索引…"))
                    .disabled(locked)
                    .on_click(cx.listener(|s, _, w, cx| s.propose_index(IndexAction::Drop, w, cx))),
            )
    }

    pub(super) fn index_design(
        &mut self,
        catalog: &Catalog,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if let Some(f) = &self.mongo.design.form {
            return self.draft_index(f, cx);
        }
        let list = self.index_picker(catalog, compact, cx);
        let mut row = self.split_panes().child(list);
        if let Some(index) = self.mongo.design.selected() {
            let actions = self.index_actions(index, cx);
            let text = editor_json(&index.spec);
            let body = match text {
                Ok(json) => self.sql_preview(&json, w, cx),
                Err(err) => blank(I::Layers, tr("无法显示索引"), &err.to_string()),
            };
            row = row.child(
                column()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .child(actions)
                    .child(body),
            )
        } else {
            row = row.child(blank(
                I::Layers,
                tr("暂无索引"),
                tr("使用列表上方的加号新建索引。"),
            ));
        }
        row
    }
}
