//! PostgreSQL policy management stays attached to the selected table and
//! role. Table-level changes and editing an individual policy are distinct.
use std::slice::from_ref;

use gpui_kit::component::Selectable as _;

use super::{
    super::mongo::{field, value},
    *,
};
use crate::{
    i18n::{list_separator, tf, tr},
    studio::access::policy::{
        Action as Change, Command, Condition, Policy, Review, Security, Test,
    },
};

pub(super) struct Panel {
    table: Security,
    form: Option<Form>,
    review: Option<Review>,
    previous: Option<FocusHandle>,
    start: usize,
}

impl Panel {
    pub(super) fn drafting(&self) -> bool {
        self.form.is_some() || self.review.is_some()
    }
}

struct Form {
    replacing: Option<usize>,
    name: Entity<InputState>,
    value: Entity<InputState>,
    command: Command,
    test: Test,
    restrictive: bool,
    column: String,
}

impl Form {
    fn action(&self, cx: &App) -> Change {
        let condition = Condition {
            column: self.column.clone(),
            test: self.test,
            value: if self.test.needs_value() {
                value(&self.value, cx)
            } else {
                String::new()
            },
        };
        if let Some(index) = self.replacing {
            Change::Replace { index, condition }
        } else {
            Change::Create {
                name: value(&self.name, cx),
                command: self.command,
                restrictive: self.restrictive,
                condition,
            }
        }
    }
}

impl Studio {
    pub(super) fn open_policies(&mut self, table: String, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.access.drafting() {
            return;
        }
        let Some(role) = self.access.person().cloned() else {
            return;
        };
        let previous = w.focused(cx);
        w.focus(&self.focus, cx);
        let db = self.source();
        self.run(
            tr("读取行级安全策略"),
            move |cancel| async move { Security::load(&db, role, table, &cancel).await },
            move |studio, data, _| {
                studio.access.policy = Some(Panel {
                    table: data,
                    form: None,
                    review: None,
                    previous,
                    start: 0,
                })
            },
            cx,
        );
    }

    pub(super) fn back_from_policy(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.busy.is_some() {
            return false;
        }
        let Some(panel) = &mut self.access.policy else {
            return false;
        };
        if panel.review.take().is_some() || panel.form.take().is_some() {
            if let Some(form) = &panel.form
                && form.replacing.is_none()
            {
                w.focus(form.name.read(cx).presentation().focus_handle(), cx);
            } else {
                w.focus(&self.focus, cx);
            }
        } else {
            w.focus(panel.previous.as_ref().unwrap_or(&self.focus), cx);
            self.access.policy = None;
        }
        self.error = None;
        self.message = None;
        cx.notify();
        true
    }

    fn policy_locked(&self) -> bool {
        self.busy.is_some() || self.active.config.read_only
    }

    fn start_policy(&mut self, index: Option<usize>, w: &mut Window, cx: &mut Context<Self>) {
        if self.policy_locked() {
            return;
        }
        let Some(panel) = &mut self.access.policy else {
            return;
        };
        let mut form = Form {
            replacing: index,
            name: text_input(tr("策略名称"), "", w, cx),
            value: text_input(tr("比较值，不需要 SQL 引号"), "", w, cx),
            command: Command::Read,
            restrictive: false,
            test: Test::CurrentUser,
            column: String::new(),
        };
        if let Some(idx) = index {
            let Some(old) = panel.table.policies.get(idx) else {
                return;
            };
            form.command = old.command;
            form.restrictive = old.restrictive;
            w.focus(&self.focus, cx);
        } else {
            w.focus(form.name.read(cx).presentation().focus_handle(), cx);
        }
        panel.form = Some(form);
        self.error = None;
        self.message = None;
        cx.notify();
    }

    fn edit_policy(&mut self, f: impl FnOnce(&mut Form)) {
        if let Some(form) = self.access.policy.as_mut().and_then(|p| p.form.as_mut()) {
            f(form);
        }
    }

    fn review_policy(&mut self, change: Change, w: &mut Window, cx: &mut Context<Self>) {
        if self.policy_locked() {
            return;
        }
        let db = self.source();
        let Some(panel) = &mut self.access.policy else {
            return;
        };
        self.message = None;
        match panel.table.review(&db, change) {
            Ok(review) => {
                panel.review = Some(review);
                self.error = None;
                w.focus(&self.focus, cx);
            }
            Err(e) => self.error = Some(e.to_string()),
        }
        cx.notify();
    }

    fn refresh_policies(&mut self, apply: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || apply && self.policy_locked() {
            return;
        }
        let Some(panel) = &self.access.policy else {
            return;
        };
        let role = panel.table.role.clone();
        let name = panel.table.table.clone();
        let review = panel.review.clone();
        if apply != review.is_some() {
            return;
        }
        let db = self.source();
        let readonly = self.active.config.read_only;
        self.writing = apply;
        w.focus(&self.focus, cx);
        self.run(
            if apply {
                tr("核对并提交策略变更")
            } else {
                tr("刷新行安全策略")
            },
            move |cancel| async move {
                if let Some(review) = review {
                    review.apply(&db, readonly, &cancel).await?;
                }
                Security::load(&db, role, name, &cancel)
                    .await
                    .with_context(|| {
                        if apply {
                            tr("变更已提交，请重新载入策略")
                        } else {
                            tr("读取策略失败")
                        }
                    })
            },
            move |studio, table, _| {
                if let Some(panel) = &mut studio.access.policy {
                    panel.table = table;
                    panel.review = None;
                    panel.form = None;
                    panel.start = 0;
                    if apply {
                        studio.message = Some(tr("已提交行安全变更并刷新策略").into());
                    }
                }
            },
            cx,
        );
    }

    fn policy_back(&self, cx: &Context<Self>) -> Button {
        tool("policy-cancel", I::ArrowLeft, tr("返回"))
            .disabled(self.busy.is_some())
            .on_click(cx.listener(|s, _, w, cx| {
                s.back_from_policy(w, cx);
            }))
    }

    fn policy_review_body(
        &mut self,
        review: Review,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let label = review.action.label();
        let head = toolbar().child(heading(I::ShieldCheck, label));
        let actions = footer()
            .child(self.policy_back(cx))
            .child(div().flex_1())
            .child(
                action_btn(
                    "policy-commit",
                    I::Check,
                    tf!("确认{label}", "Confirm: {label}"),
                )
                .when(
                    matches!(
                        review.action,
                        Change::Remove(_) | Change::Release | Change::Disable
                    ),
                    |button| button.danger(),
                )
                .disabled(self.policy_locked())
                .on_click(cx.listener(|s, _, w, cx| s.refresh_policies(true, w, cx))),
            );
        column()
            .size_full()
            .child(head)
            .child(
                caption(review.action.explanation())
                    .text_color(warning())
                    .px_4()
                    .py_3()
                    .flex_shrink_0(),
            )
            .child(self.sql_preview(review.sql(), w, cx))
            .child(actions)
    }

    fn policy_form(&self, table: &Security, form: &Form, cx: &Context<Self>) -> Div {
        let head = toolbar()
            .child(heading(
                I::Shield,
                if form.replacing.is_some() {
                    tr("替换行条件")
                } else {
                    tr("新建行安全策略")
                },
            ))
            .child(caption(format!("{}  ·  {}", table.table, table.role.name)).truncate());
        let narrow = self.narrow_pane();
        let mut content = section().gap_3();
        if let Some(policy) = form.replacing.and_then(|idx| table.policies.get(idx)) {
            content = content
                .child(heading(I::Pencil, policy.name.clone()))
                .child(caption(tr("原条件会被完整替换。")))
                .child(expressions(policy));
        } else {
            content = content
                .child(
                    row()
                        .gap_2()
                        .child(caption(tr("策略名称")).w_20())
                        .child(field(&form.name, tr("策略名称"), 0.)),
                )
                .child(
                    row()
                        .gap_2()
                        .child(caption(tr("命令")).w_20())
                        .child(choice(
                            "policy-command",
                            if narrow { 130. } else { 139. },
                            form.command.label(),
                            Command::ALL.iter().map(|v| v.label().into()).collect(),
                            cx,
                            |s, i, _, _| {
                                if let Some(cmd) = Command::ALL.get(i) {
                                    s.edit_policy(|f| f.command = *cmd);
                                }
                            },
                        ))
                        .child(choice(
                            "policy-mode",
                            if narrow { 150. } else { 158. },
                            if form.restrictive {
                                tr("限制 · AND")
                            } else {
                                tr("允许 · OR")
                            },
                            vec![tr("允许 · OR").into(), tr("限制 · AND").into()],
                            cx,
                            |s, i, _, _| s.edit_policy(|f| f.restrictive = i == 1),
                        )),
                );
        }
        let columns = table.columns.clone();
        let selected = if form.column.is_empty() {
            tr("选择列…")
        } else {
            &form.column
        };
        let subject = choice(
            "policy-column",
            if narrow { 296. } else { 215. },
            selected.to_owned(),
            columns.clone(),
            cx,
            move |s, i, _, _| {
                if let Some(column) = columns.get(i) {
                    s.edit_policy(|f| f.column = column.clone());
                }
            },
        );
        let test = choice(
            "policy-test",
            if narrow { 296. } else { 169. },
            form.test.label(),
            Test::ALL.iter().map(|v| v.label().into()).collect(),
            cx,
            |s, i, _, _| {
                if let Some(test) = Test::ALL.get(i) {
                    s.edit_policy(|f| f.test = *test);
                }
            },
        );
        let condition = row()
            .gap_2()
            .child(caption(tr("行条件")).w_20())
            .child(subject);
        // Side by side, a narrow pane cuts off the column and the test.
        content = if narrow {
            content
                .child(condition)
                .child(row().gap_2().child(div().w_20()).child(test))
        } else {
            content.child(condition.child(test))
        };
        if form.test.needs_value() {
            content = content.child(
                row()
                    .gap_2()
                    .child(caption(tr("比较值")).w_20())
                    .child(field(&form.value, tr("比较值"), 0.)),
            );
        }
        content = content.child(caption(match form.command {
            Command::All | Command::Update => tr("同一条件同时约束现有行和新写入的行。"),
            Command::Insert => tr("使用 WITH CHECK 校验新写入的行。"),
            Command::Read | Command::Delete => tr("使用 USING 确定哪些现有行可见。"),
        }));
        let foot = footer()
            .child(self.policy_back(cx))
            .child(div().flex_1())
            .child(
                action_btn("policy-preview", I::Eye, tr("预览变更"))
                    .disabled(self.policy_locked())
                    .on_click(cx.listener(|s, _, w, cx| {
                        if let Some(form) = s.access.policy.as_ref().and_then(|p| p.form.as_ref()) {
                            s.review_policy(form.action(cx), w, cx);
                        }
                    })),
            );
        column()
            .size_full()
            .child(head)
            .child(scroll_body(column().child(content)))
            .child(foot)
    }

    fn policy_row(
        &self,
        table: &Security,
        index: usize,
        policy: &Policy,
        cx: &Context<Self>,
    ) -> Div {
        let target = policy.roles.as_slice() == from_ref(&table.role.name);
        let mut line = row()
            .gap_2()
            .child(heading(I::ShieldCheck, policy.name.clone()).truncate())
            .child(caption(policy.command.label()).text_color(accent()))
            .child(caption(if policy.restrictive {
                tr("限制 · AND")
            } else {
                tr("允许 · OR")
            }))
            .child(div().flex_1());
        if target {
            let edit = SharedString::from(format!("edit-policy-{}", policy.name));
            let drop = SharedString::from(format!("drop-policy-{}", policy.name));
            line = line
                .child(
                    icon_btn(edit, I::Pencil, tr("替换条件…"))
                        .disabled(self.policy_locked())
                        .on_click(
                            cx.listener(move |s, _, w, cx| s.start_policy(Some(index), w, cx)),
                        ),
                )
                .child(
                    icon_btn(drop, I::Trash, tr("删除策略…"))
                        .disabled(self.policy_locked())
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.review_policy(Change::Remove(index), w, cx)
                        })),
                );
        }
        section()
            .flex_shrink_0()
            .child(line)
            .child(caption(tf!(
                "适用角色   {}",
                "Applies to roles   {}",
                policy.roles.join(list_separator())
            )))
            .child(expressions(policy))
    }

    pub(super) fn policy_body(
        &mut self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(panel) = &self.access.policy else {
            return div();
        };
        if let Some(review) = &panel.review {
            return self.policy_review_body(review.clone(), w, cx);
        }
        let table = &panel.table;
        if let Some(form) = &panel.form {
            return self.policy_form(table, form, cx);
        }
        let enabled = table.enabled;
        let forced = table.forced;
        let locked = self.policy_locked();
        let title = if compact {
            table.table.clone()
        } else {
            tf!("{} · 行级安全", "{} · row-level security", table.table)
        };
        let head = toolbar()
            .child(
                icon_btn("policy-close", I::ArrowLeft, tr("返回权限矩阵"))
                    .disabled(self.busy.is_some())
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.back_from_policy(w, cx);
                    })),
            )
            .child(heading(I::Shield, title).truncate())
            .child(div().flex_1())
            .child(
                icon_btn("policy-refresh", I::RefreshCw, tr("刷新策略"))
                    .disabled(self.busy.is_some())
                    .on_click(cx.listener(|s, _, w, cx| s.refresh_policies(false, w, cx))),
            )
            .child(
                action_btn("policy-new", I::Plus, tr("新建策略…"))
                    .disabled(locked || table.columns.is_empty())
                    .on_click(cx.listener(|s, _, w, cx| s.start_policy(None, w, cx))),
            );
        let settings = row()
            .px_4()
            .py_2()
            .gap_2()
            .flex_wrap()
            .flex_shrink_0()
            .border_b_1()
            .border_color(line())
            .child(
                tool(
                    "policy-enable",
                    if enabled {
                        I::ShieldCheck
                    } else {
                        I::ShieldOff
                    },
                    if enabled {
                        tr("行安全已开启")
                    } else {
                        tr("行安全未开启")
                    },
                )
                .selected(enabled)
                .toggled(enabled)
                .tooltip(if enabled {
                    tr("停用行安全…")
                } else {
                    tr("启用行安全…")
                })
                .disabled(locked)
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.review_policy(
                        if enabled {
                            Change::Disable
                        } else {
                            Change::Enable
                        },
                        w,
                        cx,
                    )
                })),
            )
            .child(
                tool("policy-force", I::LockKeyhole, tr("约束表所有者"))
                    .selected(forced)
                    .toggled(forced)
                    .disabled(locked || !enabled && !forced)
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.review_policy(
                            if forced {
                                Change::Release
                            } else {
                                Change::Force
                            },
                            w,
                            cx,
                        )
                    })),
            )
            .child(div().flex_1())
            .child(caption(tf!("所有者 · {}", "Owner · {}", table.owner)).truncate());
        let total = table.policies.len();
        let start = panel.start.min(total.saturating_sub(1) / 10 * 10);
        let body = if total == 0 {
            blank(
                I::Shield,
                tr("表中没有行安全策略"),
                if enabled {
                    tr("行安全已开启，普通角色默认无法访问任何行。")
                } else {
                    tr("可先为当前角色创建策略，再开启行安全。")
                },
            )
        } else {
            let mut items = column();
            for (idx, policy) in table.policies.iter().enumerate().skip(start).take(10) {
                items = items.child(self.policy_row(table, idx, policy, cx));
            }
            scroll_body(items)
        };
        let foot = footer()
            .child(heading(I::User, table.role.label()).truncate())
            .child(footer_note(tr("仅编辑单独分配给此角色的策略")))
            .when(total > 10, |bar| {
                bar.child(
                    icon_btn("policy-prev", I::ChevronLeft, tr("上一页"))
                        .disabled(start == 0)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if let Some(p) = &mut s.access.policy {
                                p.start = start.saturating_sub(10);
                                cx.notify();
                            }
                        })),
                )
            })
            .child(caption(tf!("{total} 条策略", "Policies: {total}")))
            .when(total > 10, |bar| {
                bar.child(
                    icon_btn("policy-next", I::ChevronRight, tr("下一页"))
                        .disabled(start.saturating_add(10) >= total)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if let Some(p) = &mut s.access.policy {
                                p.start = start.saturating_add(10);
                                cx.notify();
                            }
                        })),
                )
            });
        column()
            .size_full()
            .child(head)
            .child(settings)
            .child(body)
            .child(foot)
    }
}

fn expressions(policy: &Policy) -> Div {
    let mut block = column()
        .gap_1()
        .text_sm()
        .text_color(ink())
        .font_family(mono_font());
    if let Some(expr) = &policy.using {
        block = block.child(format!("USING  {expr}"));
    }
    if let Some(expr) = &policy.check {
        block = block.child(format!("WITH CHECK  {expr}"));
    }
    if policy.using.is_none() && policy.check.is_none() {
        block = block.child(caption(tr("未设置行条件")));
    }
    block
}
