//! Direct destinations shared by Settings, the thread toolbar and the inline assistant.
use super::*;
use crate::{
    config::ai::{AgentDock, DefaultAgent, DefaultMode},
    studio::agent::permission::Level,
    ui::connections::ConnectionPage,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Section {
    General,
    Panel,
    Context,
    Inline,
    Providers,
    Profiles,
    External,
    Tools,
    Sharing,
    Skills,
    Instructions,
    Actions,
    Journal,
}

impl Section {
    pub(in crate::ui) const ALL: [Self; 13] = [
        Self::General,
        Self::Providers,
        Self::External,
        Self::Panel,
        Self::Context,
        Self::Inline,
        Self::Profiles,
        Self::Tools,
        Self::Sharing,
        Self::Instructions,
        Self::Skills,
        Self::Actions,
        Self::Journal,
    ];

    pub(in crate::ui) const fn destination(self) -> (&'static str, &'static str) {
        match self {
            Self::General => ("ai-general-show", "Agent 设置"),
            Self::Panel => ("ai-panel-show", "Agent 面板"),
            Self::Context => ("ai-context-show", "上下文与用量"),
            Self::Inline => ("ai-inline-show", "行内助手"),
            Self::Providers => ("ai-providers-show", "模型提供商"),
            Self::External => ("ai-external-show", "外部 Agent"),
            Self::Profiles => ("ai-profiles-show", "Agent 方案"),
            Self::Tools => ("ai-plugins-show", "工具与权限"),
            Self::Sharing => ("ai-sharing-show", "数据共享"),
            Self::Skills => ("ai-skills-show", "Agent 技能"),
            Self::Instructions => ("ai-instructions-show", "常驻指令"),
            Self::Actions => ("ai-actions-show", "助手操作"),
            Self::Journal => ("ai-journal-show", "发送记录"),
        }
    }
}

impl Workspace {
    /// Filtering must not dismiss the selected section or reload its drafts.
    pub(in crate::ui) fn preview_ai_preferences(
        &self,
        matches: &[Section],
        cx: &mut Context<Self>,
    ) {
        let panel = self.ai_panel.read(cx);
        let preview = if self.preferences_page == 3 && matches.contains(&panel.section) {
            None
        } else {
            matches.first().copied()
        };
        if preview == panel.preview {
            return;
        }
        let section = preview.unwrap_or(panel.section);
        let link = self.permission_link(section, cx);
        let sharing = self.sharing_for(section, cx);
        self.ai_panel.update(cx, |panel, cx| {
            panel.preview = preview;
            panel.permission_link = link;
            panel.sharing = sharing;
            if let Some(section) = preview {
                panel.load_section(section, cx);
            }
            cx.notify();
        });
    }

    fn permission_link(&self, section: Section, cx: &App) -> Option<(String, String)> {
        if section != Section::Tools {
            return None;
        }
        self.agent_rules_target(cx)
            .map(|config| (config.id.clone(), config.name.clone()))
    }

    /// Open the requested AI page even when there is no database connection.
    pub(in crate::ui) fn ai_preferences(
        &mut self,
        section: Section,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_preferences(3, w, cx);
        let link = self.permission_link(section, cx);
        let sharing = self.sharing_for(section, cx);
        self.ai_panel.update(cx, |panel, cx| {
            panel.begin(section, w, cx);
            panel.permission_link = link;
            panel.sharing = sharing;
        });
    }

    pub(in crate::ui) fn edit_agent_rules(
        &mut self,
        id: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(config) = self
            .agent_rules_target(cx)
            .filter(|config| config.id == id)
            .cloned()
        else {
            self.ai_preferences(Section::Tools, w, cx);
            return;
        };
        self.close_settings_window(cx);
        w.activate_window();
        self.edit_connection(&config, w, cx);
        self.connection_page = ConnectionPage::Agent;
        if let Some(focus) = &self.workspace_focus {
            w.focus(focus, cx);
        }
    }
}

impl AiPanel {
    pub(in crate::ui) fn section(&self) -> Section {
        self.preview.unwrap_or(self.section)
    }

    pub(super) fn section_page(&self, cx: &Context<Self>) -> Div {
        let section = self.section();
        let body = match section {
            Section::Providers => self.profiles(cx),
            Section::General => self.general(cx),
            Section::Panel => self.panel_options(cx),
            Section::Context => self.context_options(cx),
            Section::Inline => self.inline_options(cx),
            Section::External => self.external_list(cx),
            Section::Profiles => self.agent_profiles(cx),
            Section::Tools => self.permissions(cx),
            Section::Sharing => self.sharing_list(cx),
            Section::Skills => self.skill_list(cx),
            Section::Instructions => self.instruction_list(cx),
            Section::Actions => column().child(self.actions.clone()),
            Section::Journal => self.journal(cx),
        };
        column()
            .gap_3()
            .child(page_heading(tr(section.destination().1)))
            .children(self.problem_at(Spot::Page))
            .child(body)
    }

    pub(super) fn default_model(&self, cx: &Context<Self>) -> AnyElement {
        let Some(current) = self.saved.default_profile() else {
            return setting_button("ai-default-model", tr("配置提供商…"))
                .on_click(cx.listener(|s, _, w, cx| s.begin(Section::Providers, w, cx)))
                .into_any_element();
        };
        let name = format!("{} · {}", current.name, current.model);
        let trigger = menu_button("ai-default-model", tr("Tabula 默认模型"), name.clone())
            .disabled(self.writing)
            .tooltip(format!("{name} · {}", current.host()));
        ai_parts::model_dropdown(
            trigger,
            &self.saved,
            &current.id,
            |s, id, _, cx| s.write(move || ai::choose_default(&id), cx),
            |s, w, cx| s.begin(Section::Providers, w, cx),
            cx,
        )
    }

    fn feature_model(
        &self,
        id: &'static str,
        label: &'static str,
        follow: &'static str,
        preferred: Option<&Profile>,
        save: fn(Option<&ProfileId>) -> anyhow::Result<AiSettings>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let active = preferred.map_or(follow, |p| p.name.as_str());
        let current = preferred.map(|p| p.id.clone());
        let choices = ai_parts::ordered_profiles(&self.saved)
            .into_iter()
            .map(|p| {
                let name = format!("{} · {} · {}", p.name, p.model, p.host());
                (p.id.clone(), name, p.target().is_ok())
            })
            .collect::<Vec<_>>();
        let owner = cx.weak_entity();
        let trigger = menu_button(id, label, active.to_owned()).disabled(self.writing);
        ai_parts::choice_menu(id, trigger, move |menu| {
            let reset = owner.clone();
            let menu = menu
                .scrollable(true)
                .item(
                    PopupMenuItem::new(follow)
                        .checked(current.is_none())
                        .on_click(move |_, _, cx| {
                            let _ = reset.update(cx, |s, cx| s.write(move || save(None), cx));
                        }),
                )
                .separator();
            choices.iter().fold(menu, |menu, (id, title, valid)| {
                let owner = owner.clone();
                let id = id.clone();
                menu.item(
                    PopupMenuItem::new(title.clone())
                        .checked(current.as_ref() == Some(&id))
                        .disabled(!valid)
                        .on_click(move |_, _, cx| {
                            let id = id.clone();
                            let _ = owner.update(cx, |s, cx| s.write(move || save(Some(&id)), cx));
                        }),
                )
            })
        })
    }

    pub(super) fn title_model(&self, cx: &Context<Self>) -> Option<Div> {
        self.saved.default_profile()?;
        let label = by_locale("对话标题模型", "Thread title model");
        let menu = self.feature_model(
            "ai-thread-summary-model",
            label,
            by_locale("跟随当前对话", "Use thread model"),
            self.saved.thread_summary_model(),
            ai::set_thread_summary_model,
            cx,
        );
        Some(setting_item(
            label,
            by_locale(
                "手动和自动生成标题时使用。若服务地址或凭据配置不同，仍用当前对话的模型。",
                "Used for manual and automatic titles. Threads with a different service URL or \
                 credential setting keep using their own model.",
            ),
            None,
            menu,
        ))
    }

    pub(super) fn inline_models(&self, cx: &Context<Self>) -> Option<Div> {
        let global = self.saved.default_profile()?;
        let preferred = self.saved.inline_model();
        let primary = preferred.unwrap_or(global);
        let default = self.feature_model(
            "ai-inline-model",
            tr("行内首选模型"),
            tr("跟随 Tabula 默认模型"),
            preferred,
            ai::set_inline_model,
            cx,
        );
        let choices = ai_parts::ordered_profiles(&self.saved)
            .into_iter()
            .map(|p| {
                let title = format!("{} · {} · {}", p.name, p.model, p.host());
                let selected = self.saved.inline_alternatives().any(|m| m.id == p.id);
                (p.id.clone(), title, p.target().is_ok(), selected)
            })
            .collect::<Vec<_>>();
        let owner = cx.weak_entity();
        let primary_id = primary.id.clone();
        let names = self
            .saved
            .inline_alternatives()
            .filter(|p| p.id != primary_id)
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>();
        let full = names.len() >= ai::MAX_INLINE_ALTERNATIVES;
        let label = if names.is_empty() {
            tr("不比较").to_owned()
        } else {
            names.join(tr("、"))
        };
        let trigger = menu_button("ai-inline-compare", tr("额外比较模型"), label)
            .disabled(self.writing || choices.len() < 2);
        let compare = ai_parts::choice_menu("ai-inline-compare", trigger, move |menu| {
            choices.iter().filter(|(id, ..)| *id != primary_id).fold(
                menu.scrollable(true),
                |menu, (id, title, valid, checked)| {
                    let owner = owner.clone();
                    let id = id.clone();
                    let enabled = !checked;
                    menu.item(
                        PopupMenuItem::new(title.clone())
                            .checked(*checked)
                            .disabled(enabled && (!valid || full))
                            .on_click(move |_, _, cx| {
                                let id = id.clone();
                                let _ = owner.update(cx, |s, cx| {
                                    s.write(move || ai::set_inline_alternative(&id, enabled), cx)
                                });
                            }),
                    )
                },
            )
        });
        Some(
            column()
                .child(section_header(tr("生成模型")))
                .child(setting_item(
                    tr("行内首选模型"),
                    tr("在 SQL 编辑器中生成和修改语句。对话的模型保持不变。"),
                    None,
                    default,
                ))
                .child(setting_item(
                    tr("额外比较模型"),
                    tr("最多再选两个模型。每个模型会收到相同的内容，发送前可核对所有接收方。"),
                    None,
                    compare,
                )),
        )
    }

    fn general(&self, cx: &Context<Self>) -> Div {
        let agent = self.saved.default_agent();
        let label = |option| match option {
            DefaultAgent::Automatic => tr("自动选择"),
            DefaultAgent::Tabula => "Tabula Agent",
            DefaultAgent::External(kind) => kind.vendor(),
        };
        let mut options = vec![DefaultAgent::Automatic, DefaultAgent::Tabula];
        options.extend(
            self.saved
                .external()
                .keys()
                .copied()
                .map(DefaultAgent::External),
        );
        let choice = self.choice_menu(
            "ai-default-agent",
            tr("新对话默认使用"),
            agent,
            options
                .into_iter()
                .map(|option| (option, label(option).to_owned())),
            |option, s, cx| s.write(move || ai::set_default_agent(option), cx),
            cx,
        );
        let placement = self.choice_menu(
            "ai-agent-dock",
            tr("新对话位置"),
            self.saved.dock,
            [
                (AgentDock::Right, tr("右侧")),
                (AgentDock::Left, tr("左侧")),
                (AgentDock::Bottom, tr("底部")),
                (AgentDock::Tab, tr("查询标签栏")),
            ]
            .map(|(value, text)| (value, text.to_owned())),
            |option, s, cx| s.write(move || ai::set_dock(option), cx),
            cx,
        );
        let send_key = if cfg!(target_os = "macos") {
            tr("按 ⌘ Enter 发送，Enter 换行")
        } else {
            tr("按 Ctrl Enter 发送，Enter 换行")
        };
        let toggle = self.toggles(cx);
        column()
            .child(self.ai_switch(cx))
            .child(section_header(by_locale("新对话", "New Threads")).mt_2())
            .child(setting_item(
                tr("新对话默认使用"),
                tr("自动选择优先使用 Tabula Agent。未配置模型时，使用已启用的外部 Agent。"),
                None,
                choice,
            ))
            .child(setting_item(
                tr("Tabula 默认模型"),
                by_locale(
                    "新对话优先使用默认方案指定的模型。行内助手可单独指定模型。",
                    "New threads use this model unless their Agent profile specifies one. The \
                     inline assistant has its own selection.",
                ),
                None,
                self.default_model(cx),
            ))
            .child(setting_item(
                tr("新对话位置"),
                by_locale(
                    "优先复用已有分栏。空间不足时，在查询标签栏中打开。",
                    "Reuse existing panes. When space is limited, open a tab next to the query.",
                ),
                None,
                placement,
            ))
            .child(toggle(
                "ai-send-modifier",
                send_key,
                by_locale(
                    "关闭时按 Enter 发送，按 Shift Enter 换行。",
                    "When off, Enter sends and Shift Enter inserts a new line.",
                ),
                self.saved.use_modifier_to_send(),
                ai::set_use_modifier_to_send,
            ))
            .child(section_header(by_locale("数据与权限", "Data & Permissions")).mt_5())
            .child(setting_item(
                tr("新对话默认权限"),
                by_locale(
                    "跟随连接时，生产库和只读连接从仅结构开始。写入需在对话中单独选择。",
                    "Connection defaults start protected and read-only databases in Structure \
                     only. Enable writes in the thread.",
                ),
                None,
                self.choice_menu(
                    "ai-default-mode",
                    tr("新对话默认权限"),
                    self.saved.default_mode,
                    [
                        (DefaultMode::Connection, tr("跟随连接")),
                        (DefaultMode::Schema, Level::Schema.name()),
                        (DefaultMode::Minimal, Level::Minimal.name()),
                    ]
                    .map(|(mode, name)| (mode, name.to_owned())),
                    |mode, s, cx| s.write(move || ai::set_default_mode(mode), cx),
                    cx,
                ),
            ))
            .child(setting_item(
                tr("数据共享"),
                by_locale(
                    "设置发送前预览，查看和撤回各数据库已授予的发送权限。",
                    "Preview requests and review or revoke sharing permissions by database.",
                ),
                None,
                setting_button("ai-open-sharing", by_locale("管理授权", "Manage sharing"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(Section::Sharing))),
            ))
    }

    fn permissions(&self, cx: &Context<Self>) -> Div {
        column()
            .gap_3()
            .child(note(tr(
                "每个连接的询问规则和生产库写入许可在编辑连接时设置。\
                 更改对话模式不会解除连接限制。",
            )))
            .when_some(self.permission_link.clone(), |page, (id, name)| {
                let label = tf!(
                    "编辑“{name}”的 Agent 权限",
                    "Edit Agent access for “{name}”"
                );
                page.child(
                    row().child(
                        tool("ai-edit-connection-rules", I::ShieldCheck, label).on_click(
                            cx.listener(move |_, _, _, cx| cx.emit(EditRules(id.clone()))),
                        ),
                    ),
                )
            })
            .child(self.tool_options(cx))
            .child(section_header(tr("插件工具")).mt_2())
            .child(self.plugin_list(cx))
            .child(section_header(by_locale("对话模式", "Thread Modes")))
            .children(Level::ALL.map(|level| {
                row()
                    .gap_3()
                    .child(div().min_w(rems(5.)).font_medium().child(level.name()))
                    .child(note(level.explanation()).flex_1())
            }))
    }

    /// Open a provider with its endpoint already filled. Keys are still looked up by endpoint.
    pub(super) fn provider_catalog(&self, cx: &Context<Self>) -> Div {
        column()
            .mt_5()
            .child(section_header(tr("配置提供商")))
            .children(SERVICES.map(|(name, endpoint)| {
                let count = self
                    .saved
                    .profiles()
                    .iter()
                    .filter(|profile| profile.endpoint == endpoint)
                    .count();
                setting_item(
                    name,
                    endpoint,
                    None,
                    row()
                        .gap_2()
                        .when(count > 0, |bar| bar.child(note(model_count(count))))
                        .child(
                            Button::new(format!("ai-configure-{name}"))
                                .small()
                                .h_7()
                                .px_2()
                                .text_sm()
                                .label(if count > 0 {
                                    tr("添加模型")
                                } else {
                                    tr("配置")
                                })
                                .accessibility_label(tf!("配置 {name}", "Configure {name}"))
                                .disabled(self.writing)
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.open(None, w, cx);
                                    if s.form.is_some() {
                                        s.endpoint.update(cx, |input, cx| {
                                            input.set_value(endpoint, w, cx)
                                        });
                                        let input = if endpoint == NEW_ENDPOINT {
                                            &s.model
                                        } else {
                                            &s.key
                                        };
                                        input.update(cx, |input, cx| input.focus(w, cx));
                                    }
                                })),
                        ),
                )
            }))
    }
}

fn note(text: impl Into<SharedString>) -> Div {
    div().text_xs().text_color(muted()).child(text.into())
}
