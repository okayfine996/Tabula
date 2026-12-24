use super::*;
use crate::{
    config::redis::{Mode, Options, address},
    i18n::tr,
};

pub(in crate::ui) struct RedisForm {
    pub(super) mode: usize,
    service: Entity<InputState>,
    seeds: Entity<InputState>,
    auth: bool,
}
impl RedisForm {
    pub(in crate::ui) fn new(
        query: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let options = Options::parse(query).unwrap_or_default();
        let (mode, name, auth) = match options.mode {
            Mode::Cluster => (1, String::new(), true),
            Mode::Sentinel { service, auth } => (2, service, auth),
            Mode::Direct => (0, String::new(), true),
        };
        let nodes = options
            .nodes
            .iter()
            .map(|(h, p)| address(h, *p))
            .collect::<Vec<_>>()
            .join(", ");
        let mut input = |hint: &'static str, value: String| {
            let input = cx.new(|cx| {
                let mut state = InputState::new(w, cx).placeholder(hint);
                state.set_value(value, w, cx);
                state
            });
            watch_form_input(&input, cx);
            input
        };
        Self {
            mode,
            service: input(tr("如 mymaster"), name),
            seeds: input("db2:6379, db3:6379", nodes),
            auth,
        }
    }

    pub(super) fn options(&self, cx: &App) -> Vec<(&'static str, String)> {
        let mut pairs = match self.mode {
            1 => vec![("cluster", "true".into())],
            2 => vec![
                ("sentinel", value(&self.service, cx).trim().to_string()),
                (
                    "sentinelAuth",
                    if self.auth { "same" } else { "none" }.into(),
                ),
            ],
            _ => return vec![],
        };
        pairs.extend(
            value(&self.seeds, cx)
                .split([',', '，', ';', '\n'])
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(|v| ("node", v.to_string())),
        );
        pairs
    }

    pub(super) fn topology(&self, cx: &Context<Workspace>) -> Div {
        let mut modes = row().gap_1().child(
            div()
                .text_xs()
                .text_color(subtext())
                .mr_2()
                .child(tr("连接模式")),
        );
        for (index, name) in [tr("单机"), "Cluster", "Sentinel"].into_iter().enumerate() {
            modes = modes.child(
                chip(("redis-mode", index))
                    .when(self.mode == index, |b| {
                        b.bg(selected()).text_color(accent()).font_medium()
                    })
                    .child(name)
                    .on_click(cx.listener(move |s, _, w, cx| {
                        let Some(form) = s.redis_form.as_mut() else {
                            return;
                        };
                        let old_port = if form.mode == 2 { "26379" } else { "6379" };
                        form.mode = index;
                        if value(&s.fields.connection_port, cx).trim() == old_port {
                            let port = &s.fields.connection_port;
                            port.update(cx, |i, cx| {
                                i.set_value(if index == 2 { "26379" } else { "6379" }, w, cx)
                            });
                        }
                        if index == 1 {
                            let input = &s.fields.connection_database;
                            input.update(cx, |s, cx| s.set_value("0", w, cx));
                        }
                        s.overlay_feedback = None;
                        s.form_revision += 1;
                        s.form_test = None;
                        cx.notify();
                    })),
            );
        }
        modes.when(self.mode == 1, |m| {
            m.child(div().flex_1())
                .child(div().text_xs().text_color(muted()).child(tr("数据库 0")))
        })
    }

    pub(super) fn extra(&self, cx: &Context<Workspace>) -> Div {
        let sentinel = self.mode == 2;
        column()
            .gap_3()
            .when(sentinel, |v| {
                v.child(
                    row()
                        .items_end()
                        .gap_3()
                        .child(field(tr("服务名"), &self.service))
                        .child(
                            chip("sentinel-auth")
                                .h(px(32.))
                                .child(glyph(
                                    if self.auth { I::SquareCheck } else { I::Square },
                                    15.,
                                ))
                                .when(self.auth, |b| b.text_color(accent()))
                                .child(tr("哨兵使用相同凭据"))
                                .on_click(cx.listener(|s, _, _, cx| {
                                    if let Some(form) = &mut s.redis_form {
                                        form.auth = !form.auth;
                                    }
                                    s.overlay_feedback = None;
                                    s.form_revision += 1;
                                    s.form_test = None;
                                    cx.notify()
                                })),
                        ),
                )
            })
            .child(field(
                if sentinel {
                    tr("备用 Sentinel 地址（可选）")
                } else {
                    tr("备用节点地址（可选）")
                },
                &self.seeds,
            ))
            .child(div().text_xs().text_color(muted()).child(if sentinel {
                tr("使用逗号分隔地址。取消勾选时，哨兵无需认证，数据节点仍使用上方凭据。")
            } else {
                tr("使用逗号分隔地址。请确认集群公布的各主节点均可直连。")
            }))
    }
}
