//! Never interpolate credentials into the human-readable account summary.
use super::{directory::rules_summary, *};
use crate::i18n::{tf, tr};

impl Studio {
    fn commit_account(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.account_locked() {
            return;
        }
        let Some(change) = self
            .access
            .native
            .draft
            .as_ref()
            .and_then(|form| form.change.clone())
        else {
            return;
        };
        let db = self.source();
        let readonly = self.active.config.read_only;
        let note = tf!(
            "{}成功 · {}",
            "Done: {} · {}",
            change.operation().title(),
            change.name()
        );
        let target =
            (!matches!(change.operation(), Operation::Remove)).then(|| change.name().to_owned());
        self.writing = true;
        w.focus(&self.focus, cx);
        self.run(
            tr("提交账户变更"),
            move |cancel| async move { change.apply(&db, readonly, &cancel).await },
            move |s, (), cx| {
                s.access.native.draft = None;
                s.access.native.directory = None;
                s.read_users(target, Some(note), cx);
            },
            cx,
        );
    }

    pub(super) fn account_review(&self, change: &Change, cx: &Context<Self>) -> Div {
        let op = change.operation();
        let busy = self.busy.is_some();
        let d = &self.access.native;
        let editable = d.draft.as_ref().is_some_and(|f| f.mode.editable());
        let header = toolbar()
            .child(heading(
                I::ShieldCheck,
                tf!("确认{}", "Confirm: {}", op.title()),
            ))
            .child(cell(0., change.name().to_owned()).font_semibold())
            .when_some(d.realm.as_ref(), |b, r| b.child(caption(r.label())));
        let mut body = column();
        let hint = match op {
            Operation::CreateMongo { role, .. }
            | Operation::Grant(role)
            | Operation::Revoke(role) => {
                body = body.child(
                    section()
                        .child(caption(tr("数据库 · 角色")))
                        .child(div().font_medium().child(role.label())),
                );
                match op {
                    Operation::CreateMongo { .. } => tr("在选中的认证库创建用户并设置密码。"),
                    Operation::Revoke(_) => {
                        tr("仅撤销此直接角色。通过其他角色继承的权限可能继续生效。")
                    }
                    _ => tr("保留已有角色和用户资料。"),
                }
            }
            Operation::CreateRedis { rules, .. } | Operation::RedisRules(rules) => {
                if matches!(op, Operation::RedisRules(_))
                    && let Some(Account {
                        details: Details::Redis(person),
                        ..
                    }) = d.account()
                {
                    body = body
                        .child(table_header().child(tr("当前规则")))
                        .child(rules_summary(&person.rules));
                }
                body = body
                    .child(table_header().child(tr("提交后")))
                    .child(rules_summary(rules));
                if matches!(op, Operation::CreateRedis { .. }) {
                    tr("创建并启用此用户，设置密码和访问范围。")
                } else {
                    tr("替换命令、键和频道授权，保留用户状态与密码。")
                }
            }
            Operation::Active(true) => tr("用户可使用现有凭据登录，权限规则保持不变。"),
            Operation::Active(false) => tr("拒绝此用户的新登录。已建立的连接可能继续有效。"),
            Operation::Password(_) => tr("新登录将使用新密码。请同步更新依赖此账户的应用连接。"),
            Operation::Remove => {
                tr("移除该账户及其授权。使用此账户的应用可能失去连接，删除后无法撤销。")
            }
        };
        body = body.child(
            section()
                .gap_2()
                .child(div().text_sm().child(hint))
                .child(caption(tr(
                    "提交前会重新读取账户与直接授权，检测到变化将中止。"
                )))
                .when(d.realm == Some(Realm::Redis), |b| {
                    b.child(caption(tr("仅修改运行中实例的 ACL。\
                                        持久化方式取决于服务器配置，不自动执行 ACL \
                                        SAVE。")))
                }),
        );
        let bar = footer()
            .child(
                tool("account-cancel", I::X, tr("取消"))
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, w, cx| s.cancel_account(w, cx))),
            )
            .child(div().flex_1())
            .when(editable, |b| {
                b.child(
                    compact_tool(
                        "account-back",
                        I::ArrowLeft,
                        tr("继续编辑"),
                        self.narrow_pane(),
                    )
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.dismiss_account(w, cx);
                    })),
                )
            })
            .child(
                action_btn(
                    "account-commit",
                    I::Check,
                    tf!("确认{}", "Confirm: {}", op.title()),
                )
                .when(op.destructive(), |b| b.danger())
                .disabled(self.account_locked())
                .on_click(cx.listener(|s, _, w, cx| s.commit_account(w, cx))),
            );
        column()
            .size_full()
            .child(header)
            .child(scroll_body(body))
            .child(bar)
    }
}
