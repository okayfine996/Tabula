//! The mail server page and the notification settings of one job.
use dbtools::mail::{self, Account, Letter, Security, Server};
use secrecy::SecretString;

use super::*;
use crate::i18n::{list_separator, tf, tr};

pub(super) struct MailForm {
    host: Entity<InputState>,
    port: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    from: Entity<InputState>,
    ca: Entity<InputState>,
    security: Security,
}

impl MailForm {
    fn new(server: Option<&Server>, w: &mut Window, cx: &mut Context<Studio>) -> Self {
        let empty = Server {
            port: Security::default().port(),
            ..Server::default()
        };
        let server = server.unwrap_or(&empty);
        let ca = server
            .ca
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default();
        Self {
            host: text_input("smtp.example.com", &server.host, w, cx),
            port: text_input("465", &server.port.to_string(), w, cx),
            username: text_input(tr("无需登录时留空"), &server.username, w, cx),
            password: cx.new(|cx| {
                InputState::new(w, cx)
                    .placeholder(tr("留空则使用已保存的密码"))
                    .masked(true)
            }),
            from: text_input("Tabula <tabula@example.com>", &server.from, w, cx),
            ca: text_input(tr("可选，自签名证书的 CA 文件"), &ca, w, cx),
            security: server.security,
        }
    }

    fn account(&self, cx: &App) -> anyhow::Result<Account> {
        let text = |input: &Entity<InputState>| value(input, cx).trim().to_owned();
        let (ca, password) = (text(&self.ca), value(&self.password, cx));
        let server = Server {
            host: text(&self.host),
            port: text(&self.port)
                .parse()
                .context(tr("端口需要是 1 到 65535 的整数"))?,
            security: self.security,
            username: text(&self.username),
            from: text(&self.from),
            ca: (!ca.is_empty()).then(|| PathBuf::from(ca)),
        };
        server.validate()?;
        Ok(Account {
            server,
            password: (!password.is_empty()).then(|| SecretString::from(password)),
        })
    }
}

impl Studio {
    fn open_mail_server(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let handle = w.window_handle();
        self.run(
            tr("正在读取邮件设置"),
            move |_| async move { mail::library()?.load::<Option<Server>>() },
            move |_, saved, cx| {
                let entity = cx.weak_entity();
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, w, cx| {
                        let _ = entity.update(cx, |s, cx| {
                            s.jobs.mail = Some(MailForm::new(saved.data.as_ref(), w, cx));
                            s.jobs.screen = Screen::Mail;
                            cx.notify();
                        });
                    });
                });
            },
            cx,
        );
    }

    fn submit_mail_server(&mut self, test: bool, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let account = match self.jobs.mail.as_ref().map(|form| form.account(cx)) {
            Some(Ok(account)) => account,
            Some(Err(error)) => {
                self.error = Some(error_text(&error));
                cx.notify();
                return;
            }
            None => return,
        };
        if test {
            let to = account.server.from.clone();
            let done = tf!("测试邮件已发送到 {to}", "Test email sent to {to}");
            self.run(
                tr("正在发送测试邮件"),
                move |_| async move {
                    let account =
                        tokio::task::spawn_blocking(move || account.with_saved_password())
                            .await??;
                    account
                        .send(Letter {
                            to: vec![to],
                            subject: tr("[Tabula] 测试邮件").into(),
                            text: tr("邮件服务器设置可用。\n").into(),
                            files: vec![],
                        })
                        .await
                },
                move |s, (), _| s.message = Some(done),
                cx,
            );
        } else {
            self.writing = true;
            self.run(
                tr("正在保存邮件设置"),
                move |_| async move { tokio::task::spawn_blocking(move || account.save()).await? },
                |s, (), _| {
                    s.jobs.mail = None;
                    s.jobs.screen = Screen::Setup;
                    s.message = Some(tr("已保存邮件服务器").into());
                },
                cx,
            );
        }
    }

    pub(super) fn mail_server_body(&self, cx: &Context<Self>) -> Div {
        let Some(form) = &self.jobs.mail else {
            return column();
        };
        let busy = self.busy.is_some();
        let line = |label: &'static str, input: &Entity<InputState>| {
            row()
                .gap_2()
                .child(caption(label).w(px(72.)).flex_shrink_0())
                .child(field(input, label, 0.))
        };
        let security = row()
            .gap_2()
            .child(caption(tr("加密")).w(px(72.)).flex_shrink_0())
            .child(choice(
                "mail-security",
                158.,
                form.security.label(),
                Security::ALL.iter().map(|s| s.label().into()).collect(),
                cx,
                |s, i, w, cx| {
                    let (Some(form), Some(&next)) = (&mut s.jobs.mail, Security::ALL.get(i)) else {
                        return;
                    };
                    let usual = form.security.port().to_string();
                    form.security = next;
                    if value(&form.port, cx).trim() == usual {
                        set(&form.port, next.port().to_string(), w, cx);
                    }
                    cx.notify();
                },
            ))
            .child(caption(tr("端口")))
            .child(field(&form.port, tr("端口"), 93.));
        let body = column()
            .child(
                section()
                    .child(line(tr("服务器"), &form.host))
                    .child(security)
                    .child(line(tr("发件人"), &form.from)),
            )
            .child(
                section()
                    .child(line(tr("用户名"), &form.username))
                    .child(line(tr("密码"), &form.password))
                    .child(line(tr("CA 证书"), &form.ca).child(
                        tool("mail-ca", I::FolderOpen, tr("浏览")).on_click(cx.listener({
                            let input = form.ca.clone();
                            move |s, _, w, cx| s.job_path(false, input.clone(), w, cx)
                        })),
                    ))
                    .child(caption(tr(
                        "密码保存在系统密钥库中。测试邮件会发送到发件人地址。"
                    ))),
            );
        column()
            .flex_1()
            .overflow_hidden()
            .child(toolbar().child(heading(I::Mail, tr("邮件服务器"))))
            .child(scroll_body(body))
            .child(
                footer()
                    .child(
                        tool("mail-test", I::Send, tr("发送测试邮件"))
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, _, cx| s.submit_mail_server(true, cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        tool("mail-cancel", I::X, tr("取消"))
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.jobs.mail = None;
                                s.jobs.screen = Screen::Setup;
                                s.error = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        action_btn("mail-save", I::Save, tr("保存设置"))
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, _, cx| s.submit_mail_server(false, cx))),
                    ),
            )
    }

    pub(super) fn job_notify_row(&self, job: &Job, blocked: bool, cx: &Context<Self>) -> Div {
        let notify = job.notify.as_ref();
        let mut line = row().gap_2().child(
            leading_switch("job-notify", tr("邮件通知"), notify.is_some()).on_click(cx.listener(
                move |s, _, _, cx| {
                    if !blocked && let Some(job) = &mut s.jobs.current {
                        job.notify = if job.notify.is_some() {
                            None
                        } else {
                            Some(Notify {
                                to: vec![],
                                on_success: true,
                                on_failure: true,
                                attach: false,
                            })
                        };
                        cx.notify();
                    }
                },
            )),
        );
        let Some(notify) = notify else {
            return line;
        };
        line = line.child(if blocked {
            cell(0., notify.to.join(list_separator())).text_color(muted())
        } else {
            field(&self.jobs.recipients, tr("收件人，用逗号分隔"), 0.)
        });
        for (id, label, on, flip) in [
            (
                "job-notify-ok",
                tr("成功时"),
                notify.on_success,
                (|n: &mut Notify| n.on_success = !n.on_success) as fn(&mut Notify),
            ),
            ("job-notify-fail", tr("失败时"), notify.on_failure, |n| {
                n.on_failure = !n.on_failure
            }),
            (
                "job-notify-files",
                tr("附上输出文件"),
                notify.attach,
                |n| n.attach = !n.attach,
            ),
        ] {
            line = line.child(
                switch(id, label, on).on_click(cx.listener(move |s, _, _, cx| {
                    if !blocked
                        && let Some(notify) =
                            s.jobs.current.as_mut().and_then(|j| j.notify.as_mut())
                    {
                        flip(notify);
                        cx.notify();
                    }
                })),
            );
        }
        line.child(
            tool("job-mail-server", I::Settings, tr("邮件服务器…"))
                .disabled(blocked)
                .on_click(cx.listener(|s, _, w, cx| s.open_mail_server(w, cx))),
        )
    }
}
