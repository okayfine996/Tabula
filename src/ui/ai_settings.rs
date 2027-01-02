//! The settings page for AI: the saved models, a form for one of them, and the actions.
//!
//! The panel owns its inputs and the saved list. It tells the workspace about each change, so that
//! an open assistant offers the new models.
use gpui_kit::{
    EventEmitter,
    component::{Selectable as _, switch::Switch},
};

use super::{
    connections::field,
    preferences::{
        menu_button, page_heading, section_header, setting_button, setting_item, settings_error,
    },
    *,
};
use crate::{
    ai::{
        Endpoint, ModelName, ModelParameters,
        journal::{self, Outcome, Record},
        list,
    },
    config::{
        ai::{self, AiSettings, Profile, ProfileId},
        settings,
    },
    i18n::{by_locale, tf, tr},
    studio::agent::plugin::Shelf,
};

mod actions;
mod agent_profiles;
mod external;
mod instructions;
mod options;
mod pages;
mod parameters;
mod plugins;
mod sharing;
mod skills;

pub(super) use actions::ActionsChanged;
use actions::ActionsPanel;
use external::ExternalAgents;
pub(super) use pages::Section;
use skills::Skills;

/// The services that the form offers, with their names. The first is the one that a new
/// configuration starts with, because it needs no account.
const SERVICES: [(&str, &str); 3] = [
    ("Ollama", "http://localhost:11434/v1"),
    ("OpenAI", "https://api.openai.com/v1"),
    ("Anthropic", "https://api.anthropic.com"),
];
const NEW_ENDPOINT: &str = SERVICES[0].1;
/// A longer list is narrowed by typing.
const SHOWN_MODELS: usize = 50;
const SHOWN_RECORDS: usize = 100;

/// The saved models changed.
pub(super) struct Changed(pub(super) AiSettings);

/// Go to the permission editor for the profile named in the visible link.
pub(super) struct EditRules(pub(super) String);

/// The input that a message belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Spot {
    Endpoint,
    Model,
    /// The whole page.
    Page,
}

enum Models {
    Unasked,
    Loading,
    Found(Vec<ModelName>),
    Failed(String),
}

/// The configuration in the form.
struct Form {
    id: ProfileId,
    saved: Option<Profile>,
    parameters: ModelParameters,
    expanded: bool,
}

pub(super) struct AiPanel {
    saved: AiSettings,
    runtime: Arc<AppRuntime>,
    form: Option<Form>,
    instruction_form: Option<instructions::Editor>,
    profile_form: Option<agent_profiles::Editor>,
    name: Entity<InputState>,
    endpoint: Entity<InputState>,
    key: Entity<InputState>,
    model: Entity<InputState>,
    models: Models,
    /// Counts requests for the list, so that a late reply for another address is dropped.
    asked: u64,
    problem: Option<(Spot, String)>,
    writing: bool,
    confirm_remove: bool,
    focus: FocusHandle,
    /// The record of the log that is open, with its text.
    opened: Option<(u64, Entity<EditorState>)>,
    actions: Entity<ActionsPanel>,
    skills: Skills,
    external: ExternalAgents,
    plugins: Shelf,
    section: Section,
    /// A search can reveal a different page without closing an unfinished form.
    preview: Option<Section>,
    permission_link: Option<(String, String)>,
    sharing: sharing::Sharing,
    sharing_filter: Entity<InputState>,
    /// The choice in the form.
    pictures: bool,
}

impl EventEmitter<Changed> for AiPanel {}
impl EventEmitter<Section> for AiPanel {}
impl EventEmitter<EditRules> for AiPanel {}
impl EventEmitter<ActionsChanged> for AiPanel {}

impl Focusable for AiPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl AiPanel {
    pub(in crate::ui) fn prefill(&self, name: &str, cx: &App) -> Option<String> {
        self.actions.read(cx).prefill(name)
    }

    pub(super) fn new(
        saved: AiSettings,
        shelf: Shelf,
        runtime: Arc<AppRuntime>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| InputState::new(w, cx));
        let sharing_filter =
            cx.new(|cx| InputState::new(w, cx).placeholder(sharing::filter_hint()));
        cx.subscribe(&sharing_filter, |panel, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                panel.sharing.clear_page();
                cx.notify();
            }
        })
        .detach();
        let endpoint = cx.new(|cx| InputState::new(w, cx));
        let key = cx.new(|cx| InputState::new(w, cx).masked(true));
        let model = cx.new(|cx| InputState::new(w, cx));
        cx.subscribe(&model, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        // A list belongs to the address that it was read from.
        cx.subscribe(&endpoint, |s, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                s.forget_models();
                cx.notify();
            }
        })
        .detach();
        let actions = cx.new(|cx| ActionsPanel::new(runtime.clone(), w, cx));
        // Editor shortcuts are available before the user visits the settings window.
        actions.update(cx, |panel, cx| panel.reload(cx));
        cx.subscribe(&actions, |_, _, _: &ActionsChanged, cx| {
            cx.emit(ActionsChanged)
        })
        .detach();
        let section = if saved.preferences.enabled
            && saved.profiles().is_empty()
            && saved.external().is_empty()
        {
            Section::Providers
        } else {
            Section::General
        };
        Self {
            saved,
            runtime,
            form: None,
            instruction_form: None,
            profile_form: None,
            name,
            endpoint,
            key,
            model,
            models: Models::Unasked,
            asked: 0,
            problem: None,
            writing: false,
            confirm_remove: false,
            focus: cx.focus_handle(),
            opened: None,
            actions,
            skills: Skills::default(),
            external: ExternalAgents::default(),
            plugins: shelf,
            section,
            preview: None,
            permission_link: None,
            sharing: sharing::Sharing::default(),
            sharing_filter,
            pictures: false,
        }
    }

    /// Change the task without retaining a credential or a stale transcript in the editor.
    pub(super) fn begin(&mut self, section: Section, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss(w, cx);
        self.section = section;
        self.load_section(section, cx);
    }

    fn load_section(&mut self, section: Section, cx: &mut Context<Self>) {
        match section {
            Section::Skills => self.load_skills(cx),
            Section::External => self.look_at_agents(cx),
            Section::Actions => self.actions.update(cx, |actions, cx| actions.reload(cx)),
            Section::Providers
            | Section::General
            | Section::Panel
            | Section::Context
            | Section::Inline
            | Section::Tools
            | Section::Sharing
            | Section::Profiles
            | Section::Instructions
            | Section::Journal => {}
        }
    }

    pub(super) fn dismiss(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.preview = None;
        self.instruction_form = None;
        self.profile_form = None;
        self.show_list(w, cx);
        self.leave_agent_page();
        self.permission_link = None;
        self.sharing = sharing::Sharing::default();
        self.sharing_filter
            .update(cx, |field, cx| field.set_value("", w, cx));
        self.opened = None;
        cx.notify();
    }

    /// Takes over settings that were saved elsewhere.
    pub(super) fn reload(&mut self, saved: AiSettings, cx: &mut Context<Self>) {
        if !saved.older_than(&self.saved) {
            self.saved = saved;
            cx.notify();
        }
    }

    /// Goes back to the list and forgets what was typed.
    fn show_list(&mut self, w: &mut Window, cx: &mut App) {
        if self.form.take().is_some() {
            w.focus(&self.focus, cx);
        }
        self.key.update(cx, |key, cx| key.set_value("", w, cx));
        self.problem = None;
        self.confirm_remove = false;
        self.forget_models();
    }

    fn forget_models(&mut self) {
        self.asked += 1;
        self.models = Models::Unasked;
    }

    fn open(&mut self, saved: Option<Profile>, w: &mut Window, cx: &mut Context<Self>) {
        let id = match &saved {
            Some(profile) => profile.id.clone(),
            None => match ProfileId::random() {
                Ok(id) => id,
                Err(error) => {
                    self.fail(Spot::Page, error_text(&error), cx);
                    return;
                }
            },
        };
        let (name, endpoint, model) = saved
            .as_ref()
            .map_or(("", NEW_ENDPOINT, ""), |p| (&p.name, &p.endpoint, &p.model));
        for (input, value, hint) in [
            (&self.name, name, tr("可以留空，例如 公司网关")),
            (&self.endpoint, endpoint, NEW_ENDPOINT),
            (
                &self.key,
                "",
                tr("留空则沿用此地址已保存的密钥，本机服务可以不填"),
            ),
            (&self.model, model, tr("服务商支持的模型名称")),
        ] {
            input.update(cx, |input, cx| {
                input.set_placeholder(hint, w, cx);
                input.set_value(value.to_owned(), w, cx);
            });
        }
        w.focus(self.name.read(cx).presentation().focus_handle(), cx);
        self.pictures = saved.as_ref().is_some_and(|saved| saved.pictures);
        // Editing a search result makes it the user's destination.
        self.section = Section::Providers;
        self.preview = None;
        let parameters = saved.as_ref().map(|p| p.parameters).unwrap_or_default();
        self.form = Some(Form {
            id,
            saved,
            parameters,
            expanded: false,
        });
        self.problem = None;
        self.confirm_remove = false;
        self.forget_models();
        cx.notify();
    }

    fn fail(&mut self, spot: Spot, text: String, cx: &mut Context<Self>) {
        self.problem = Some((spot, text));
        cx.notify();
    }

    fn text(&self, input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().trim().to_owned()
    }

    /// The address in the form, or a message next to it.
    fn address(&mut self, cx: &mut Context<Self>) -> Option<Endpoint> {
        match Endpoint::try_from(self.text(&self.endpoint, cx).as_str()) {
            Ok(address) => Some(address),
            Err(error) => {
                self.fail(Spot::Endpoint, error_text(&error), cx);
                None
            }
        }
    }

    fn load_models(&mut self, cx: &mut Context<Self>) {
        self.problem = None;
        let Some(address) = self.address(cx) else {
            return;
        };
        let typed = zeroize::Zeroizing::new(self.key.read(cx).value().to_string());
        self.asked += 1;
        let asked = self.asked;
        self.models = Models::Loading;
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let found = runtime
                .run(async move {
                    let key = if typed.trim().is_empty() {
                        let address = address.clone();
                        tokio::task::spawn_blocking(move || ai::stored_key(&address)).await??
                    } else {
                        Some(typed)
                    };
                    anyhow::Ok(list(&address, key.as_ref().map(|key| key.as_str())).await?)
                })
                .await
                .flatten();
            let _ = this.update(cx, |s, cx| {
                if s.asked != asked {
                    return;
                }
                s.models = match found {
                    Ok(names) => Models::Found(names),
                    Err(error) => Models::Failed(error_text(&error)),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn save(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.form else { return };
        let (id, parameters, was_keyless) = (
            form.id.clone(),
            form.parameters,
            form.saved.as_ref().is_none_or(|saved| saved.keyless),
        );
        self.problem = None;
        let Some(address) = self.address(cx) else {
            return;
        };
        let model = self.text(&self.model, cx);
        if let Err(error) = ModelName::try_from(model.as_str()) {
            self.fail(Spot::Model, error_text(&error), cx);
            return;
        }
        let moved = self
            .form
            .as_ref()
            .and_then(|form| form.saved.as_ref()?.target().ok())
            .is_none_or(|target| target.endpoint != address);
        let profile = Profile {
            id,
            name: self.name_or_usual(&address, cx),
            endpoint: self.text(&self.endpoint, cx),
            model,
            keyless: address.is_local() && (was_keyless || moved),
            pictures: self.pictures,
            parameters,
        };
        let key = zeroize::Zeroizing::new(self.key.read(cx).value().to_string());
        self.persist(move || ai::save(profile, &key), Some(w.window_handle()), cx);
    }

    /// The name in the form, or that of the service if there is none.
    fn name_or_usual(&self, address: &Endpoint, cx: &App) -> String {
        let name = self.text(&self.name, cx);
        if !name.is_empty() {
            return name;
        }
        let known = SERVICES
            .iter()
            .find(|(_, own)| Endpoint::try_from(*own).is_ok_and(|own| own == *address));
        let default = known.map_or_else(|| address.label(), |(name, _)| (*name).to_owned());
        let current = self.form.as_ref().map(|form| &form.id);
        if self
            .saved
            .profiles()
            .iter()
            .any(|p| Some(&p.id) != current && p.name == default)
        {
            format!("{default} · {}", self.text(&self.model, cx))
                .chars()
                .take(40)
                .collect()
        } else {
            default
        }
    }

    fn remove(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.form else { return };
        if !self.confirm_remove {
            self.confirm_remove = true;
            cx.notify();
            return;
        }
        let id = form.id.clone();
        self.persist(move || ai::remove(&id), Some(w.window_handle()), cx);
    }

    fn write(
        &mut self,
        job: impl FnOnce() -> anyhow::Result<AiSettings> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.persist(job, None, cx);
    }

    /// Settings can outlive their window. Publish saved values even if the user
    /// closed it, and only dismiss the form that started this particular save.
    fn persist(
        &mut self,
        job: impl FnOnce() -> anyhow::Result<AiSettings> + Send + 'static,
        form_window: Option<AnyWindowHandle>,
        cx: &mut Context<Self>,
    ) {
        if self.writing {
            return;
        }
        self.writing = true;
        self.problem = None;
        let runtime = self.runtime.clone();
        let profile_form = self.profile_form.as_ref().map(agent_profiles::Editor::id);
        cx.spawn(async move |this, cx| {
            let result = runtime.run_blocking(job).await;
            // A failed deletion of a key leaves the list changed.
            let stored = match &result {
                Ok(saved) => Ok(saved.clone()),
                Err(_) => runtime.run_blocking(settings::reload_ai).await,
            };
            let _ = this.update(cx, |s, cx| {
                s.writing = false;
                if let Ok(saved) = stored
                    && !saved.older_than(&s.saved)
                {
                    s.saved = saved.clone();
                    cx.emit(Changed(saved));
                }
                if let Some(window) = form_window
                    && profile_form.is_some()
                    && profile_form == s.profile_form.as_ref().map(agent_profiles::Editor::id)
                    && result.is_ok()
                {
                    let _ = window.update(cx, |_, w, cx| s.close_profile_form(w, cx));
                }
                let form_window =
                    form_window.filter(|_| profile_form.is_none() && s.profile_form.is_none());
                if let Some(window) = form_window
                    && s.instruction_form.is_some()
                    && result.is_ok()
                {
                    let _ = window.update(cx, |_, w, cx| s.close_instructions(w, cx));
                }
                let edited = s.form.as_ref().and_then(|form| form.saved.as_ref());
                if let Some(window) = form_window
                    && s.form.is_some()
                    && (result.is_ok() || edited.is_some_and(|old| s.saved.get(&old.id).is_none()))
                {
                    let _ = window.update(cx, |_, w, cx| s.show_list(w, cx));
                }
                cx.notify();
                if let Err(error) = result {
                    s.fail(Spot::Page, error_text(&error), cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn problem_at(&self, spot: Spot) -> Option<AnyElement> {
        let (at, text) = self.problem.as_ref()?;
        (*at == spot).then(|| problem(text.clone()))
    }

    fn profiles(&self, cx: &Context<Self>) -> Div {
        let default = self.saved.default_profile().map(|p| p.id.clone());
        let mut profiles = self.saved.profiles().iter().collect::<Vec<_>>();
        profiles.sort_by_cached_key(|p| p.host());
        let rows = profiles.into_iter().map(|profile| {
            let favorite = self.saved.favorite(&profile.id);
            let star = profile.id.clone();
            let current = default.as_ref() == Some(&profile.id);
            let (edited, chosen) = (profile.clone(), profile.id.clone());
            row()
                .id(SharedString::from(format!("ai-profile-{}", profile.id)))
                .test_support()
                .role(Role::Group)
                .aria_label(format!("{} · {}", profile.name, profile.model))
                .gap_2()
                .py_2()
                .border_b_1()
                .border_color(hairline())
                .child(
                    column()
                        .flex_1()
                        .child(div().font_medium().truncate().child(profile.name.clone()))
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted())
                                .truncate()
                                .child(format!("{} · {}", profile.host(), profile.model)),
                        )
                        .when(profile.target().is_err(), |text| {
                            text.child(
                                div()
                                    .text_xs()
                                    .text_color(warning())
                                    .child(tr("未完成，请编辑后再使用")),
                            )
                        }),
                )
                .child(
                    switched(
                        icon_btn(
                            SharedString::from(format!("ai-star-{}", profile.id)),
                            I::Star,
                            if favorite {
                                tr("取消收藏模型")
                            } else {
                                tr("收藏模型")
                            },
                        ),
                        favorite,
                    )
                    .disabled(self.writing)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        let id = star.clone();
                        s.write(move || ai::set_favorite(&id, !favorite), cx);
                    })),
                )
                .map(|line| {
                    if current {
                        line.child(
                            row()
                                .gap_1()
                                .text_xs()
                                .text_color(accent())
                                .child(glyph(I::Check, 13.))
                                .child(tr("默认")),
                        )
                    } else {
                        line.child(
                            tool(
                                SharedString::from(format!("ai-default-{}", profile.id)),
                                I::Check,
                                tr("设为默认"),
                            )
                            .disabled(self.writing)
                            .on_click(cx.listener(
                                move |s, _, _, cx| {
                                    let id = chosen.clone();
                                    s.write(move || ai::choose_default(&id), cx);
                                },
                            )),
                        )
                    }
                })
                .child(
                    tool(
                        SharedString::from(format!("ai-edit-{}", profile.id)),
                        I::Pencil,
                        tr("编辑"),
                    )
                    .disabled(self.writing)
                    .on_click(cx.listener(move |s, _, w, cx| s.open(Some(edited.clone()), w, cx))),
                )
        });
        column()
            .child(section_header(by_locale("模型配置", "Models")))
            .child(setting_item(
                if self.saved.profiles().is_empty() {
                    tr("还没有模型配置。").to_owned()
                } else {
                    model_count(self.saved.profiles().len())
                },
                tr("支持本机服务、兼容 OpenAI 的接口和 Anthropic。"),
                None,
                setting_button("ai-add", tr("添加模型配置"))
                    .disabled(self.writing)
                    .on_click(cx.listener(|s, _, w, cx| s.open(None, w, cx))),
            ))
            .children(rows)
            .child(self.provider_catalog(cx))
    }

    fn open_record(&mut self, record: &Record, w: &mut Window, cx: &mut Context<Self>) {
        let was_open = self.opened.take().is_some_and(|(id, _)| id == record.id);
        if let Some(sent) = record.sent.as_ref().filter(|_| !was_open) {
            let text = sent.transcript();
            let reader = cx.new(|cx| {
                EditorState::new(w, cx)
                    .line_number(false)
                    .default_value(text)
                    .searchable(true)
            });
            self.opened = Some((record.id, reader));
        }
        cx.notify();
    }

    /// What was sent since the app started.
    fn journal(&self, cx: &Context<Self>) -> Div {
        let records = journal::records();
        let empty = records.is_empty();
        let rows = records.into_iter().take(SHOWN_RECORDS).map(|record| {
            let outcome = match &record.outcome {
                Outcome::Running => tr("进行中").to_owned(),
                Outcome::Ended(finish) => finish.problem().unwrap_or(tr("完成")).to_owned(),
                Outcome::Failed(reason) => tf!("失败 · {reason}", "Failed · {reason}"),
            };
            let title = format!(
                "{} · {} · {} · {outcome}",
                record.at.format("%H:%M:%S"),
                record.host,
                record.model
            );
            let mut detail = record.contents.join(tr("、"));
            if let Some(input) = record.usage.input {
                detail.push_str(&tf!(" · 输入 {input} token", " · {input} input tokens"));
            }
            if let Some(output) = record.usage.output {
                detail.push_str(&tf!(" · 输出 {output} token", " · {output} output tokens"));
            }
            if record.sent.is_none() {
                detail.push_str(tr(" · 全文已从内存中清除"));
            }
            let opened = self.opened.as_ref().filter(|(id, _)| *id == record.id);
            let expanded = opened.is_some();
            column()
                .py_2()
                .gap_1()
                .border_b_1()
                .border_color(hairline())
                .child(
                    row()
                        .id(("ai-record", record.id))
                        .test_support()
                        .role(Role::Group)
                        .aria_label(format!("{title} · {detail}"))
                        .gap_2()
                        .child(
                            column()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .child(title)
                                .child(div().text_color(muted()).child(detail)),
                        )
                        .child(
                            icon_btn(
                                ("ai-record-text", record.id),
                                if expanded {
                                    I::ChevronUp
                                } else {
                                    I::ChevronDown
                                },
                                if expanded {
                                    tr("收起全文")
                                } else {
                                    tr("展开全文")
                                },
                            )
                            .disabled(record.sent.is_none())
                            .on_click(cx.listener(
                                move |s, _, w, cx| {
                                    s.open_record(&record, w, cx);
                                },
                            )),
                        ),
                )
                .children(opened.map(|(_, text)| {
                    div().h(rems(12.)).child(
                        Editor::new(text)
                            .readonly(true)
                            .h(relative(1.))
                            .aria_label(tr("已发送的全文"))
                            .text_size(px(12.)),
                    )
                }))
        });
        column()
            .gap_3()
            .child(section_header(by_locale("本次运行", "Current Session")))
            .child(
                div()
                    .text_xs()
                    .text_color(muted())
                    .child(tr(
                        "本次运行期间发给 AI 服务的内容。只保存在内存中，退出后清除。"
                    )),
            )
            .when(empty, |list| {
                list.child(
                    div()
                        .text_xs()
                        .text_color(muted())
                        .child(tr("还没有发送过内容。")),
                )
            })
            .children(rows)
    }

    fn model_list(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let names = match &self.models {
            Models::Unasked => return None,
            Models::Loading => {
                return Some(
                    row()
                        .gap_2()
                        .text_xs()
                        .text_color(muted())
                        .child(ai_parts::status_icon(I::LoaderCircle, 13., muted()))
                        .child(tr("正在读取模型列表…"))
                        .into_any_element(),
                );
            }
            Models::Failed(reason) => {
                return Some(settings_error("ai-models-error", reason.clone()));
            }
            Models::Found(names) => names,
        };
        let typed = self.text(&self.model, cx).to_lowercase();
        // A name from the list was chosen, so show the others again.
        let all = typed.is_empty() || names.iter().any(|n| n.as_str().to_lowercase() == typed);
        let found = names
            .iter()
            .filter(|name| all || name.as_str().to_lowercase().contains(&typed))
            .collect::<Vec<_>>();
        let hidden = found.len().saturating_sub(SHOWN_MODELS);
        let options = found.iter().take(SHOWN_MODELS).map(|name| {
            let name = name.to_string();
            Button::new(SharedString::from(format!("ai-model-{name}")))
                .ghost()
                .small()
                .justify_start()
                .selected(name.to_lowercase() == typed)
                .label(name.clone())
                .on_click(cx.listener(move |s, _, w, cx| {
                    let name = name.clone();
                    s.model.update(cx, |input, cx| input.set_value(name, w, cx));
                    cx.notify();
                }))
        });
        let summary = if found.is_empty() {
            tr("列表中没有此名称，仍可直接使用。").to_owned()
        } else if hidden > 0 {
            tf!(
                "另有 {hidden} 个未显示，请输入名称筛选",
                "{hidden} more are not shown. Type a name to filter"
            )
        } else {
            model_count(found.len())
        };
        Some(
            column()
                .gap_1()
                .child(
                    div()
                        .id("ai-models-found")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(summary.clone())
                        .text_xs()
                        .text_color(muted())
                        .child(summary),
                )
                .child(
                    div()
                        .h(px(120.))
                        .border_1()
                        .border_color(line())
                        .rounded(px(6.))
                        .child(column().p_1().children(options).overflow_y_scrollbar()),
                )
                .into_any_element(),
        )
    }

    fn form(&self, form: &Form, cx: &Context<Self>) -> Div {
        let remove = form.saved.as_ref().map(|saved| {
            let label = if !self.confirm_remove {
                tr("删除配置").to_owned()
            } else if self.saved.is_last_with_key(&saved.id) && !saved.keyless {
                tf!(
                    "确认删除“{}”和它的密钥",
                    "Delete \"{}\" and its key",
                    saved.name
                )
            } else {
                tf!("确认删除“{}”", "Delete \"{}\"", saved.name)
            };
            tool("ai-remove", I::Trash, label)
                .disabled(self.writing)
                .when(self.confirm_remove, |b| b.text_color(danger()))
                .on_click(cx.listener(|s, _, w, cx| s.remove(w, cx)))
        });
        column()
            .gap_3()
            .child(page_heading(form.saved.as_ref().map_or_else(
                || tr("添加模型配置").to_owned(),
                |saved| tf!("编辑“{}”", "Edit \"{}\"", saved.name),
            )))
            .child(field(tr("配置名称"), &self.name).flex_none())
            .child(field(tr("服务地址"), &self.endpoint).flex_none())
            .child(tool_row().children(SERVICES.map(|(name, address)| {
                tool(
                    SharedString::from(format!("ai-service-{name}")),
                    I::Server,
                    name,
                )
                .selected(self.text(&self.endpoint, cx) == address)
                .on_click(cx.listener(move |s, _, w, cx| {
                    s.endpoint
                        .update(cx, |input, cx| input.set_value(address, w, cx));
                    cx.notify();
                }))
            })))
            .children(self.problem_at(Spot::Endpoint))
            .child(field(tr("API 密钥"), &self.key).flex_none())
            .child(
                div()
                    .text_xs()
                    .text_color(muted())
                    .child(tr("密钥按服务地址保存在系统钥匙串，地址相同的配置共用。")),
            )
            .child(
                row()
                    .items_end()
                    .gap_2()
                    .child(field(tr("模型"), &self.model))
                    .child(
                        tool("ai-models", I::RefreshCw, tr("读取模型列表"))
                            .disabled(matches!(self.models, Models::Loading))
                            .on_click(cx.listener(|s, _, _, cx| s.load_models(cx))),
                    ),
            )
            .children(self.problem_at(Spot::Model))
            .children(self.model_list(cx))
            .child(setting_item(
                tr("此模型可以看图片"),
                by_locale(
                    "允许 Agent 和行内助手附加图片。请先确认模型支持图片输入。",
                    "Allow images in threads and the inline assistant. Check that the model \
                     supports images first.",
                ),
                None,
                Switch::new("ai-pictures")
                    .accessibility_label(tr("此模型可以看图片"))
                    .checked(self.pictures)
                    .disabled(self.writing)
                    .on_change(cx.listener(|s, on: &bool, _, cx| {
                        s.pictures = *on;
                        cx.notify();
                    })),
            ))
            .child(self.model_parameters(form, cx))
            .children(self.problem_at(Spot::Page))
            .child(
                row()
                    .gap_2()
                    .children(remove)
                    .child(div().flex_1())
                    .child(
                        tool("ai-cancel", I::ArrowLeft, tr("取消"))
                            .disabled(self.writing)
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.show_list(w, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        action_btn("ai-save", I::Check, tr("保存配置"))
                            .disabled(self.writing)
                            .on_click(cx.listener(|s, _, w, cx| s.save(w, cx))),
                    ),
            )
    }
}

impl Render for AiPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = match self.section() {
            Section::Providers if let Some(form) = &self.form => self.form(form, cx),
            Section::External if let Some(page) = self.agent_page(cx) => page,
            _ => self.section_page(cx),
        };
        page.track_focus(&self.focus).min_w_0().w_full()
    }
}

fn model_count(count: usize) -> String {
    if count == 1 {
        tr("1 个模型").to_owned()
    } else {
        tf!("{count} 个模型", "{count} models")
    }
}

fn problem(text: String) -> AnyElement {
    settings_error("ai-settings-problem", text)
}
