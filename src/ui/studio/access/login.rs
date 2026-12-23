//! Native SQL password operations are deliberately separate from the normal
//! SQL preview. Only the selected account and action can be copied or shown.
use secrecy::SecretString;

use super::{
    super::mongo::{field, value},
    *,
};
use crate::{
    i18n::{tf, tr},
    studio::access::login::{self, Login, Task},
};

pub(super) struct LoginForm {
    target: Option<Principal>,
    name: Entity<InputState>,
    host: Option<Entity<InputState>>,
    password: Entity<InputState>,
    review: Option<Login>,
    previous: Option<FocusHandle>,
}

fn password(w: &mut Window, cx: &mut Context<Studio>) -> Entity<InputState> {
    cx.new(|cx| {
        InputState::new(w, cx)
            .masked(true)
            .placeholder(tr("仅用于本次操作"))
    })
}

impl LoginForm {
    fn focus(&self, w: &mut Window, cx: &mut Context<Studio>) {
        let input = if self.target.is_some() {
            &self.password
        } else {
            &self.name
        };
        w.focus(input.read(cx).presentation().focus_handle(), cx);
    }
}

impl Studio {
    fn open_login(&mut self, reset: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some()
            || self.active.config.read_only
            || !login::supported(&self.source())
            || self.access.drafting()
        {
            return;
        }
        let target = if reset {
            let Some(person) = self.access.person() else {
                return;
            };
            Some(person.clone())
        } else {
            None
        };
        let previous = w.focused(cx);
        let mysql = self.active.driver.mysql_pool().is_some();
        let form = LoginForm {
            target,
            previous,
            name: text_input(tr("新用户名称"), "", w, cx),
            host: mysql.then(|| text_input(tr("允许登录的来源主机"), "localhost", w, cx)),
            password: password(w, cx),
            review: None,
        };
        form.focus(w, cx);
        self.access.login = Some(form);
        self.error = None;
        self.message = None;
        cx.notify();
    }

    pub(super) fn sql_management_buttons(
        &self,
        bar: Div,
        compact: bool,
        cx: &Context<Self>,
    ) -> Div {
        if !login::supported(&self.source()) {
            return bar;
        }
        let person = self.access.person();
        let busy = self.busy.is_some();
        let blocked = busy || self.active.config.read_only;
        let known = person.is_some_and(|p| {
            p.category != "角色"
                && p.category != "当前用户"
                && !p.name.starts_with("pg_")
                && !p.name.starts_with("mysql.")
                && self.active.config.username.as_ref() != Some(&p.name)
        });
        let create = if compact {
            icon_btn("login-create", I::Plus, tr("新建用户…"))
        } else {
            tool("login-create", I::Plus, tr("新建用户…"))
        };
        let matrix = if compact {
            tool("open-permission-matrix", I::Table, tr("权限矩阵"))
        } else {
            tool("open-permission-matrix", I::TableProperties, tr("权限矩阵"))
        };
        bar.child(
            matrix
                .disabled(busy || person.is_none())
                .on_click(cx.listener(|s, _, w, cx| s.open_matrix(w, cx))),
        )
        .child(
            icon_btn("login-password", I::KeyRound, tr("重置密码…"))
                .disabled(blocked || !known)
                .on_click(cx.listener(|s, _, w, cx| s.open_login(true, w, cx))),
        )
        .child(
            create
                .disabled(blocked)
                .on_click(cx.listener(|s, _, w, cx| s.open_login(false, w, cx))),
        )
    }

    fn preview_login(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let db = self.source();
        let Some(form) = &mut self.access.login else {
            return;
        };
        let host = form.host.as_ref().map(|s| value(s, cx)).unwrap_or_default();
        let proposal = Login::new(
            &db,
            form.target.as_ref(),
            &value(&form.name, cx),
            &host,
            SecretString::from(value(&form.password, cx)),
        );
        match proposal {
            Err(e) => self.error = Some(format!("{e:#}")),
            Ok(change) => {
                if change.task == Task::Create
                    && self
                        .access
                        .people
                        .as_ref()
                        .is_some_and(|p| p.entries.iter().any(|person| change.matches(person)))
                {
                    self.error = Some(tr("此用户已存在，不能重复创建").into());
                } else {
                    form.review = Some(change);
                    form.password = password(w, cx);
                    w.focus(&self.focus, cx);
                    self.error = None;
                }
            }
        }
        cx.notify();
    }

    fn commit_login(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.active.config.read_only {
            return;
        }
        let Some(change) = self.access.login.as_ref().and_then(|f| f.review.clone()) else {
            return;
        };
        let target = change.label();
        let db = self.source();
        let readonly = self.active.config.read_only;
        w.focus(&self.focus, cx);
        self.access
            .filter
            .update(cx, |i, cx| i.set_value("", w, cx));
        self.writing = true;
        self.run(
            tr("提交账户变更"),
            move |cancel| async move { change.apply(&db, readonly, &cancel).await },
            move |s, (), cx| {
                s.access.login = None;
                s.access.select_after = Some(target);
                s.load_accounts(cx);
            },
            cx,
        );
    }

    pub(super) fn back_from_login(
        &mut self,
        cancel: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.busy.is_some() {
            return false;
        }
        let Some(form) = self.access.login.as_mut() else {
            return false;
        };
        if !cancel && form.review.take().is_some() {
            form.focus(w, cx);
        } else {
            w.focus(form.previous.as_ref().unwrap_or(&self.focus), cx);
            self.access.login = None;
        }
        self.error = None;
        cx.notify();
        true
    }

    pub(super) fn login_body(&self, form: &LoginForm, cx: &Context<Self>) -> Div {
        let busy = self.busy.is_some();
        let reset = form.target.is_some();
        let confirm = form.review.is_some();
        let title = if reset {
            tr("重置密码")
        } else {
            tr("新建用户")
        };
        let mut content = section().gap_3();
        if let Some(proposal) = &form.review {
            content = content
                .child(heading(I::ShieldCheck, proposal.label()))
                .child(div().text_sm().child(if reset {
                    tr("更改此用户的登录密码，其他权限保持不变。请同步更新使用原密码的应用。")
                } else {
                    if self.active.driver.oracle().is_some() {
                        tr("创建用户并授予 CREATE SESSION 以便登录，不授予其他权限。")
                    } else {
                        tr("创建可登录的用户，不额外授予权限。该用户仍可能继承数据库默认权限。")
                    }
                }))
                .child(caption(tr(
                    "请核对目标服务器和账户。密码仅用于本次提交，不写入应用历史。"
                )));
        } else {
            if let Some(target) = &form.target {
                content = content.child(heading(I::User, target.label()));
            } else {
                content = content.child(
                    row()
                        .gap_3()
                        .child(caption(tr("用户名")).w_24())
                        .child(field(&form.name, tr("登录用户名"), 0.)),
                );
                if let Some(host) = &form.host {
                    content = content
                        .child(
                            row()
                                .gap_3()
                                .child(caption(tr("来源主机")).w_24())
                                .child(field(host, tr("来源主机"), 0.)),
                        )
                        .child(caption(tr(
                            "限定登录来源，例如 localhost 或指定的客户端 IP。% 表示任意主机。"
                        )));
                }
            }
            content = content
                .child(
                    row()
                        .gap_3()
                        .child(caption(tr("新密码")).w_24())
                        .child(field(&form.password, tr("新密码"), 0.)),
                )
                .child(caption(tr(
                    "请使用受信任的加密连接。服务器的审计和日志策略可能记录请求参数。"
                )));
        }
        let controls = footer()
            .child(
                tool("login-cancel", I::X, tr("取消"))
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.back_from_login(true, w, cx);
                    })),
            )
            .child(div().flex_1())
            .when(confirm, |r| {
                r.child(
                    tool("login-back", I::ArrowLeft, tr("继续编辑"))
                        .disabled(busy)
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.back_from_login(false, w, cx);
                        })),
                )
            })
            .child(
                action_btn(
                    "login-apply",
                    if confirm { I::Check } else { I::Eye },
                    if confirm {
                        tf!("确认{title}", "Confirm: {title}")
                    } else {
                        tr("预览变更").to_owned()
                    },
                )
                .when(confirm && reset, |b| b.danger())
                .disabled(busy || self.active.config.read_only)
                .on_click(cx.listener(move |s, _, w, cx| {
                    if confirm {
                        s.commit_login(w, cx)
                    } else {
                        s.preview_login(w, cx)
                    }
                })),
            );
        column()
            .size_full()
            .child(toolbar().child(heading(I::KeyRound, title)))
            .child(scroll_body(column().child(content)))
            .child(controls)
    }
}
