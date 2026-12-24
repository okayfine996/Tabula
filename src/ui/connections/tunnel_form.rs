//! HTTP tunnel, outbound proxy, and advanced tuning fields for the connection dialog.
use std::num::NonZeroU16;

use anyhow::{Result, ensure};
use secrecy::SecretString;

use super::*;
use crate::{
    config::{
        http_tunnel::{HttpTunnelConfig, TunnelAuth},
        proxy::{ProxyConfig, ProxyKind},
    },
    engine::ConnectionOption,
    i18n::{tf, tr},
};

const COLOR_SWATCHES: [&str; 8] = [
    "#168254", "#3867AE", "#007769", "#96600B", "#BA3D39", "#7752AF", "#C74634", "#29B5E8",
];

#[derive(Debug)]
pub(in crate::ui) struct TunnelForm {
    pub(super) http_enabled: bool,
    http_url: Entity<InputState>,
    http_auth: TunnelAuth,
    http_user: Entity<InputState>,
    http_secret: Entity<InputState>,
    http_ca: Entity<InputState>,
    http_insecure: bool,

    pub(super) proxy_enabled: bool,
    proxy_kind: ProxyKind,
    proxy_host: Entity<InputState>,
    proxy_port: Entity<InputState>,
    proxy_user: Entity<InputState>,
    proxy_password: Entity<InputState>,

    color: Entity<InputState>,
    connect_timeout: Entity<InputState>,
    query_timeout: Entity<InputState>,
    keepalive: Entity<InputState>,
    charset: Entity<InputState>,
    init_sql: Entity<InputState>,
}

impl TunnelForm {
    pub(in crate::ui) fn new(
        config: Option<&ConnectionConfig>,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let mut input = |hint: &'static str, initial: Option<&str>, masked: bool| {
            let field = cx.new(|cx| {
                let mut state = InputState::new(w, cx).placeholder(hint).masked(masked);
                if let Some(val) = initial {
                    state.set_value(val.to_owned(), w, cx);
                }
                state
            });
            watch_form_input(&field, cx);
            field
        };

        let http = config.and_then(|c| c.http_tunnel.as_ref());
        let proxy = config.and_then(|c| c.proxy.as_ref());
        let proxy_port_str = proxy.map_or_else(|| "1080".into(), |p| p.port.to_string());
        let conn_t = config
            .and_then(|c| c.connect_timeout_secs)
            .map(|n| n.to_string());
        let query_t = config
            .and_then(|c| c.query_timeout_secs)
            .map(|n| n.to_string());
        let keep_t = config.and_then(|c| c.keepalive_secs).map(|n| n.to_string());

        Self {
            http_enabled: http.is_some(),
            http_url: input(
                "https://tunnel.example.com:8443",
                http.map(|h| h.url.as_str()),
                false,
            ),
            http_auth: http.map_or(TunnelAuth::None, |h| h.auth),
            http_user: input(
                tr("Basic 用户名"),
                http.and_then(|h| h.username.as_deref()),
                false,
            ),
            http_secret: input(tr("留空保持现有密钥"), None, true),
            http_ca: input(
                tr("可选 CA 证书 PEM 路径"),
                http.and_then(|h| h.ca_cert.as_deref()),
                false,
            ),
            http_insecure: http.is_some_and(|h| h.insecure_skip_verify),

            proxy_enabled: proxy.is_some(),
            proxy_kind: proxy.map_or(ProxyKind::Socks5, |p| p.kind),
            proxy_host: input("127.0.0.1", proxy.map(|p| p.host.as_str()), false),
            proxy_port: input("1080", Some(&proxy_port_str), false),
            proxy_user: input(
                tr("可选用户名"),
                proxy.and_then(|p| p.username.as_deref()),
                false,
            ),
            proxy_password: input(tr("留空保持现有密码"), None, true),

            color: input(
                tr("#007769（留空随环境色）"),
                config.and_then(|c| c.color.as_deref()),
                false,
            ),
            connect_timeout: input(tr("默认"), conn_t.as_deref(), false),
            query_timeout: input(tr("默认"), query_t.as_deref(), false),
            keepalive: input(tr("默认"), keep_t.as_deref(), false),
            charset: input(
                tr("例如 utf8mb4 / UTF8"),
                config.and_then(|c| c.charset.as_deref()),
                false,
            ),
            init_sql: input(
                tr("连接建立后执行的 SQL（可选）"),
                config.and_then(|c| c.init_sql.as_deref()),
                false,
            ),
        }
    }

    pub(in crate::ui) fn clear_secrets(&self, w: &mut Window, cx: &mut Context<Workspace>) {
        self.http_secret
            .update(cx, |s, cx| s.set_value(String::new(), w, cx));
        self.proxy_password
            .update(cx, |s, cx| s.set_value(String::new(), w, cx));
    }

    pub(in crate::ui) fn apply_to(
        &self,
        config: &mut ConnectionConfig,
        cx: &App,
    ) -> Result<(Option<SecretString>, Option<SecretString>)> {
        let trimmed = |field: &Entity<InputState>| {
            let s = value(field, cx).trim().to_owned();
            (!s.is_empty()).then_some(s)
        };
        let mut tunnel_secret = None;
        if self.http_enabled && config.kind.info().is_networked() {
            let url = trimmed(&self.http_url).context(tr("请填写 HTTP 隧道地址"))?;
            let cfg = HttpTunnelConfig::builder()
                .url(url)
                .auth(self.http_auth)
                .username(trimmed(&self.http_user))
                .ca_cert(trimmed(&self.http_ca))
                .insecure_skip_verify(self.http_insecure)
                .build();
            cfg.check()?;
            config.http_tunnel = Some(cfg);
            tunnel_secret = trimmed(&self.http_secret).map(SecretString::from);
        } else {
            config.http_tunnel = None;
        }

        let mut proxy_password = None;
        if self.proxy_enabled && config.kind.info().is_networked() {
            let host = trimmed(&self.proxy_host).context(tr("请填写代理主机地址"))?;
            let port_raw = trimmed(&self.proxy_port).context(tr("请填写代理端口"))?;
            let port: u16 = port_raw.parse().context(tr("代理端口须为 1 到 65535"))?;
            let port = NonZeroU16::new(port).context(tr("代理端口不能为 0"))?;
            let cfg = ProxyConfig::builder()
                .kind(self.proxy_kind)
                .host(host)
                .port(port)
                .username(trimmed(&self.proxy_user))
                .build();
            cfg.check()?;
            config.proxy = Some(cfg);
            proxy_password = trimmed(&self.proxy_password).map(SecretString::from);
        } else {
            config.proxy = None;
        }

        if let Some(color) = trimmed(&self.color) {
            ensure!(
                parse_hex_color(&color).is_some(),
                tr("自定义颜色须为 #RRGGBB 十六进制格式")
            );
            config.color = Some(color.to_ascii_uppercase());
        } else {
            config.color = None;
        }
        config.connect_timeout_secs =
            parse_opt_u16(&self.connect_timeout, tr("连接超时"), 1, 300, cx)?;
        config.query_timeout_secs =
            parse_opt_u16(&self.query_timeout, tr("查询超时"), 1, 3600, cx)?;
        config.keepalive_secs = parse_opt_u16(&self.keepalive, tr("保活间隔"), 0, 600, cx)?;
        config.charset =
            trimmed(&self.charset).filter(|_| config.kind.info().has(ConnectionOption::Charset));
        config.init_sql =
            trimmed(&self.init_sql).filter(|_| config.kind.info().has(ConnectionOption::InitSql));
        Ok((tunnel_secret, proxy_password))
    }

    pub(super) fn has_transport(&self) -> bool {
        self.http_enabled || self.proxy_enabled
    }

    pub(super) fn has_custom_color(&self, cx: &App) -> bool {
        parse_hex_color(&value(&self.color, cx)).is_some()
    }

    pub(super) fn tunnel_fields(&self, cx: &mut Context<Workspace>) -> Div {
        let http_on = self.http_enabled;
        let proxy_on = self.proxy_enabled;
        let auth = self.http_auth;
        let pkind = self.proxy_kind;
        let insecure = self.http_insecure;

        column()
            .px_5()
            .py_4()
            .gap_3()
            .child(
                row().gap_2().child(
                    chip("http-tunnel-toggle")
                        .h(px(30.))
                        .border_1()
                        .border_color(line())
                        .when(http_on, |b| b.bg(selected()).text_color(accent()))
                        .child(glyph(if http_on { I::SquareCheck } else { I::Square }, 15.))
                        .child(tr("启用 HTTP/HTTPS 隧道"))
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.tunnel_form.http_enabled = !s.tunnel_form.http_enabled;
                            s.connection_settings_changed(cx);
                        })),
                ),
            )
            .when(http_on, |col| {
                col.child(field(tr("隧道地址"), &self.http_url))
                    .child(
                        row().gap_2().children(
                            [
                                (TunnelAuth::None, tr("无认证")),
                                (TunnelAuth::Basic, "Basic"),
                                (TunnelAuth::Bearer, "Bearer Token"),
                            ]
                            .into_iter()
                            .enumerate()
                            .map(|(ix, (mode, label))| {
                                chip(("tunnel-auth", ix))
                                    .h(px(28.))
                                    .border_1()
                                    .border_color(line())
                                    .when(auth == mode, |b| b.bg(selected()).text_color(accent()))
                                    .child(label)
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.tunnel_form.http_auth = mode;
                                        s.connection_settings_changed(cx);
                                    }))
                            }),
                        ),
                    )
                    .when(auth == TunnelAuth::Basic, |c| {
                        c.child(
                            row()
                                .gap_3()
                                .child(field(tr("用户名"), &self.http_user))
                                .child(field(tr("密码"), &self.http_secret)),
                        )
                    })
                    .when(auth == TunnelAuth::Bearer, |c| {
                        c.child(field("Bearer Token", &self.http_secret))
                    })
                    .child(
                        row()
                            .items_end()
                            .gap_3()
                            .child(field(tr("CA 证书（可选）"), &self.http_ca))
                            .child(
                                chip("http-tunnel-insecure")
                                    .h(px(32.))
                                    .border_1()
                                    .border_color(line())
                                    .when(insecure, |b| b.bg(selected()).text_color(warning()))
                                    .child(glyph(
                                        if insecure { I::SquareCheck } else { I::Square },
                                        15.,
                                    ))
                                    .child(tr("跳过证书校验"))
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.tunnel_form.http_insecure = !s.tunnel_form.http_insecure;
                                        s.connection_settings_changed(cx);
                                    })),
                            ),
                    )
            })
            .child(rule())
            .child(
                row().gap_2().child(
                    chip("proxy-toggle")
                        .h(px(30.))
                        .border_1()
                        .border_color(line())
                        .when(proxy_on, |b| b.bg(selected()).text_color(accent()))
                        .child(glyph(
                            if proxy_on { I::SquareCheck } else { I::Square },
                            15.,
                        ))
                        .child(tr("启用出站代理（SOCKS5 / HTTP）"))
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.tunnel_form.proxy_enabled = !s.tunnel_form.proxy_enabled;
                            s.connection_settings_changed(cx);
                        })),
                ),
            )
            .when(proxy_on, |col| {
                col.child(
                    row().gap_2().children(
                        [(ProxyKind::Socks5, "SOCKS5"), (ProxyKind::Http, "HTTP")]
                            .into_iter()
                            .enumerate()
                            .map(|(ix, (kind, label))| {
                                chip(("proxy-kind", ix))
                                    .h(px(28.))
                                    .border_1()
                                    .border_color(line())
                                    .when(pkind == kind, |b| b.bg(selected()).text_color(accent()))
                                    .child(label)
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.tunnel_form.proxy_kind = kind;
                                        s.connection_settings_changed(cx);
                                    }))
                            }),
                    ),
                )
                .child(
                    row()
                        .gap_3()
                        .child(field(tr("代理主机"), &self.proxy_host))
                        .child(div().w(px(110.)).child(field(tr("端口"), &self.proxy_port))),
                )
                .child(
                    row()
                        .gap_3()
                        .child(field(tr("用户名（可选）"), &self.proxy_user))
                        .child(field(tr("密码（可选）"), &self.proxy_password)),
                )
            })
    }

    pub(super) fn advanced_fields(&self, kind: &DatabaseKind, cx: &mut Context<Workspace>) -> Div {
        let current_color = value(&self.color, cx);
        column()
            .px_5()
            .py_4()
            .gap_3()
            .child(
                column()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(muted())
                            .child(tr("连接颜色")),
                    )
                    .child(
                        row()
                            .gap_2()
                            .children(COLOR_SWATCHES.into_iter().enumerate().map(|(ix, hex)| {
                                let active = current_color.eq_ignore_ascii_case(hex);
                                let rgba = parse_hex_color(hex).unwrap_or_else(accent);
                                div()
                                    .id(("conn-swatch", ix))
                                    .size(px(24.))
                                    .rounded_full()
                                    .bg(rgba)
                                    .cursor_pointer()
                                    .when(active, |d| d.border_2().border_color(ink()))
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.tunnel_form.color.update(cx, |input, cx| {
                                            input.set_value(hex.to_owned(), w, cx);
                                        });
                                        cx.notify();
                                    }))
                            }))
                            .child(div().w(px(150.)).child(Input::new(&self.color).small()))
                            .child(tool("clear-conn-color", I::X, tr("清除")).on_click(
                                cx.listener(|s, _, w, cx| {
                                    s.tunnel_form.color.update(cx, |input, cx| {
                                        input.set_value(String::new(), w, cx);
                                    });
                                    cx.notify();
                                }),
                            )),
                    ),
            )
            .child(
                row()
                    .gap_3()
                    .child(field(tr("连接超时（秒）"), &self.connect_timeout))
                    .child(field(tr("查询超时（秒）"), &self.query_timeout))
                    .child(field(tr("保活间隔（秒）"), &self.keepalive)),
            )
            .when(kind.info().has(ConnectionOption::Charset), |c| {
                c.child(field(tr("字符集覆盖（可选）"), &self.charset))
            })
            .when(kind.info().has(ConnectionOption::InitSql), |c| {
                c.child(field(tr("初始化 SQL（可选）"), &self.init_sql))
            })
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(muted())
                    .child(tr(
                        "分组字段支持使用 / 创建多级嵌套文件夹，例如 Prod/EU/Orders。"
                    )),
            )
    }
}

fn parse_opt_u16(
    field: &Entity<InputState>,
    label: &str,
    min: u16,
    max: u16,
    cx: &App,
) -> Result<Option<u16>> {
    let raw = value(field, cx);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let val: u16 = trimmed
        .parse()
        .with_context(|| tf!("{label}须为整数", "{label} must be an integer"))?;
    ensure!(
        (min..=max).contains(&val),
        tf!(
            "{label}须在 {min} 到 {max} 之间",
            "{label} must be from {min} to {max}"
        )
    );
    Ok(Some(val))
}
