//! SSH forwarding and TLS settings for the network connection dialog.
use gpui_kit::{
    base::{Tab as PageTab, Tabs as PageTabs},
    component::{ActiveTheme as _, badge::Badge, tooltip::Tooltip},
};

use super::*;
use crate::{
    config::{
        ai::AgentRules,
        ssh::{SshAuth, SshTunnelConfig},
    },
    i18n::{by_locale, tf, tr},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) enum ConnectionPage {
    #[default]
    General,
    Ssh,
    Tls,
    Tunnel,
    Advanced,
    Agent,
}

#[derive(Debug)]
pub(in crate::ui) struct SshForm {
    enabled: bool,
    auth: SshAuth,
    host: Entity<InputState>,
    port: Entity<InputState>,
    user: Entity<InputState>,
    secret: Entity<InputState>,
    private_key: Entity<InputState>,
    fingerprint: Entity<InputState>,
}

impl SshForm {
    pub(in crate::ui) fn new(
        config: Option<&SshTunnelConfig>,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let mut input = |hint: &'static str, value: Option<&str>, masked: bool| {
            let input = cx.new(|cx| {
                let mut state = InputState::new(w, cx).placeholder(hint).masked(masked);
                if let Some(value) = value {
                    state.set_value(value.to_owned(), w, cx);
                }
                state
            });
            watch_form_input(&input, cx);
            input
        };
        let port = config.map_or_else(|| "22".into(), |c| c.port.to_string());
        Self {
            enabled: config.is_some(),
            auth: config.map_or(SshAuth::Agent, |c| c.auth),
            host: input(
                "bastion.example.com",
                config.map(|c| c.host.as_str()),
                false,
            ),
            port: input("22", Some(&port), false),
            user: input(tr("SSH 用户名"), config.map(|c| c.username.as_str()), false),
            secret: input("", None, true),
            private_key: input(
                tr("选择 OpenSSH 私钥"),
                config.and_then(|c| c.private_key.as_deref()),
                false,
            ),
            fingerprint: input(
                tr("SHA256:…   留空使用 ~/.ssh/known_hosts"),
                config.and_then(|c| c.fingerprint.as_deref()),
                false,
            ),
        }
    }

    pub(super) fn set_secret(
        &self,
        secret: Option<&SecretString>,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        self.secret.update(cx, |input, cx| {
            input.set_value(
                secret.map_or("", ExposeSecret::expose_secret).to_owned(),
                w,
                cx,
            );
        });
    }

    /// Adds the tunnel to the address of the connection.
    ///
    /// # Errors
    ///
    /// Fails when a field that the tunnel needs is empty, or the port is not a port.
    pub(super) fn append(&self, url: &mut url::Url, cx: &App) -> anyhow::Result<()> {
        if !self.enabled {
            return Ok(());
        }
        let filled = |field: &Entity<InputState>| !value(field, cx).trim().is_empty();
        for field in [&self.host, &self.user] {
            require(filled(field), tr("请填写跳板机地址和 SSH 用户名"))
                .blame(ConnectionPage::Ssh, field)?;
        }
        if self.auth == SshAuth::Key {
            require(filled(&self.private_key), tr("请选择 SSH 私钥文件"))
                .blame(ConnectionPage::Ssh, &self.private_key)?;
        }
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("sshhost", value(&self.host, cx).trim());
        let port = value(&self.port, cx);
        if !port.trim().is_empty() {
            require(
                port.trim().parse::<u16>().is_ok_and(|port| port > 0),
                tr("端口应为 1 到 65535 之间的整数"),
            )
            .blame(ConnectionPage::Ssh, &self.port)?;
            pairs.append_pair("sshport", port.trim());
        }
        pairs.append_pair("sshuser", value(&self.user, cx).trim());
        pairs.append_pair("sshauth", self.auth.as_str());
        if self.auth == SshAuth::Key {
            pairs.append_pair("sshkey", value(&self.private_key, cx).trim());
        }
        let fp = value(&self.fingerprint, cx);
        if !fp.trim().is_empty() {
            pairs.append_pair("sshfingerprint", fp.trim());
        }
        let secret = Zeroizing::new(value(&self.secret, cx));
        if !secret.is_empty() {
            match self.auth {
                SshAuth::Password => {
                    pairs.append_pair("sshpassword", &secret);
                }
                SshAuth::Key => {
                    pairs.append_pair("sshpassphrase", &secret);
                }
                SshAuth::Agent => (),
            }
        }
        Ok(())
    }

    /// The failure of a password login without a password. An address holds the password itself,
    /// so then no field of this page is to blame.
    pub(in crate::ui) fn password_missing(&self, in_address: bool) -> anyhow::Error {
        let message = tr("请填写 SSH 密码，跳板机或认证方式变更后需重新输入");
        if in_address {
            anyhow::anyhow!(message)
        } else {
            invalid_entry(message.to_owned(), ConnectionPage::Ssh, &self.secret)
        }
    }

    pub(super) fn fields(
        &self,
        editing: bool,
        invalid: Option<EntityId>,
        cx: &mut Context<Workspace>,
    ) -> Div {
        let enabled = self.enabled;
        let mut form = column().px_5().py_4().gap_3().child(
            row()
                .gap_2()
                .child(
                    check_chip("ssh-enabled", tr("启用 SSH 隧道"), enabled)
                        .test_support()
                        .ml_neg_2()
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.ssh_form.enabled = !s.ssh_form.enabled;
                            if !s.ssh_form.enabled {
                                s.ssh_form.set_secret(None, w, cx);
                            }
                            s.connection_settings_changed(cx);
                        })),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(muted())
                        .child(if enabled {
                            tr("数据库地址相对于跳板机")
                        } else {
                            tr("当前直连数据库")
                        }),
                ),
        );
        if !enabled {
            return form.child(rule()).child(
                column()
                    .py_4()
                    .gap_2()
                    .child(glyph(I::Network, 22.).text_color(muted()))
                    .child(
                        div()
                            .font_medium()
                            .text_size(px(14.))
                            .child(tr("通过跳板机访问内网数据库")),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(subtext())
                            .child(tr("在常规页填写跳板机可访问的数据库地址。启用隧道后，\
                                       可使用系统 SSH 代理、密码或私钥登录跳板机。")),
                    ),
            );
        }
        let auth = self.auth;
        form = form
            .child(
                row()
                    .gap_3()
                    .child(checked_field(tr("跳板机地址"), &self.host, invalid))
                    .child(div().w(px(100.)).child(checked_field(
                        tr("SSH 端口"),
                        &self.port,
                        invalid,
                    ))),
            )
            .child(
                row().gap_1().children(
                    [
                        (SshAuth::Agent, tr("SSH 代理")),
                        (SshAuth::Password, tr("密码")),
                        (SshAuth::Key, tr("私钥文件")),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(ix, (mode, label))| {
                        choice_chip(("ssh-auth", ix), auth == mode)
                            .border_1()
                            .border_color(line())
                            .child(label)
                            .on_click(cx.listener(move |s, _, w, cx| {
                                if s.ssh_form.auth != mode {
                                    s.ssh_form.set_secret(None, w, cx);
                                    s.ssh_form.auth = mode;
                                    s.connection_settings_changed(cx);
                                }
                            }))
                    }),
                ),
            )
            .child(
                row()
                    .gap_3()
                    .child(checked_field(tr("SSH 用户名"), &self.user, invalid))
                    .when(auth != SshAuth::Agent, |row| {
                        row.child(checked_field(
                            match (auth, editing) {
                                (SshAuth::Password, true) => tr("SSH 密码（原主机可留空）"),
                                (SshAuth::Password, false) => tr("SSH 密码"),
                                (SshAuth::Key, true) => tr("私钥口令（未更换可留空）"),
                                _ => tr("私钥口令（可选）"),
                            },
                            &self.secret,
                            invalid,
                        ))
                    }),
            );
        if auth == SshAuth::Key {
            form = form.child(file_field(
                tr("SSH 私钥文件"),
                "ssh-key",
                &self.private_key,
                invalid,
                cx,
            ));
        }
        form.child(row().child(field(tr("主机指纹（可选）"), &self.fingerprint)))
            .child(div().text_color(muted()).text_size(px(12.)).child(tr(
                "仅填写已向管理员核实的指纹。指纹或 known_hosts 不匹配时将拒绝连接。",
            )))
    }
}

fn file_field(
    title: &'static str,
    id: &'static str,
    input: &Entity<InputState>,
    invalid: Option<EntityId>,
    cx: &mut Context<Workspace>,
) -> Div {
    let target = input.clone();
    row()
        .items_end()
        .gap_2()
        .child(checked_field(title, input, invalid))
        .child(
            icon_btn(id, I::FolderOpen, tf!("选择{title}", "Select {title}"))
                .h(px(32.))
                .w(px(32.))
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.choose_connection_file(title, &target, false, w, cx);
                })),
        )
}

fn tls_label(mode: u8) -> &'static str {
    match mode {
        0 => tr("协议默认"),
        1 => tr("强制 TLS"),
        2 => tr("校验 CA"),
        3 => tr("完整校验"),
        4 => tr("禁用 TLS"),
        _ => tr("跳过证书校验"),
    }
}

impl Workspace {
    pub(in crate::ui) fn clear_connection_secrets(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for field in [&self.fields.uri, &self.fields.connection_password] {
            field.update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.ssh_form.set_secret(None, window, cx);
    }

    pub(super) fn connection_settings_changed(&mut self, cx: &mut Context<Self>) {
        self.form_revision = self.form_revision.wrapping_add(1);
        self.form_test = None;
        self.overlay_feedback = None;
        cx.notify();
    }

    /// The selected page is one keyboard stop. The tab list keeps focus
    /// when a field on the previous page leaves the element tree.
    pub(super) fn connection_tabs(&self, network: bool, cx: &mut Context<Self>) -> PageTabs {
        let relational = self.connection_form_kind.is_relational();
        let pages = [
            (
                ConnectionPage::General,
                "connection-page-general",
                I::Database,
                tr("常规"),
                tr("常规"),
                None,
            ),
            (
                ConnectionPage::Ssh,
                "connection-page-ssh",
                I::Network,
                tr("SSH 隧道"),
                "SSH",
                self.ssh_form
                    .enabled
                    .then_some(by_locale("已启用", "Enabled")),
            ),
            (
                ConnectionPage::Tls,
                "connection-page-tls",
                I::ShieldCheck,
                "SSL / TLS",
                "TLS",
                (self.connection_ssl_mode != 0).then(|| tls_label(self.connection_ssl_mode)),
            ),
            (
                ConnectionPage::Tunnel,
                "connection-page-tunnel",
                I::Globe,
                tr("隧道与代理"),
                by_locale("隧道", "Tunnel"),
                self.tunnel_form
                    .has_transport()
                    .then_some(by_locale("已启用", "Enabled")),
            ),
            (
                ConnectionPage::Advanced,
                "connection-page-advanced",
                I::SlidersHorizontal,
                tr("高级"),
                tr("高级"),
                self.tunnel_form
                    .has_custom_color(cx)
                    .then_some(by_locale("自定义连接颜色", "Custom connection color")),
            ),
            (
                ConnectionPage::Agent,
                "connection-page-agent",
                I::Bot,
                tr("Agent 权限"),
                "Agent",
                (self.agent_production || self.agent_rules != AgentRules::default())
                    .then_some(by_locale("自定义", "Custom")),
            ),
        ];
        let visible = pages.into_iter().filter(move |(page, ..)| match page {
            ConnectionPage::General => true,
            ConnectionPage::Agent => relational,
            _ => network,
        });
        let count = visible.clone().count();
        PageTabs::new("connection-pages")
            .flex()
            .items_center()
            .min_w_0()
            .px_3()
            .py_1p5()
            .gap_0p5()
            .flex_shrink_0()
            .border_b_1()
            .border_color(cx.theme().border)
            .children(visible.enumerate().map(
                |(position, (page, id, icon, label, short_label, detail))| {
                    let active = page == self.connection_page;
                    let warn =
                        page == ConnectionPage::Tls && matches!(self.connection_ssl_mode, 4 | 5);
                    let hint = detail.map_or_else(
                        || SharedString::from(label),
                        |state| SharedString::from(format!("{label} · {state}")),
                    );
                    // The badge overlays the reserved inset, so changing a
                    // setting cannot move the keyboard or pointer targets.
                    let caption = Badge::new()
                        .when(detail.is_some(), |badge| {
                            badge.dot().color(if warn { warning() } else { accent() })
                        })
                        .child(
                            row()
                                .px_2()
                                .gap_1()
                                .child(glyph(if warn { I::TriangleAlert } else { icon }, 14.))
                                .child(
                                    div()
                                        .text_size(rems(0.8125))
                                        .whitespace_nowrap()
                                        .child(short_label),
                                ),
                        );
                    PageTab::new(id)
                        .set_position(position + 1, count)
                        .accessibility_label(hint.clone())
                        .selected(active)
                        .rounded_md()
                        .border_1()
                        .border_color(cx.theme().transparent)
                        .font_medium()
                        .text_color(cx.theme().secondary_foreground)
                        .when(active, |tab| {
                            tab.bg(cx.theme().list_active).text_color(cx.theme().ring)
                        })
                        .when(!active, |tab| {
                            tab.hover(|style| {
                                style
                                    .bg(cx.theme().list_hover)
                                    .text_color(cx.theme().foreground)
                            })
                        })
                        .focus_visible(|tab| tab.border_color(cx.theme().ring))
                        .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
                        .flex_grow(1.)
                        .h(rems(1.875))
                        .child(caption)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.connection_page = page;
                            cx.notify();
                        }))
                },
            ))
    }

    pub(super) fn tls_fields(&self, cx: &mut Context<Self>) -> Div {
        let owner = cx.entity();
        let mode = self.connection_ssl_mode;
        let engine = self.connection_form_kind.info();
        let sqlx = engine.negotiates_tls;
        let mongo = engine.form == FormKind::Mongo;
        let info = match mode {
            0 if sqlx => tr("优先使用 TLS，服务器不支持时允许明文连接。"),
            0 => tr("沿用协议默认设置。需要加密时请选择强制 TLS。"),
            1 if sqlx => tr("只允许加密连接。需要验证主机身份时请选择完整校验。"),
            2 if sqlx => tr("校验证书签发机构，不校验主机名。"),
            1..=3 => tr("校验证书链与数据库主机名。使用 SSH 时仍按数据库地址校验。"),
            4 => tr("此连接将不使用 TLS。在不可信网络上可能泄露数据。"),
            _ => tr("加密传输但跳过证书校验，仅应用于可控的测试环境。"),
        };
        column()
            .px_5()
            .py_4()
            .gap_3()
            .child(
                row()
                    .gap_2()
                    .child(glyph(I::LockKeyhole, 16.).text_color(subtext()))
                    .child(div().font_medium().text_size(px(13.)).child(tr("传输加密")))
                    .child(div().flex_1())
                    .child(
                        Button::new("tls-mode")
                            .small()
                            .label(format!(
                                "{} · {}",
                                tls_label(mode),
                                TLS_MODES
                                    .get(usize::from(mode))
                                    .copied()
                                    .unwrap_or_default()
                            ))
                            .dropdown_caret(true)
                            .dropdown_menu(move |mut menu, _, _| {
                                for ix in 0..6 {
                                    if (!sqlx && matches!(ix, 1 | 2)) || (sqlx && ix == 5) {
                                        continue;
                                    }
                                    menu = menu.item(item(
                                        &owner,
                                        tls_label(ix),
                                        I::LockKeyhole,
                                        move |s, _, cx| {
                                            s.connection_ssl_mode = ix;
                                            s.connection_settings_changed(cx);
                                        },
                                    ));
                                }
                                menu
                            }),
                    ),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(if mode >= 4 { warning() } else { muted() })
                    .child(info),
            )
            .when(mode != 4, |form| {
                form.child(rule())
                    .when(mode != 5, |form| {
                        form.child(file_field(
                            tr("CA 证书"),
                            "tls-ca",
                            &self.fields.connection_ssl_ca,
                            None,
                            cx,
                        ))
                    })
                    .child(file_field(
                        if mongo {
                            tr("客户端证书和私钥（合并 PEM）")
                        } else {
                            tr("客户端证书")
                        },
                        "tls-cert",
                        &self.fields.connection_ssl_cert,
                        None,
                        cx,
                    ))
                    .when(!mongo, |form| {
                        form.child(file_field(
                            tr("客户端私钥"),
                            "tls-key",
                            &self.fields.connection_ssl_key,
                            None,
                            cx,
                        ))
                    })
            })
    }
}
