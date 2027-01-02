//! Edit a native Agent's starting model and tool selection as one local draft.
use std::iter;

use super::{super::agent::words::tools_summary, options::available_tools, *};
use crate::config::ai::{
    ToolPolicy,
    agent_profiles::{self as profiles, AgentProfile, Id, MAX_PROFILES, Tools},
};

pub(super) struct Editor {
    original: Option<AgentProfile>,
    name: Entity<InputState>,
    draft: AgentProfile,
    removing: bool,
}

impl Editor {
    pub(super) fn id(&self) -> EntityId {
        self.name.entity_id()
    }
}

impl AiPanel {
    fn edit_profile(
        &mut self,
        source: Option<&AgentProfile>,
        copy: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let original = source.filter(|_| !copy).cloned();
        let id = if let Some(profile) = &original {
            profile.id.clone()
        } else {
            match Id::random() {
                Ok(id) => id,
                Err(error) => {
                    self.fail(Spot::Page, error_text(&error), cx);
                    return;
                }
            }
        };
        let draft = AgentProfile {
            id,
            name: source.map_or_else(String::new, |p| {
                if copy {
                    let base = p.name.chars().take(32).collect::<String>();
                    tf!("{base} 副本", "{base} copy")
                } else {
                    p.name.clone()
                }
            }),
            model: source.and_then(|p| p.model.clone()),
            tools: source.map_or_else(Tools::structure_only, |p| p.tools),
        };
        let name = cx.new(|cx| InputState::new(w, cx));
        name.update(cx, |input, cx| {
            input.set_placeholder(by_locale("例如，查询分析", "e.g. Query analysis"), w, cx);
            input.set_value(draft.name.clone(), w, cx);
            input.focus(w, cx);
            input.select_all(w, cx);
        });
        cx.subscribe(&name, |s, name, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(form) = &mut s.profile_form
                && form.name == name
            {
                form.removing = false;
                s.problem = None;
                cx.notify();
            }
        })
        .detach();
        self.problem = None;
        self.profile_form = Some(Editor {
            original,
            name,
            draft,
            removing: false,
        });
        cx.notify();
    }

    pub(super) fn close_profile_form(&mut self, w: &mut Window, cx: &mut App) {
        self.profile_form = None;
        self.problem = None;
        w.focus(&self.focus, cx);
    }

    fn save_profile(&mut self, remove: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.profile_form else {
            return;
        };
        if remove && !form.removing {
            form.removing = true;
            cx.notify();
            return;
        }
        let original = form.original.clone();
        let update = (!remove).then(|| {
            let mut draft = form.draft.clone();
            draft.name = form.name.read(cx).value().trim().to_owned();
            draft
        });
        self.persist(
            move || profiles::save(original.as_ref(), update.as_ref()),
            Some(w.window_handle()),
            cx,
        );
    }

    fn profile_buttons(&self, form: &Editor, cx: &Context<Self>) -> Div {
        row()
            .gap_1()
            .flex_wrap()
            .child(
                div()
                    .flex_1()
                    .child(section_header(if form.original.is_some() {
                        by_locale("编辑方案", "Edit profile")
                    } else {
                        by_locale("新建方案", "New profile")
                    })),
            )
            .when(form.original.is_some(), |row| {
                let label = if form.removing {
                    tr("确认移除")
                } else {
                    tr("移除")
                };
                row.child(
                    tool("ai-profile-remove", I::Trash, label)
                        .when(form.removing, |button| button.text_color(danger()))
                        .disabled(self.writing)
                        .on_click(cx.listener(|s, _, w, cx| s.save_profile(true, w, cx))),
                )
            })
            .child(
                setting_button("ai-profile-cancel", tr("取消"))
                    .disabled(self.writing)
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.close_profile_form(w, cx);
                        cx.notify();
                    })),
            )
            .child(
                action_btn(
                    "ai-profile-save",
                    I::Check,
                    by_locale("保存方案", "Save profile"),
                )
                .disabled(self.writing)
                .on_click(cx.listener(|s, _, w, cx| s.save_profile(false, w, cx))),
            )
    }

    fn profile_editor(&self, form: &Editor, cx: &Context<Self>) -> Div {
        let follow = by_locale("沿用当前模型", "Keep current model");
        let models = ai_parts::ordered_profiles(&self.saved)
            .into_iter()
            .filter(|profile| profile.target().is_ok())
            .map(|profile| (Some(profile.id.clone()), profile.name.clone()));
        let model_label = by_locale("首选模型", "Preferred model");
        let models = self.choice_menu(
            "ai-profile-model",
            model_label,
            form.draft.model.clone(),
            iter::once((None, follow.to_owned())).chain(models),
            |model, s, cx| {
                if let Some(form) = &mut s.profile_form {
                    form.draft.model = model;
                    form.removing = false;
                    cx.notify();
                }
            },
            cx,
        );
        let switches = available_tools().map(|tool| {
            let mut tools = form.draft.tools;
            let enabled = *(tool.switch)(&mut tools);
            let set = tool.switch;
            let denied =
                tool.op.policy(self.saved.preferences.tool_permissions) == ToolPolicy::Deny;
            let help = if denied {
                by_locale(
                    "已在“工具与权限”中禁止。",
                    "Blocked in Tools and Permissions.",
                )
            } else {
                tool.help
            };
            setting_item(
                tool.op.name(),
                help,
                None,
                Switch::new(SharedString::from(format!("profile-{}", tool.id)))
                    .accessibility_label(tool.op.name())
                    .checked(enabled)
                    .disabled(self.writing)
                    .on_change(cx.listener(move |s, on: &bool, _, cx| {
                        if let Some(form) = &mut s.profile_form {
                            *set(&mut form.draft.tools) = *on;
                            form.removing = false;
                            cx.notify();
                        }
                    })),
            )
        });
        let title = by_locale("方案名称", "Profile name");
        column()
            .gap_1()
            .on_key_down(cx.listener(|s, event: &KeyDownEvent, w, cx| {
                if event.keystroke.key == "escape"
                    && !w.default_prevented()
                    && !s.writing
                    && s.profile_form
                        .as_ref()
                        .is_some_and(|form| !form.name.read(cx).is_composing())
                {
                    w.prevent_default();
                    cx.stop_propagation();
                    s.close_profile_form(w, cx);
                    cx.notify();
                }
            }))
            .child(self.profile_buttons(form, cx))
            .child(
                Input::new(&form.name)
                    .aria_label(title)
                    .disabled(self.writing),
            )
            .child(setting_item(
                model_label,
                by_locale(
                    "选择方案时应用。你仍可在对话中切换模型。",
                    "Used when you select this profile. You can still switch models in the thread.",
                ),
                None,
                models,
            ))
            .child(section_header(by_locale("可用工具", "Available Tools")).mt_2())
            .child(div().text_xs().text_color(muted()).child(by_locale(
                "已勾选的工具仍受对话模式、连接和工具权限限制。\
                 保存更改会暂停正在使用此方案的任务。",
                "Thread, connection and tool permissions still apply. Saving changes stops active \
                 turns using this profile.",
            )))
            .children(switches)
    }

    fn profile_row(&self, profile: &AgentProfile, cx: &Context<Self>) -> Div {
        let (edit, copy) = (profile.clone(), profile.clone());
        let id = &profile.id;
        let model = match &profile.model {
            Some(id) => self
                .saved
                .get(id)
                .map_or(tr("此配置已被删除"), |p| p.name.as_str()),
            None => by_locale("沿用当前模型", "Keep current model"),
        };
        let detail = format!("{model} · {}", tools_summary(profile.tools));
        let name = &profile.name;
        setting_item(
            profile.name.clone(),
            detail,
            None,
            row()
                .gap_1()
                .child(
                    icon_btn(
                        SharedString::from(format!("ai-profile-copy-{id}")),
                        I::Copy,
                        tf!("复制方案“{name}”", "Duplicate profile “{name}”"),
                    )
                    .disabled(
                        self.writing || self.saved.agent_profiles.entries().len() >= MAX_PROFILES,
                    )
                    .on_click(
                        cx.listener(move |s, _, w, cx| s.edit_profile(Some(&copy), true, w, cx)),
                    ),
                )
                .child(
                    setting_button(
                        SharedString::from(format!("ai-profile-edit-{id}")),
                        tr("编辑"),
                    )
                    .accessibility_label(tf!("编辑方案“{name}”", "Edit profile “{name}”"))
                    .disabled(self.writing)
                    .on_click(
                        cx.listener(move |s, _, w, cx| s.edit_profile(Some(&edit), false, w, cx)),
                    ),
                ),
        )
    }

    pub(super) fn agent_profiles(&self, cx: &Context<Self>) -> Div {
        if let Some(form) = &self.profile_form {
            return self.profile_editor(form, cx);
        }
        let saved = &self.saved.agent_profiles;
        let choices = iter::once((None, by_locale("标准方案", "Standard profile").to_owned()))
            .chain(
                saved
                    .entries()
                    .iter()
                    .map(|profile| (Some(profile.clone()), profile.name.clone())),
            );
        let title = by_locale("默认方案", "Default profile");
        let default = self.choice_menu(
            "ai-default-profile",
            title,
            saved.starting().cloned(),
            choices,
            |selected, s, cx| s.write(move || profiles::set_default(selected.as_ref()), cx),
            cx,
        );
        let new = by_locale("新建方案", "New profile");
        column()
            .child(setting_item(
                title,
                by_locale(
                    "用于新建的 Tabula Agent 对话。已打开的对话、外部 Agent 和行内助手保持原样。",
                    "Used for new Tabula Agent threads. Open threads, external agents and inline \
                     requests keep their settings.",
                ),
                None,
                default,
            ))
            .child(setting_item(
                by_locale("自定义方案", "Custom profiles"),
                by_locale(
                    "为不同任务选择模型和工具。在对话输入框旁可随时切换方案。\
                     标准方案沿用权限设置。",
                    "Choose a model and tools for a task. Switch profiles in the composer. The \
                     standard profile uses your existing permissions.",
                ),
                None,
                setting_button("ai-profile-new", new)
                    .disabled(self.writing || saved.entries().len() >= MAX_PROFILES)
                    .on_click(cx.listener(|s, _, w, cx| s.edit_profile(None, false, w, cx))),
            ))
            .children(saved.entries().iter().map(|p| self.profile_row(p, cx)))
    }
}
