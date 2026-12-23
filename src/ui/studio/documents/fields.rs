//! Per-field editing shares the same version check as document replacement.
use anyhow::{Result, ensure};

use super::*;
use crate::{
    i18n::{tf, tr},
    studio::mongo::{FieldChange, FieldPath},
};

enum Target {
    Path(FieldPath),
    New(Entity<InputState>),
}

pub(super) struct Draft {
    target: Target,
    before: Option<Entity<EditorState>>,
    editor: Entity<EditorState>,
    removing: bool,
    previous: Option<FocusHandle>,
}

fn json_editor(text: &str, w: &mut Window, cx: &mut Context<Studio>) -> Entity<EditorState> {
    cx.new(|cx| {
        EditorState::new(w, cx)
            .language("json")
            .default_value(text.to_owned())
    })
}

impl Draft {
    fn prepare(&self, docs: &Documents, remove: bool, cx: &App) -> Result<Mutation> {
        let doc = docs.current().context(tr("请选择一个文档"))?;
        let path = match &self.target {
            Target::Path(p) => p.clone(),
            Target::New(input) => {
                let name = input.read(cx).value().to_string();
                ensure!(
                    !name.trim().is_empty()
                        && name.len() <= 512
                        && name.chars().all(|c| !c.is_control()),
                    tr("请输入 1 至 512 字节的可见字段名")
                );
                ensure!(
                    !doc.contains_key(&name),
                    tr("文档已有同名字段，请在表格或树形视图中编辑")
                );
                FieldPath::root(&name)
            }
        };
        let text = self.editor.read(cx).value().to_string();
        path.prepare(
            &docs.name,
            doc,
            if remove {
                FieldChange::Remove
            } else {
                FieldChange::Set(&text)
            },
        )
    }

    fn focus(&self, w: &mut Window, cx: &mut Context<Studio>) {
        match &self.target {
            Target::New(name) => w.focus(name.read(cx).presentation().focus_handle(), cx),
            Target::Path(_) => w.focus(self.editor.read(cx).presentation().focus_handle(), cx),
        }
    }
}

impl Studio {
    pub(super) fn document_locked(&self) -> bool {
        self.active.config.read_only
            || self.views.contains(&self.documents.name)
            || self.busy.is_some()
    }

    pub(super) fn edit_field(
        &mut self,
        row: usize,
        selector: &FieldPath,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.document_locked() || self.documents.drafting() || selector.protected() {
            return;
        }
        let Some(doc) = self.documents.batch.as_ref().and_then(|b| b.docs.get(row)) else {
            return;
        };
        let text = match selector.editor(doc) {
            Ok(initial) => initial,
            Err(e) => {
                self.error = Some(format!("{e:#}"));
                cx.notify();
                return;
            }
        };
        if self.documents.selected != row {
            self.documents.select(row);
        }
        self.open_field(Target::Path(selector.clone()), text, w, cx);
    }

    pub(super) fn add_field(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.document_locked() || self.documents.drafting() || self.documents.current().is_none()
        {
            return;
        }
        let input = text_input(tr("顶层字段名，点号作为键名的一部分"), "", w, cx);
        self.open_field(Target::New(input), None, w, cx);
    }

    fn open_field(
        &mut self,
        target: Target,
        initial: Option<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let draft = Draft {
            target,
            previous: w.focused(cx),
            removing: false,
            before: initial.as_deref().map(|text| json_editor(text, w, cx)),
            editor: json_editor(initial.as_deref().unwrap_or_default(), w, cx),
        };
        self.message = None;
        self.error = None;
        draft.focus(w, cx);
        self.documents.field = Some(draft);
        cx.notify();
    }

    pub(in crate::ui::studio) fn cancel_field(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.busy.is_some() {
            return false;
        }
        let Some(f) = self.documents.field.take() else {
            return false;
        };
        self.documents.pending = None;
        self.error = None;
        w.focus(f.previous.as_ref().unwrap_or(&self.focus), cx);
        cx.notify();
        true
    }

    fn preview_field(&mut self, remove: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.document_locked() || self.documents.pending.is_some() {
            return;
        }
        let Some(f) = &self.documents.field else {
            return;
        };
        match f.prepare(&self.documents, remove, cx) {
            Err(e) => self.error = Some(format!("{e:#}")),
            Ok(m) => {
                if let Some(f) = &mut self.documents.field {
                    f.removing = remove;
                }
                self.error = None;
                self.documents.pending = Some(m);
                w.focus(&self.focus, cx);
            }
        }
        cx.notify();
    }

    fn field_footer(&self, f: &Draft, confirm: bool, cx: &Context<Self>) -> Div {
        let busy = self.busy.is_some();
        let remove = f.removing;
        footer()
            .child(
                caption(if confirm {
                    tr("原文档变化时将取消写入")
                } else {
                    tr("支持扩展 JSON · 字符串需双引号")
                })
                .min_w_0()
                .truncate(),
            )
            .child(div().flex_1())
            .when(!confirm && f.before.is_some(), |r| {
                r.child(
                    tool("doc-remove-field", I::Trash, tr("移除…"))
                        .text_color(danger())
                        .disabled(self.document_locked())
                        .on_click(cx.listener(|s, _, w, cx| s.preview_field(true, w, cx))),
                )
            })
            .child(
                tool("doc-cancel-field", I::X, tr("取消"))
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.cancel_field(w, cx);
                    })),
            )
            .when(confirm, |r| {
                r.child(
                    tool("doc-back-field", I::ArrowLeft, tr("继续编辑"))
                        .disabled(busy)
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.documents.pending = None;
                            s.error = None;
                            if let Some(draft) = &mut s.documents.field {
                                draft.removing = false;
                                draft.focus(w, cx);
                            }
                            cx.notify();
                        })),
                )
            })
            .child(
                action_btn(
                    "doc-save-field",
                    if remove { I::Trash } else { I::Check },
                    if remove {
                        tr("确认移除")
                    } else if confirm {
                        tr("确认写入")
                    } else {
                        tr("预览更改")
                    },
                )
                .when(remove, |b| b.danger())
                .disabled(self.document_locked())
                .on_click(cx.listener(move |s, _, w, cx| {
                    if confirm {
                        w.focus(&s.focus, cx);
                        s.apply_document(cx)
                    } else {
                        s.preview_field(false, w, cx)
                    }
                })),
            )
    }

    pub(super) fn field_body(&self, f: &Draft, cx: &Context<Self>) -> Div {
        let d = &self.documents;
        let confirm = d.pending.is_some();
        let title = if confirm {
            tr("核对更改")
        } else if f.before.is_none() {
            tr("添加字段")
        } else {
            tr("编辑字段")
        };
        let mut bar = toolbar()
            .child(heading(I::Braces, title))
            .child(separator())
            .child(
                caption(tf!(
                    "{} · 文档 {}",
                    "{} · document {}",
                    d.name,
                    d.offset + d.selected + 1
                ))
                .max_w(rems(13.))
                .truncate(),
            );
        bar = match &f.target {
            Target::Path(p) => bar.child(cell(0., p.label()).font_semibold()),
            Target::New(state) => bar.child(
                div().flex_1().min_w_0().child(
                    Input::new(state)
                        .small()
                        .aria_label(tr("新增字段名"))
                        .disabled(confirm),
                ),
            ),
        };
        let before = field_panel(tr("原值"), f.before.as_ref(), true, tr("该文档缺少此字段"));
        let after = field_panel(
            if confirm {
                tr("更改后")
            } else {
                tr("新值")
            },
            (!f.removing).then_some(&f.editor),
            confirm,
            tr("将移除此字段或数组元素"),
        );
        column()
            .size_full()
            .child(bar)
            .child(
                row()
                    .flex_1()
                    .min_h_0()
                    .child(before.border_r_1().border_color(line()))
                    .child(after),
            )
            .child(self.field_footer(f, confirm, cx))
    }
}

fn field_panel(
    label: &'static str,
    editor: Option<&Entity<EditorState>>,
    readonly: bool,
    empty: &'static str,
) -> Div {
    let panel = column().h_full().min_w_0().flex_1().child(
        table_header()
            .child(div().font_semibold().text_color(ink()).child(label))
            .when(readonly && editor.is_some(), |h| {
                h.child(caption(tr("只读")))
            }),
    );
    if let Some(editor) = editor {
        panel.child(
            div().flex_1().min_h_0().p_2().child(
                Editor::new(editor)
                    .readonly(readonly)
                    .appearance(false)
                    .bordered(false)
                    .h(relative(1.))
                    .text_sm()
                    .line_height(relative(1.5))
                    .aria_label(label),
            ),
        )
    } else {
        panel.child(div().flex_1().flex().items_center().justify_center().child(
            caption(empty).text_color(if label == tr("原值") {
                muted()
            } else {
                danger()
            }),
        ))
    }
}
