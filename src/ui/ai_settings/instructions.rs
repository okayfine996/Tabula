//! Persistent guidance is explicitly entered here. Opening a database never scans its folder.
use super::*;
use crate::config::ai::instructions::{self, Audience, Instruction, MAX_BYTES, Scope};

pub(super) struct Editor {
    scope: Scope,
    original: Option<Instruction>,
    audience: Audience,
    text: Entity<TextareaState>,
    removing: bool,
}

impl AiPanel {
    fn instruction_title(&self, scope: &Scope) -> String {
        match scope {
            Scope::Personal => tr("个人指令").to_owned(),
            Scope::Database(key) => self.sharing.title(key),
        }
    }

    fn edit_instruction(&mut self, scope: Scope, w: &mut Window, cx: &mut Context<Self>) {
        let original = self.saved.instructions.get(&scope).cloned();
        let audience = original
            .as_ref()
            .map(|item| item.audience)
            .unwrap_or_default();
        let text = cx.new(|cx| TextareaState::new(w, cx));
        text.update(cx, |field, cx| {
            field.set_placeholder(
                by_locale(
                    "例如，使用大写 SQL 关键字，优先列出明确的列名。",
                    "For example, capitalize SQL keywords and list columns explicitly.",
                ),
                w,
                cx,
            );
            field.set_value(
                original.as_ref().map_or("", Instruction::text).to_owned(),
                w,
                cx,
            );
            field.focus(w, cx);
        });
        cx.subscribe(&text, |s, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                if let Some(form) = &mut s.instruction_form {
                    form.removing = false;
                }
                s.problem = None;
                cx.notify();
            }
        })
        .detach();
        self.problem = None;
        self.instruction_form = Some(Editor {
            scope,
            original,
            audience,
            text,
            removing: false,
        });
        cx.notify();
    }

    pub(super) fn close_instructions(&mut self, w: &mut Window, cx: &mut App) {
        self.instruction_form = None;
        self.problem = None;
        w.focus(&self.focus, cx);
    }

    fn write_instruction(&mut self, remove: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.instruction_form else {
            return;
        };
        if remove && !form.removing {
            form.removing = true;
            cx.notify();
            return;
        }
        let original = form.original.clone();
        let scope = form.scope.clone();
        let change = if remove {
            None
        } else {
            let text = form.text.read(cx).value().to_string();
            match Instruction::new(form.audience, text) {
                Ok(item) => Some(item),
                Err(error) => {
                    self.fail(Spot::Page, error_text(&error), cx);
                    return;
                }
            }
        };
        self.persist(
            move || instructions::save(&scope, original.as_ref(), change.as_ref()),
            Some(w.window_handle()),
            cx,
        );
    }

    fn instruction_editor(&self, form: &Editor, cx: &Context<Self>) -> Div {
        let destination = self.choice_menu(
            "ai-instruction-audience",
            tr("应用于"),
            form.audience,
            [Audience::Agent, Audience::Inline, Audience::Both]
                .map(|value| (value, value.name().to_owned())),
            |value, panel, cx| {
                if let Some(form) = &mut panel.instruction_form {
                    form.audience = value;
                    form.removing = false;
                    cx.notify();
                }
            },
            cx,
        );
        let remove = form.original.as_ref().map(|_| {
            let label = if form.removing {
                tr("确认移除")
            } else {
                tr("移除")
            };
            tool("ai-instruction-remove", I::Trash, label)
                .disabled(self.writing)
                .when(form.removing, |button| button.text_color(danger()))
                .on_click(cx.listener(|s, _, w, cx| s.write_instruction(true, w, cx)))
        });
        let help = match form.scope {
            Scope::Personal => by_locale(
                "适用于所有数据库，包括 Tabula Agent 的仅对话模式。",
                "Applies across databases, including chat-only threads in Tabula Agent.",
            ),
            Scope::Database(_) => by_locale(
                "仅对这个连接、账号、数据库和环境生效。仅对话模式不发送数据库指令。",
                "Only for this connection, account, database and environment. Chat-only threads \
                 omit database instructions.",
            ),
        };
        let bytes = form.text.read(cx).value().len();
        let limit = tf!("{bytes} / {MAX_BYTES} 字节", "{bytes} / {MAX_BYTES} bytes");
        column()
            .gap_2()
            .child(section_header(self.instruction_title(&form.scope)))
            .child(setting_item(tr("应用于"), help, None, destination))
            .child(
                Textarea::new(&form.text)
                    .disabled(self.writing)
                    .h(rems(9.))
                    .aria_label(tr("常驻指令内容")),
            )
            .child(
                row()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .text_color(muted())
                    .child(div().flex_1().min_w_0().child(by_locale(
                        "指令保存在本机，会随请求发给所选模型。请勿填写密码、密钥或敏感数据。",
                        "Stored locally and sent to the selected models with each request. Keep \
                         passwords, API keys and sensitive data out.",
                    )))
                    .child(
                        div()
                            .flex_shrink_0()
                            .when(bytes > MAX_BYTES, |d| d.text_color(danger()))
                            .child(limit),
                    ),
            )
            .child(
                row()
                    .mt_2()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .children(remove)
                    .child(div().flex_1())
                    .child(
                        tool("ai-instruction-cancel", I::ArrowLeft, tr("取消"))
                            .disabled(self.writing)
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.close_instructions(w, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        action_btn("ai-instruction-save", I::Check, tr("保存指令"))
                            .disabled(self.writing)
                            .on_click(cx.listener(|s, _, w, cx| s.write_instruction(false, w, cx))),
                    ),
            )
    }

    fn instruction_row(&self, scope: Scope, cx: &Context<Self>) -> Div {
        let name = self.instruction_title(&scope);
        let id = match &scope {
            Scope::Personal => "ai-instruction-personal".to_owned(),
            Scope::Database(key) => format!("ai-instruction-database-{key}"),
        };
        let (label, detail) = match self.saved.instructions.get(&scope) {
            Some(item) => (tr("编辑"), item.audience.name()),
            None => (tr("添加"), tr("未设置")),
        };
        let hint = format!("{label} · {name}");
        setting_item(
            name,
            detail,
            None,
            setting_button(SharedString::from(id), label)
                .accessibility_label(hint)
                .disabled(self.writing)
                .on_click(cx.listener(move |s, _, w, cx| s.edit_instruction(scope.clone(), w, cx))),
        )
    }

    pub(super) fn instruction_list(&self, cx: &Context<Self>) -> Div {
        if let Some(form) = &self.instruction_form {
            return self.instruction_editor(form, cx);
        }
        let selected = self.sharing.current.clone().map(Scope::Database);
        let others = self.saved.instructions.keys().filter(|scope| {
            matches!(scope, Scope::Database(_)) && Some(*scope) != selected.as_ref()
        });
        column()
            .child(div().text_sm().text_color(muted()).child(by_locale(
                "可以指定回答语言、SQL 风格或业务约定。数据库指令优先于个人指令。外部 Agent \
                 和自动生成标题时不会附加这些指令。",
                "Set response language, SQL style or business conventions. Database instructions \
                 take precedence over personal ones. External agents and automatic titles omit \
                 these instructions.",
            )))
            .child(self.instruction_row(Scope::Personal, cx))
            .child(section_header(tr("当前数据库")).mt_4())
            .map(|list| match selected.as_ref() {
                Some(scope) => list.child(self.instruction_row(scope.clone(), cx)),
                None => list.child(
                    div()
                        .mt_2()
                        .text_sm()
                        .text_color(muted())
                        .child(tr("连接数据库后可单独设置指令")),
                ),
            })
            .when(others.clone().next().is_some(), |list| {
                list.child(section_header(tr("其他数据库")).mt_4())
                    .children(others.map(|scope| self.instruction_row(scope.clone(), cx)))
            })
    }
}
