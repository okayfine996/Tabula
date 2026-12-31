//! Direct destinations shared by Settings, the thread toolbar and the inline assistant.
use gpui_kit::component::ActiveTheme as _;

use super::*;
use crate::{
    config::ai::DefaultAgent,
    studio::agent::permission::Level,
    ui::{
        connections::ConnectionPage,
        preferences::{Page, section_heading, setting_row, setting_switch},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Section {
    General,
    Providers,
    External,
    Tools,
    Skills,
    Actions,
    Journal,
}

impl Section {
    pub(in crate::ui) const SUBPAGES: [Self; 6] = [
        Self::Providers,
        Self::External,
        Self::Tools,
        Self::Skills,
        Self::Actions,
        Self::Journal,
    ];

    pub(in crate::ui) fn info(self) -> (&'static str, I, &'static str) {
        match self {
            Self::General => ("ai-general-show", I::SlidersHorizontal, tr("Agent 设置")),
            Self::Providers => ("ai-providers-show", I::Server, tr("模型提供商")),
            Self::External => ("ai-external-show", I::Bot, tr("外部 Agent")),
            Self::Tools => ("ai-plugins-show", I::ShieldCheck, tr("工具与权限")),
            Self::Skills => ("ai-skills-show", I::BookOpen, tr("Agent 技能")),
            Self::Actions => ("ai-actions-show", I::Sparkles, tr("助手操作")),
            Self::Journal => ("ai-journal-show", I::ScrollText, tr("发送记录")),
        }
    }
}

impl Workspace {
    /// Open the requested AI page even when there is no database connection.
    pub(in crate::ui) fn ai_preferences(
        &mut self,
        section: Section,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_preferences(Page::Ai, w, cx);
        let link = if section == Section::Tools {
            self.agent_rules_target(cx)
                .map(|config| (config.id.clone(), config.name.clone()))
        } else {
            None
        };
        self.ai_panel.update(cx, |panel, cx| {
            panel.begin(section, w, cx);
            panel.permission_link = link;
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
        self.close_preferences(w, cx);
        self.edit_connection(&config, w, cx);
        self.connection_page = ConnectionPage::Agent;
        if let Some(focus) = &self.workspace_focus {
            w.focus(focus, cx);
        }
    }
}

impl AiPanel {
    pub(in crate::ui) fn section(&self) -> Section {
        self.section
    }

    pub(in crate::ui) fn detail_title(&self, cx: &App) -> Option<String> {
        match self.section {
            Section::Providers => self.form.as_ref().map(|form| {
                form.saved.as_ref().map_or_else(
                    || tr("添加模型配置").to_owned(),
                    |saved| tf!("编辑“{}”", "Edit “{}”", saved.name),
                )
            }),
            Section::External => self.external.alone.map(|kind| kind.name().to_owned()),
            Section::Actions => self.actions.read(cx).detail_title(),
            _ => None,
        }
    }

    /// A form or program has a list to return to. The list itself returns to AI preferences.
    pub(in crate::ui) fn back_to_list(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.form.is_some() {
            self.show_list(w, cx);
        } else if self.external.alone.take().is_some() {
            w.focus(&self.focus, cx);
            cx.notify();
        } else if self.section == Section::Actions && self.actions.read(cx).detail_title().is_some()
        {
            self.actions
                .update(cx, |actions, cx| actions.show_list(w, cx));
        } else {
            return false;
        }
        true
    }

    pub(super) fn section_page(&self, cx: &Context<Self>) -> Div {
        let body = match self.section {
            Section::Providers => self.profiles(cx),
            Section::General => self.general(cx),
            Section::External => self.external_list(cx),
            Section::Tools => self.permissions(cx),
            Section::Skills => self.skill_list(cx),
            Section::Actions => column().child(self.actions.clone()),
            Section::Journal => self.journal(cx),
        };
        column()
            .gap_3()
            .children(self.problem_at(Spot::Page))
            .child(body)
    }

    fn default_model(&self, cx: &Context<Self>) -> AnyElement {
        let Some(current) = self.saved.default_profile() else {
            return tool("ai-default-model", I::Plus, tr("配置提供商…"))
                .on_click(cx.listener(|_, _, _, cx| cx.emit(Section::Providers)))
                .into_any_element();
        };
        let name = format!("{} · {}", current.name, current.model);
        let trigger = Button::new("ai-default-model")
            .small()
            .dropdown_caret(true)
            .disabled(self.writing)
            .accessibility_label(name.clone())
            .tooltip(format!("{name} · {}", current.host()))
            .child(div().max_w(rems(15.)).truncate().child(name));
        ai_parts::model_dropdown(
            trigger,
            &self.saved,
            &current.id,
            |s, id, w, cx| s.write(move || ai::choose_default(&id), w, cx),
            |_, _, cx| cx.emit(Section::Providers),
            cx,
        )
    }

    fn default_agent(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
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
        let owner = cx.weak_entity();
        Button::new("ai-default-agent")
            .small()
            .dropdown_caret(true)
            .label(label(agent))
            .disabled(self.writing)
            .dropdown_menu(move |menu, _, _| {
                options.iter().copied().fold(menu, |menu, option| {
                    let owner = owner.clone();
                    menu.item(
                        PopupMenuItem::new(label(option))
                            .checked(option == agent)
                            .on_click(move |_, w, cx| {
                                let _ = owner.update(cx, |s, cx| {
                                    s.write(move || ai::set_default_agent(option), w, cx)
                                });
                            }),
                    )
                })
            })
    }

    fn preference_switch(
        &self,
        id: &'static str,
        title: &'static str,
        description: &'static str,
        checked: bool,
        save: fn(bool) -> anyhow::Result<AiSettings>,
        cx: &Context<Self>,
    ) -> Div {
        setting_row(
            title,
            description,
            setting_switch(id, title, checked)
                .disabled(self.writing)
                .on_change(cx.listener(move |s, &next, w, cx| {
                    s.write(move || save(next), w, cx);
                })),
            cx,
        )
    }

    fn management_link(section: Section, cx: &Context<Self>) -> Button {
        let (id, icon, title) = section.info();
        let color = cx.theme().muted_foreground;
        Button::new(id)
            .ghost()
            .small()
            .h(rems(2.375))
            .w_full()
            .px_2()
            .accessibility_label(title)
            .child(
                row()
                    .w_full()
                    .gap_2()
                    .child(glyph(icon, 15.).text_color(color))
                    .child(div().flex_1().text_sm().child(title))
                    .child(glyph(I::ChevronRight, 15.).text_color(color)),
            )
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(section)))
    }

    fn general(&self, cx: &Context<Self>) -> Div {
        let send_key = if cfg!(target_os = "macos") {
            tr("按 ⌘ Enter 发送，Enter 换行")
        } else {
            tr("按 Ctrl Enter 发送，Enter 换行")
        };
        column()
            .child(section_heading(tr("Agent 设置")))
            .child(setting_row(
                tr("新对话默认使用"),
                tr("自动选择优先使用 Tabula Agent。未配置模型时，使用已启用的外部 Agent。"),
                self.default_agent(cx),
                cx,
            ))
            .child(setting_row(
                tr("Tabula 默认模型"),
                "",
                self.default_model(cx),
                cx,
            ))
            .child(Self::management_link(Section::Providers, cx))
            .child(Self::management_link(Section::External, cx))
            .child(rule().my_4())
            .child(section_heading(tr("对话")))
            .child(self.preference_switch(
                "ai-open-in-tab",
                tr("始终在查询标签栏中打开新对话"),
                tr("默认在空间足够时并排显示查询和 Agent。已打开的对话会保持原布局。"),
                self.saved.open_as_tab(),
                ai::set_open_as_tab,
                cx,
            ))
            .child(self.preference_switch(
                "ai-send-modifier",
                send_key,
                "",
                self.saved.use_modifier_to_send(),
                ai::set_use_modifier_to_send,
                cx,
            ))
            .child(Self::management_link(Section::Skills, cx))
            .child(Self::management_link(Section::Actions, cx))
            .child(rule().my_4())
            .child(section_heading(tr("隐私与权限")))
            .child(self.preference_switch(
                "ai-schema-only",
                tr("新对话从仅结构模式开始"),
                tr("关闭时沿用连接的默认权限。读写模式需要在对话中手动选择。"),
                self.saved.schema_only(),
                ai::set_schema_only,
                cx,
            ))
            .child(self.preference_switch(
                "ai-preview",
                tr("每次发送前预览"),
                tr("显示将要发送的全文，确认后才发送。开启预览时只能使用 Tabula Agent。"),
                self.saved.previews(),
                ai::set_preview,
                cx,
            ))
            .child(setting_row(
                tr("发送授权"),
                tr("下次向任何服务发送数据库内容前重新询问。正在运行的请求会继续。"),
                tool("ai-reset-consent", I::ShieldCheck, tr("撤回发送授权"))
                    .disabled(self.writing || !self.saved.has_consent())
                    .on_click(cx.listener(|s, _, w, cx| s.write(ai::reset_consent, w, cx))),
                cx,
            ))
            .child(Self::management_link(Section::Tools, cx))
            .child(Self::management_link(Section::Journal, cx))
    }

    fn permissions(&self, cx: &Context<Self>) -> Div {
        column()
            .gap_3()
            .child(section_heading(tr("连接权限")))
            .children(Level::ALL.map(|level| {
                row()
                    .gap_3()
                    .child(
                        div()
                            .w(rems(7.))
                            .flex_none()
                            .font_medium()
                            .child(level.name()),
                    )
                    .child(note(level.explanation()).flex_1())
            }))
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
            .child(div().border_b_1().border_color(line()))
            .child(section_heading(tr("插件工具")))
            .child(self.plugin_list(cx))
    }

    pub(in crate::ui) fn provider_button(&self, provider: &str) -> Option<FocusHandle> {
        SERVICES
            .iter()
            .zip(&self.provider_buttons)
            .find(|((name, _), _)| *name == provider)
            .map(|(_, button)| button.clone())
    }

    /// Open a provider with its endpoint already filled. Keys are still looked up by endpoint.
    pub(super) fn provider_catalog(&self, cx: &Context<Self>) -> Div {
        column()
            .mt_1()
            .child(section_heading(tr("配置提供商")))
            .children(SERVICES.into_iter().zip(&self.provider_buttons).map(
                |((name, endpoint), button)| {
                    let count = self
                        .saved
                        .profiles()
                        .iter()
                        .filter(|profile| profile.endpoint == endpoint)
                        .count();
                    row()
                        .gap_2()
                        .py_2()
                        .border_b_1()
                        .border_color(hairline())
                        .child(glyph(I::Server, 15.).text_color(muted()))
                        .child(
                            column()
                                .flex_1()
                                .min_w_0()
                                .child(name)
                                .child(note(endpoint)),
                        )
                        .when(count > 0, |bar| bar.child(note(model_count(count))))
                        .child(
                            tool(
                                SharedString::from(format!("ai-configure-{name}")),
                                I::Plus,
                                if count > 0 {
                                    tr("添加模型")
                                } else {
                                    tr("配置")
                                },
                            )
                            .track_focus(button)
                            .accessibility_label(tf!("配置 {name}", "Configure {name}"))
                            .disabled(self.writing)
                            .on_click(cx.listener(
                                move |s, _, w, cx| {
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
                                },
                            )),
                        )
                },
            ))
    }
}

fn note(text: impl Into<SharedString>) -> Div {
    div().text_xs().text_color(muted()).child(text.into())
}
