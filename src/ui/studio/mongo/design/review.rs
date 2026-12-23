//! Confirmation retains an immutable command and collection fingerprint.
use super::*;
use crate::i18n::{tf, tr};

pub(super) enum Detail {
    Preview {
        title: &'static str,
        sample: Rc<Sample>,
    },
    Review(Rc<Change>),
}

impl Studio {
    pub(super) fn check_design(
        &mut self,
        proposal: Result<Change>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        match proposal {
            Ok(change) => {
                self.mongo.design.detail = Some(Detail::Review(Rc::new(change)));
                w.focus(&self.focus, cx);
                self.message = None;
                self.error = None;
            }
            Err(err) => self.error = Some(format!("{err:#}")),
        }
        cx.notify();
    }

    pub(super) fn sample_design(
        &mut self,
        validation: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        let d = &self.mongo.design;
        let db = self.source();
        let (title, name, text) = if validation {
            let Some(form) = &d.rule else { return };
            (
                tr("不符合规则的文档"),
                d.name.clone(),
                form.editor.read(cx).value().to_string(),
            )
        } else {
            let Some(v) = &d.view else { return };
            (
                tr("视图预览"),
                v.source.clone(),
                v.editor.read(cx).value().to_string(),
            )
        };
        w.focus(&self.focus, cx);
        self.run(
            tr("读取样本"),
            move |cancel| async move {
                if validation {
                    validation_preview(&db, &name, &text, &cancel).await
                } else {
                    sample_pipeline(&db, &name, view_pipeline(&text)?, &cancel).await
                }
            },
            move |s, sample, cx| {
                s.mongo.design.detail = Some(Detail::Preview {
                    title,
                    sample: Rc::new(sample),
                });
                cx.notify();
            },
            cx,
        );
    }

    pub(in crate::ui::studio) fn back_from_design(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.busy.is_some() {
            return false;
        }
        let d = &mut self.mongo.design;
        if d.detail.take().is_none() {
            if d.tab != Tab::Index {
                return false;
            }
            if d.expires.take().is_none() && d.form.take().is_none() {
                return false;
            }
        }
        self.error = None;
        w.focus(&self.focus, cx);
        cx.notify();
        true
    }

    fn apply_design(&mut self, cx: &mut Context<Self>) {
        if self.design_locked() || self.page != Page::MongoDesign {
            return;
        }
        let Some(Detail::Review(change)) = &self.mongo.design.detail else {
            return;
        };
        let plan = change.as_ref().clone();
        let db = self.source();
        let readonly = self.active.config.read_only;
        let label = plan.title;
        let effect = plan.effect.clone();
        self.writing = true;
        self.run(
            label,
            move |cancel| async move { plan.apply(&db, readonly, &cancel).await },
            move |s, (), cx| {
                let d = &s.mongo.design;
                let mut name = d.name.clone();
                let tab = d.tab;
                let mut selected = d.selected.clone();
                let applied = tf!("已{label}", "Done: {label}");
                match effect {
                    Effect::View(target) => {
                        s.views.insert(target.clone());
                        name = target;
                        s.documents.remove_view(&name);
                    }
                    Effect::DropView => {
                        s.views.remove(&name);
                        s.objects.retain(|n| n != &name);
                        s.documents.remove_view(&name);
                        if s.mongo.q.collection == name {
                            s.mongo.q.collection.clear();
                        }
                        name = s.objects.first().cloned().unwrap_or_default();
                        s.table = name.clone();
                    }
                    Effect::Index => {
                        if let Some(form) = &d.form {
                            selected = Some(value(&form.name, cx));
                        }
                    }
                    Effect::Validator => (),
                }
                s.mongo.design = Designer::new(name.clone(), tab);
                s.mongo.design.selected = selected;
                if name.is_empty() {
                    s.message = Some(applied);
                    let _ = s.owner.update(cx, |ws, cx| ws.reload_catalog(false, cx));
                } else {
                    s.data_changed(&name, cx);
                    s.read_design(Some(applied), cx);
                }
                cx.notify();
            },
            cx,
        )
    }

    pub(super) fn design_detail(&mut self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let d = &self.mongo.design;
        let busy = self.busy.is_some();
        let readonly = self.active.config.read_only;
        let mut bar = toolbar()
            .child(
                tool("design-back", I::ArrowLeft, tr("返回设计"))
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.back_from_design(w, cx);
                    })),
            )
            .child(separator());
        let Some(detail) = &d.detail else {
            return div();
        };
        match detail {
            Detail::Preview { sample, title } => {
                let sample = sample.clone();
                let copy = sample.clone();
                bar = bar
                    .child(heading(I::Eye, *title))
                    .child(div().flex_1())
                    .child(caption(tf!(
                        "{} 条{}",
                        "{} {}",
                        sample.count,
                        if sample.more { tr(" · 已截取") } else { "" }
                    )))
                    .child(
                        icon_btn("design-copy-sample", I::Copy, tr("复制样本")).on_click(
                            cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(copy.json.clone().into())
                            }),
                        ),
                    );
                let body = if sample.count == 0 {
                    blank(
                        I::Check,
                        tr("没有匹配的文档"),
                        tr("本次查询未返回任何文档。"),
                    )
                } else {
                    self.sql_preview(&sample.json, w, cx)
                };
                column()
                    .size_full()
                    .child(bar)
                    .child(body)
                    .child(table_header().child(caption(tr("只读样本 · 最多 20 条或 1 MiB"))))
            }
            Detail::Review(plan) => {
                let plan = plan.clone();
                let copy = plan.clone();
                let caution = plan.warning;
                bar = bar
                    .child(heading(I::Braces, plan.title))
                    .child(cell(0., d.name.clone()).text_color(muted()))
                    .child(
                        icon_btn("design-copy-command", I::Copy, tr("复制命令")).on_click(
                            cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(copy.command.clone().into())
                            }),
                        ),
                    );
                column()
                    .size_full()
                    .child(bar)
                    .when_some(caution, |r, message| {
                        r.child(
                            div()
                                .px_4()
                                .py_2()
                                .flex_shrink_0()
                                .bg(panel())
                                .child(caption(message).text_color(warning())),
                        )
                    })
                    .child(self.sql_preview(&plan.command, w, cx))
                    .child(
                        footer()
                            .child(
                                caption(if readonly {
                                    tr("只读连接")
                                } else {
                                    tr("提交前将重新核对当前定义")
                                })
                                .truncate(),
                            )
                            .child(div().flex_1())
                            .child(
                                action_btn(
                                    "design-apply",
                                    I::Check,
                                    tf!("确认{}", "Confirm: {}", plan.title),
                                )
                                .when(caution.is_some(), |b| b.danger())
                                .disabled(busy || readonly)
                                .on_click(cx.listener(
                                    |s, _, w, cx| {
                                        w.focus(&s.focus, cx);
                                        s.apply_design(cx)
                                    },
                                )),
                            ),
                    )
            }
        }
    }
}
