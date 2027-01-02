//! Per-service sharing grants. Show current connection names only for the exact approved target.
use super::*;
use crate::{ai::external::Kind, config::ai::Consent};

const PAGE_SIZE: usize = 6;

pub(super) fn filter_hint() -> &'static str {
    by_locale(
        "筛选数据库、服务或入口",
        "Filter by database, service or feature",
    )
}

#[derive(Default)]
pub(super) struct Sharing {
    targets: BTreeMap<String, String>,
    pub(super) current: Option<String>,
    page: usize,
}

impl Workspace {
    pub(super) fn sharing_for(&self, section: Section, cx: &App) -> Sharing {
        let grants = self.settings_snapshot.ai.grants();
        let instructions = section == Section::Instructions;
        if !instructions && (section != Section::Sharing || grants.is_empty()) {
            return Sharing::default();
        }
        let selected = instructions.then(|| self.ai_settings_target(cx)).flatten();
        let ids = grants
            .iter()
            .map(|g| g.connection.as_str())
            .collect::<BTreeSet<_>>();
        let open = self
            .open_sessions()
            .filter_map(|s| s.active.as_ref().map(|a| &a.config));
        let targets = self
            .configs
            .iter()
            .chain(open)
            .chain(selected.as_ref())
            .filter(|config| instructions || ids.contains(config.id.as_str()))
            .map(|config| {
                let database = config.target_name();
                let title = if database.is_empty() {
                    config.name.clone()
                } else {
                    format!("{} · {database}", config.name)
                };
                (Consent::target_key(config), title)
            })
            .collect();
        Sharing {
            targets,
            current: selected.as_ref().map(Consent::target_key),
            page: 0,
        }
    }
}

impl Sharing {
    pub(super) fn clear_page(&mut self) {
        self.page = 0;
    }

    pub(super) fn title(&self, target: &str) -> String {
        self.targets.get(target).cloned().unwrap_or_else(|| {
            let key = target.get(..8).unwrap_or_default();
            tf!(
                "未连接或已更改的目标 · {key}",
                "Offline or changed target · {key}"
            )
        })
    }
}

impl AiPanel {
    fn grant_description(&self, grant: &Consent) -> (String, String) {
        let connection = self.sharing.title(&grant.target);
        let recipient =
            Kind::by_key(&grant.service).map_or(grant.service.as_str(), |kind| kind.name());
        let role = match grant.agent.as_deref() {
            None => tr("行内助手").to_owned(),
            Some(_) if grant.minimal => format!("Agent · {}", tr("仅对话")),
            Some("") => "Agent".to_owned(),
            Some(env) => format!("Agent · {env}"),
        };
        (connection, format!("{role} · {recipient}"))
    }

    fn grant_row(&self, grant: &Consent, cx: &Context<Self>) -> Div {
        let (connection, description) = self.grant_description(grant);
        let origin = if grant.minimal {
            "minimal"
        } else if grant.agent.is_some() {
            "agent"
        } else {
            "inline"
        };
        let id = format!("ai-revoke-{}-{origin}-{}", grant.target, grant.service);
        let hint = tf!(
            "撤回“{connection}”的授权 · {description}",
            "Revoke sharing for {connection} · {description}"
        );
        let grant = grant.clone();
        setting_item(
            connection,
            description,
            None,
            setting_button(id, tr("撤回授权"))
                .accessibility_label(hint)
                .disabled(self.writing)
                .on_click(cx.listener(move |s, _, w, cx| {
                    // The focused button leaves the tree when the write completes.
                    w.focus(&s.focus, cx);
                    let grant = grant.clone();
                    s.write(move || ai::revoke(&grant), cx);
                })),
        )
    }

    pub(super) fn sharing_list(&self, cx: &Context<Self>) -> Div {
        let all = self.saved.grants();
        let total = all.len();
        let filter = self.sharing_filter.read(cx).value().to_lowercase();
        let terms = filter.split_whitespace().collect::<Vec<_>>();
        let grants = all
            .iter()
            .filter(|grant| {
                if terms.is_empty() {
                    return true;
                }
                let (connection, detail) = self.grant_description(grant);
                let label = format!("{connection} {detail}").to_lowercase();
                terms.iter().all(|term| label.contains(term))
            })
            .collect::<Vec<_>>();
        let count = grants.len();
        let last = count.saturating_sub(1) / PAGE_SIZE;
        let page = self.sharing.page.min(last);
        let title = if terms.is_empty() {
            tf!("发送授权 · {count}", "Sharing permissions · {count}")
        } else {
            tf!(
                "发送授权 · {count} / {total}",
                "Sharing permissions · {count} / {total}"
            )
        };
        let heading = row()
            .justify_between()
            .child(
                section_header(title.clone())
                    .flex_1()
                    .id("ai-grants-title")
                    .test_support()
                    .role(Role::Heading)
                    .aria_label(title),
            )
            .when(last > 0, |bar| {
                bar.child(
                    row()
                        .gap_1()
                        .child(
                            icon_btn("ai-grants-prev", I::ArrowLeft, tr("上一页"))
                                .disabled(page == 0)
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.sharing.page = page.saturating_sub(1);
                                    cx.notify();
                                })),
                        )
                        .child(div().text_xs().text_color(muted()).child(format!(
                            "{} / {}",
                            page + 1,
                            last + 1
                        )))
                        .child(
                            icon_btn("ai-grants-next", I::ArrowRight, tr("下一页"))
                                .disabled(page == last)
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.sharing.page = (page + 1).min(last);
                                    cx.notify();
                                })),
                        ),
                )
            });
        let hint = if all.is_empty() {
            by_locale(
                "没有已保存的授权。首次向服务发送数据库内容前会先询问。",
                "No saved grants. You’ll be asked before sharing database content with a service.",
            )
        } else {
            by_locale(
                "撤回后，下次向该服务发送内容前会重新询问。已发出的请求会继续。",
                "Revoking a grant asks again next time. Requests already in progress continue.",
            )
        };
        column()
            .gap_2()
            .child(self.toggles(cx)(
                "ai-preview",
                tr("每次发送前预览"),
                by_locale(
                    "发送前确认 Tabula Agent 和行内助手的请求。开启后暂停使用外部 Agent。",
                    "Preview Tabula Agent and inline requests. External agents are unavailable \
                     while this is on.",
                ),
                self.saved.previews(),
                ai::set_preview,
            ))
            .child(setting_item(
                by_locale("撤回全部授权", "Revoke all permissions"),
                by_locale(
                    "下次发送前重新询问，包括当前筛选未显示的授权。",
                    "Ask again before sharing, including for grants hidden by the filter.",
                ),
                None,
                setting_button("ai-reset-consent", tr("撤回发送授权"))
                    .disabled(self.writing || all.is_empty())
                    .on_click(cx.listener(|s, _, w, cx| {
                        w.focus(&s.focus, cx);
                        s.write(ai::reset_consent, cx);
                    })),
            ))
            .child(heading.mt_2())
            .child(div().text_xs().text_color(muted()).child(hint))
            .when(!all.is_empty(), |col| {
                col.child(
                    Input::new(&self.sharing_filter)
                        .aria_label(filter_hint())
                        .cleanable(true)
                        .prefix(glyph(I::Search, 14.)),
                )
            })
            .when(!all.is_empty() && grants.is_empty(), |col| {
                col.child(ai_parts::caption_text(
                    "ai-filter-empty",
                    by_locale("没有匹配的授权", "No matching permissions"),
                ))
            })
            .children(
                grants
                    .into_iter()
                    .skip(page * PAGE_SIZE)
                    .take(PAGE_SIZE)
                    .map(|g| self.grant_row(g, cx)),
            )
    }
}
