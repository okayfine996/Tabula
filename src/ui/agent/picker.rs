//! Menus attached to the thread toolbar and composer. Keyboard and pointer paths
//! share the same commands, availability checks and return focus.
mod history;
mod sidebar;

use gpui_kit::{base::A11yDisabledExt as _, component::popover::Popover};
use history::History;

use super::{external::Discovery, *};
use crate::ai::external::OptionValue;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Menu {
    Threads,
    New,
    More,
    Context,
    Usage,
    Modes,
    Profiles,
    Models,
    Effort,
}

impl Menu {
    fn search(self) -> Option<&'static str> {
        match self {
            Self::Threads => Some(tr("搜索对话")),
            Self::Models => Some(tr("搜索模型或提供商")),
            Self::Profiles => Some(by_locale(
                "搜索方案、模型或工具",
                "Search profiles, models or tools",
            )),
            _ => None,
        }
    }

    fn anchor(self) -> Anchor {
        match self {
            Self::Threads => Anchor::TopLeft,
            Self::New | Self::More => Anchor::TopRight,
            Self::Context | Self::Usage => Anchor::BottomLeft,
            Self::Modes | Self::Profiles | Self::Models | Self::Effort => Anchor::BottomRight,
        }
    }
}

pub(super) struct Picker {
    open: Option<Menu>,
    query: Entity<InputState>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    cursor: usize,
    filtering: bool,
    switch_on_release: bool,
    history: History,
    sidebar: sidebar::Sidebar,
}

impl Picker {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Agent>) -> Self {
        let query = cx.new(|cx| InputState::new(w, cx));
        cx.subscribe(&query, |s, query, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let filtering = !query.read(cx).value().is_empty();
                // Clearing an old query on open must retain the preselected thread or model.
                if !filtering && !s.picker.filtering {
                    return;
                }
                s.picker.filtering = filtering;
                s.picker.switch_on_release = false;
                s.picker.cursor = 0;
                s.picker.scroll.scroll_to_item(0);
                if s.picker.open == Some(Menu::Threads) {
                    s.search_history(Order::Recent, 0, cx);
                }
                cx.notify();
            }
        })
        .detach();
        Self {
            open: None,
            query,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            cursor: 0,
            filtering: false,
            switch_on_release: false,
            history: History::default(),
            sidebar: sidebar::Sidebar::new(w, cx),
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Choice {
    New(Option<Kind>),
    Setup(Kind),
    Settings(Section),
    Model(ProfileId),
    VendorModel(Option<OptionValue>),
    Effort(Option<OptionValue>),
    NativeEffort(Option<Effort>),
    Mode(Level),
    Profile(Option<AgentProfile>),
    Switch(EntityId),
    Resume(SavedTitle),
    Rename,
    GenerateTitle,
    Archive,
    Branch(Branch),
    Compact,
    Find,
    Copy,
    Transcript,
    Quote,
    Editor,
    File,
    Commands,
    Example(&'static str, &'static str),
    Expand,
}

impl Choice {
    /// Never derive a row identity from the position in filtered results or a prompt.
    fn key(&self) -> SharedString {
        let part = match self {
            Self::Resume(saved) => format!("saved-{}", saved.id),
            Self::Example(id, _) => (*id).to_owned(),
            Self::Model(id) => format!("model-{id}"),
            Self::Profile(Some(profile)) => format!("profile-{}", profile.id),
            Self::Profile(None) => "profile-standard".to_owned(),
            Self::VendorModel(Some(value)) => format!("external-{}", value.id()),
            Self::Effort(Some(value)) => format!("effort-{}", value.id()),
            other => format!("{other:?}"),
        };
        format!("agent-choice-{part}").into()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Order {
    Recent,
    Database,
}

struct Item {
    choice: Choice,
    icon: I,
    name: String,
    detail: String,
    group: Option<String>,
    archivable: bool,
    disabled: bool,
}

impl Item {
    fn new(choice: Choice, icon: I, name: impl Into<String>) -> Self {
        Self {
            choice,
            icon,
            name: name.into(),
            detail: String::new(),
            group: None,
            archivable: false,
            disabled: false,
        }
    }

    fn matches(&self, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        if let Choice::Resume(saved) = &self.choice {
            return history::saved_matches(saved, query);
        }
        let text = format!(
            "{} {} {}",
            self.name,
            self.detail,
            self.group.as_deref().unwrap_or_default()
        )
        .to_lowercase();
        let thread = matches!(self.choice, Choice::Switch(_));
        query
            .split_whitespace()
            .all(|term| text.contains(term) || (thread && fuzzy_match(term, &self.name)))
    }

    fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }

    fn group(mut self, group: impl Into<String>) -> Self {
        self.group = Some(group.into());
        self
    }

    fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl Agent {
    fn activity(&self, current: bool) -> (&'static str, I) {
        match &self.phase {
            Phase::Working(work) if work.waiting.is_some() => (tr("等待确认"), I::ShieldCheck),
            Phase::Consent(_) | Phase::Keep { .. } | Phase::Forget(_) | Phase::Title(_) => {
                (tr("等待确认"), I::ShieldCheck)
            }
            Phase::Working(_) => (tr("正在执行"), I::LoaderCircle),
            _ if self.thread.unread => (tr("有新回复"), I::MessageSquareDot),
            _ if !self.queue.is_empty() => (tr("队列已暂停"), I::Pause),
            _ if current => (tr("当前对话"), I::MessagesSquare),
            _ => (tr("已打开"), I::MessagesSquare),
        }
    }

    pub(super) fn navigation_state(
        &self,
        cx: &App,
    ) -> (SharedString, &'static str, Option<Kind>, Option<i64>) {
        (
            self.switcher_title(cx),
            self.activity(false).0,
            self.external(),
            self.kept,
        )
    }

    fn thread_items(&self, order: Order, cx: &Context<Self>) -> Vec<Item> {
        let mut items = Vec::new();
        let mut groups: Vec<(&ConnectionConfig, Vec<Item>)> = Vec::new();
        let mut open = BTreeSet::new();
        if let Some(owner) = self.owner.upgrade() {
            let tabs = owner
                .read(cx)
                .agents
                .iter()
                .rev()
                .filter_map(WeakEntity::upgrade);
            for tab in tabs {
                let id = tab.entity_id();
                let agent = if id == cx.entity_id() {
                    self
                } else {
                    tab.read(cx)
                };
                let config = agent.access.config();
                if config.is_same_target(self.access.config()) {
                    open.extend(agent.kept);
                }
                let name = agent.switcher_title(cx);
                let (activity, icon) = agent.activity(id == cx.entity_id());
                let provider = agent.external().map_or("Tabula Agent", Kind::vendor);
                let target = format!("{} · {}", config.name, config.target_name());
                let mut item = Item::new(Choice::Switch(id), icon, name);
                item.archivable = agent.can_archive(cx);
                match order {
                    Order::Recent => items.push(
                        item.detail(format!("{activity} · {provider} · {target}"))
                            .group(tr("已打开")),
                    ),
                    Order::Database => {
                        let item = item
                            .detail(format!("{activity} · {provider}"))
                            .group(target);
                        // Preserve recency inside each database and between groups. Display
                        // names alone cannot distinguish two servers or two credentials.
                        if let Some((_, group)) = groups
                            .iter_mut()
                            .find(|(other, _)| other.is_same_target(config))
                        {
                            group.push(item);
                        } else {
                            groups.push((config, vec![item]));
                        }
                    }
                }
            }
        }
        items.extend(groups.into_iter().flat_map(|(_, rows)| rows));
        for saved in &self.history(order).results.entries {
            if !open.contains(&saved.id) {
                items.push(Item::saved(saved));
            }
        }
        items
    }

    fn model_items(&self) -> Vec<Item> {
        ai_parts::ordered_profiles(&self.models)
            .into_iter()
            .map(|p| {
                let (group, detail) = if self.models.favorite(&p.id) {
                    (
                        tr("收藏的模型").to_owned(),
                        format!("{} · {}", p.name, p.host()),
                    )
                } else {
                    (p.host(), p.name.clone())
                };
                let detail = if self
                    .models
                    .default_profile()
                    .is_some_and(|profile| profile.id == p.id)
                {
                    format!("{detail} · {}", tr("默认模型"))
                } else {
                    detail
                };
                Item::new(Choice::Model(p.id.clone()), I::Server, &p.model)
                    .group(group)
                    .detail(detail)
                    .disabled(p.target().is_err())
            })
            .collect()
    }

    fn adapter_items(&self, effort: bool) -> Vec<Item> {
        let (default, label) = if effort {
            (Choice::Effort(None), tr("默认思考强度"))
        } else {
            (Choice::VendorModel(None), tr("跟随 Agent 默认模型"))
        };
        let mut items = vec![Item::new(default, I::Bot, label)];
        let catalog = &self.vendor.catalog;
        let options = if effort {
            &catalog.efforts
        } else {
            &catalog.models
        };
        for value in &options.choices {
            let choice = if effort {
                Choice::Effort(Some(value.clone()))
            } else {
                Choice::VendorModel(Some(value.clone()))
            };
            let mut item = Item::new(choice, I::Sparkles, value.name());
            if !value.name().eq_ignore_ascii_case(value.id()) {
                item = item.detail(value.id());
            }
            items.push(item);
        }
        items
    }

    fn profile_items(&self) -> Vec<Item> {
        let mut items = vec![
            Item::new(
                Choice::Profile(None),
                I::Bot,
                by_locale("标准方案", "Standard profile"),
            )
            .detail(by_locale(
                "保留当前模型，遵守对话模式和工具权限",
                "Keep the model and use thread permissions",
            )),
        ];
        items.extend(self.models.agent_profiles.entries().iter().map(|profile| {
            let model = profile.model.as_ref().and_then(|id| self.models.get(id));
            let label = model.map_or_else(
                || by_locale("当前模型", "Current model"),
                |model| model.name.as_str(),
            );
            let detail = format!("{label} · {}", words::tools_summary(profile.tools));
            Item::new(
                Choice::Profile(Some(profile.clone())),
                I::SlidersHorizontal,
                profile.name.clone(),
            )
            .detail(detail)
            .disabled(profile.model.is_some() && model.is_none())
        }));
        items.push(Item::new(
            Choice::Settings(Section::Profiles),
            I::Settings2,
            by_locale("管理 Agent 方案…", "Manage Agent profiles…"),
        ));
        items
    }

    fn menu_items(&self, menu: Menu, cx: &Context<Self>) -> Vec<Item> {
        use Choice as C;
        let settings = |section: Section, icon, label: &'static str| {
            Item::new(C::Settings(section), icon, label)
        };
        let mut items = match menu {
            Menu::Threads => self.thread_items(Order::Recent, cx),
            Menu::Profiles => self.profile_items(),
            Menu::Models if self.external().is_some() => self.adapter_items(false),
            Menu::Models => self.model_items(),
            Menu::Effort if self.external().is_some() => self.adapter_items(true),
            Menu::Effort => {
                let mut items = vec![
                    Item::new(C::NativeEffort(None), I::RotateCcw, tr("默认思考强度"))
                        .detail(self.configured_effort().map_or("", Effort::name)),
                ];
                items.extend(Effort::ALL.map(|level| {
                    Item::new(C::NativeEffort(Some(level)), I::Sparkles, level.name())
                }));
                items
            }
            Menu::Modes => {
                let mut items = Level::ALL
                    .map(|level| {
                        let blocked = self.access.blocked(level);
                        let name = format!(
                            "{} — {}",
                            level.name(),
                            blocked.unwrap_or_else(|| level.explanation())
                        );
                        Item::new(C::Mode(level), super::view::level_icon(level), name)
                            .disabled(blocked.is_some())
                    })
                    .into_iter()
                    .collect::<Vec<_>>();
                if self.external().is_none() {
                    items.push(settings(
                        Section::Profiles,
                        I::SlidersHorizontal,
                        by_locale("管理 Agent 方案…", "Manage Agent profiles…"),
                    ));
                }
                items.push(settings(Section::Tools, I::Settings2, tr("工具与权限…")));
                items
            }
            Menu::New => {
                let mut items = vec![Item::new(C::New(None), I::Bot, "Tabula Agent")];
                for kind in Kind::ALL {
                    if self.models.external().contains_key(&kind) {
                        items.push(Item::new(C::New(Some(kind)), I::Bot, kind.vendor()));
                    } else {
                        items.push(Item::new(
                            C::Setup(kind),
                            I::Plus,
                            tf!("添加 {}…", "Add {}…", kind.vendor()),
                        ));
                    }
                }
                if self.can_branch() {
                    items.push(Item::new(
                        C::Branch(Branch::Summary),
                        I::ListCollapse,
                        by_locale("从摘要新建对话", "New thread from summary"),
                    ));
                }
                items.push(settings(
                    Section::External,
                    I::Settings2,
                    tr("管理外部 Agent…"),
                ));
                items
            }
            Menu::More => {
                let empty = self.entries.is_empty();
                vec![
                    Item::new(C::Rename, I::Pencil, tr("重命名对话"))
                        .disabled(matches!(self.phase, Phase::Title(_) | Phase::Saving)),
                    Item::new(
                        C::GenerateTitle,
                        I::Sparkles,
                        by_locale("重新生成对话标题…", "Regenerate thread title…"),
                    )
                    .disabled(!self.can_request_title()),
                    Item::new(C::Find, I::Search, tr("在对话中查找")).disabled(empty),
                    Item::new(
                        C::Branch(Branch::Latest),
                        I::GitBranch,
                        by_locale("创建对话分支", "Fork thread"),
                    )
                    .disabled(!self.can_branch()),
                    Item::new(C::Compact, I::ListCollapse, tr("压缩当前对话"))
                        .disabled(!self.can_compact()),
                    Item::new(
                        C::Branch(Branch::Summary),
                        I::ListCollapse,
                        by_locale("从摘要新建对话", "New thread from summary"),
                    )
                    .disabled(!self.can_branch()),
                    Item::new(
                        C::Transcript,
                        I::FileText,
                        by_locale("以 Markdown 打开对话", "Open thread as Markdown"),
                    )
                    .disabled(empty),
                    Item::new(C::Copy, I::Copy, tr("复制对话为 Markdown")).disabled(empty),
                    Item::new(C::Archive, I::Archive, tr("归档对话"))
                        .disabled(!self.can_archive(cx)),
                    Item::new(C::Expand, I::Maximize2, self.expand_label()).disabled(empty),
                    settings(Section::Instructions, I::BookOpen, tr("常驻指令")),
                    settings(Section::Skills, I::BookOpen, tr("Agent 技能")),
                    settings(Section::Tools, I::ShieldCheck, tr("工具与权限")),
                    settings(Section::Providers, I::Server, tr("模型提供商")),
                    settings(Section::External, I::Bot, tr("外部 Agent")),
                    settings(Section::Journal, I::ScrollText, tr("发送记录")),
                    settings(Section::General, I::Settings2, tr("Agent 设置")),
                ]
            }
            Menu::Usage => vec![
                Item::new(C::Compact, I::ListCollapse, tr("压缩当前对话"))
                    .disabled(!self.can_compact()),
                settings(Section::Context, I::Settings2, tr("上下文与用量")),
                settings(Section::Journal, I::ScrollText, tr("发送记录")),
            ],
            Menu::Context => {
                let mut items = vec![
                    Item::new(C::Quote, I::AtSign, tr("引用数据库对象或 SQL")),
                    Item::new(C::Editor, I::SquareTerminal, tr("编辑器中的 SQL"))
                        .disabled(!self.has_editor_sql(cx)),
                    Item::new(C::File, I::Paperclip, tr("附加文件或图片…")),
                    Item::new(C::Commands, I::Slash, tr("斜杠命令")),
                ];
                let (_, examples) = self.introduction();
                items.extend(
                    examples
                        .map(|(id, text)| Item::new(C::Example(id, text), I::MessageSquare, text)),
                );
                items
            }
        };
        if menu.search().is_some() {
            let query = self.picker.query.read(cx).value().trim().to_lowercase();
            items.retain(|item| item.matches(&query));
        }
        items
    }

    pub(super) fn toggle_menu(&mut self, menu: Menu, w: &mut Window, cx: &mut Context<Self>) {
        if self.picker.open == Some(menu) {
            self.close_menu(w, cx);
            return;
        }
        if menu == Menu::Models
            && self.external().is_some()
            && matches!(self.vendor.discovery, Discovery::Unloaded)
        {
            self.read_options(cx);
        }
        self.picker.history = History::default();
        self.picker.open = Some(menu);
        self.picker.filtering = false;
        self.picker.switch_on_release = false;
        self.picker.query.update(cx, |input, cx| {
            input.set_value("", w, cx);
            input.set_placeholder(menu.search().unwrap_or_default(), w, cx);
        });
        if menu == Menu::Threads {
            self.search_history(Order::Recent, 0, cx);
        }
        let items = self.menu_items(menu, cx);
        self.picker.cursor = items
            .iter()
            .position(|item| {
                if menu == Menu::Threads {
                    matches!(item.choice, Choice::Switch(id) if id != cx.entity_id())
                } else {
                    !item.disabled && self.is_current(&item.choice, cx)
                }
            })
            .or_else(|| items.iter().position(|item| !item.disabled))
            .unwrap_or_default();
        self.picker.scroll.scroll_to_item(self.picker.cursor);
        cx.notify();
    }

    pub(super) fn close_menu(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.picker.open = None;
        self.picker.history = History::default();
        self.picker.switch_on_release = false;
        self.focus_editor(w, cx);
        cx.notify();
    }

    fn is_current(&self, choice: &Choice, cx: &Context<Self>) -> bool {
        match choice {
            Choice::Switch(id) => *id == cx.entity_id(),
            Choice::Mode(level) => *level == self.level.get(),
            Choice::Profile(profile) => self.profile == *profile,
            Choice::VendorModel(value) => value == &self.vendor.selection.model,
            Choice::Effort(value) => value == &self.vendor.selection.effort,
            Choice::NativeEffort(value) => *value == self.native_effort,
            Choice::Model(id) => self.receiver() == Some(Recipient::Profile(id.clone())),
            _ => false,
        }
    }

    fn activate(&mut self, choice: &Choice, w: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(w, cx);
        match choice {
            Choice::New(kind) => cx.emit(Ask::New(*kind)),
            Choice::Setup(kind) => {
                if self.entries.is_empty()
                    && self.input.read(cx).value().is_empty()
                    && self.files.added.is_empty()
                {
                    self.setup(*kind, cx);
                } else {
                    cx.emit(Ask::SetUp(*kind));
                }
            }
            Choice::Settings(page) => cx.emit(Ask::OpenSettings(*page)),
            Choice::Model(id) => self.select_profile(id.clone(), cx),
            Choice::VendorModel(value) => self.pick_external_model(value.clone(), cx),
            Choice::Effort(value) => self.vendor.selection.effort.clone_from(value),
            Choice::NativeEffort(value) => self.set_native_effort(*value, cx),
            Choice::Profile(profile) => self.use_agent_profile(profile.as_ref(), cx),
            Choice::Mode(level) => {
                if self.access.blocked(*level).is_none() {
                    self.set_level(*level);
                }
            }
            Choice::Switch(id) => cx.emit(Ask::Switch(*id)),
            Choice::Resume(saved) => {
                if self.entries.is_empty()
                    && self.thread.title.is_none()
                    && matches!(self.phase, Phase::Idle)
                    && self.input.read(cx).value().is_empty()
                    && self.files.added.is_empty()
                    && !self.reading_material()
                {
                    self.open_saved(saved.clone(), w, cx);
                } else {
                    cx.emit(Ask::Restore(saved.clone()));
                }
            }
            Choice::Archive => self.archive(w, cx),
            Choice::Rename => self.rename(w, cx),
            Choice::GenerateTitle => self.preview_title(w, cx),
            Choice::Find => self.find_in_thread(w, cx),
            Choice::Branch(at) => cx.emit(Ask::Branch(*at)),
            Choice::Compact => self.compact_thread(w, cx),
            Choice::Copy => self.copy_thread(cx),
            Choice::Transcript => cx.emit(Ask::OpenTranscript),
            Choice::Expand => self.expand_editor(w, cx),
            Choice::Quote => self.insert_text("@", w, cx),
            Choice::Editor => self.quote_editor(w, cx),
            Choice::File => self.choose_files(cx),
            Choice::Commands => self.insert_text("/", w, cx),
            Choice::Example(_, text) => self.insert_text(text, w, cx),
        }
        cx.notify();
    }

    fn use_agent_profile(&mut self, choice: Option<&AgentProfile>, cx: &mut Context<Self>) {
        if self.external().is_some() || !matches!(self.phase, Phase::Idle) {
            return;
        }
        if let Some(profile) = choice {
            if self.models.agent_profiles.get(&profile.id) != Some(profile)
                || profile
                    .model
                    .as_ref()
                    .is_some_and(|id| self.models.get(id).is_none())
            {
                self.problem = Some(agent_profiles::missing().to_owned());
                return;
            }
            if let Some(model) = &profile.model {
                self.select_profile(model.clone(), cx);
            }
        }
        if self.profile.as_ref() != choice {
            self.queue.pause();
            self.profile = choice.cloned();
            self.unsaved = true;
            self.dismiss_completions(cx);
            self.sync_steering();
        }
        self.wanted = None;
        self.problem = None;
        cx.notify();
    }

    fn select_profile(&mut self, id: ProfileId, cx: &mut Context<Self>) {
        if self.models.get(&id).is_some() && self.external().is_none() {
            self.wanted = None;
            if self.receiver().as_ref() != Some(&Recipient::Profile(id.clone())) {
                self.native_effort = None;
            }
            self.chosen = Some(Recipient::Profile(id));
            self.check_title_target();
            self.sync_steering();
            self.problem = None;
            if matches!(self.phase, Phase::Consent(_)) {
                self.phase = Phase::Idle;
            }
            cx.notify();
        }
    }

    pub(super) fn cycle_favorite(&mut self, cx: &mut Context<Self>) {
        let current = match self.receiver() {
            Some(Recipient::Profile(id)) => Some(id),
            _ => None,
        };
        if let Some(next) = ai_parts::next_favorite(&self.models, current.as_ref()) {
            self.select_profile(next, cx);
        }
    }

    fn favorite_model(&mut self, id: ProfileId, cx: &mut Context<Self>) {
        let enabled = !self.models.favorite(&id);
        self.save_model_preference(move || ai::set_favorite(&id, enabled), cx);
    }

    fn save_model_preference(
        &self,
        change: impl FnOnce() -> anyhow::Result<AiSettings> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime.run_blocking(change).await;
            let _ = this.update(cx, |s, cx| {
                match result {
                    Ok(settings) => cx.emit(Ask::Saved(settings)),
                    Err(error) => s.problem = Some(error_text(&error)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Ctrl-Tab walks recent open tabs. Filtering the list switches to explicit confirmation,
    /// so a saved transcript is only restored on a click or Enter.
    pub(super) fn cycle_thread(&mut self, forward: bool, w: &mut Window, cx: &mut Context<Self>) {
        let visible = self.picker.open == Some(Menu::Threads);
        if self.input.read(cx).is_composing() || self.picker.query.read(cx).is_composing() {
            return;
        }
        if !visible {
            self.toggle_menu(Menu::Threads, w, cx);
        }
        let items = self.menu_items(Menu::Threads, cx);
        let tabs = items
            .iter()
            .take_while(|item| matches!(item.choice, Choice::Switch(_)))
            .count();
        if tabs == 0 {
            return;
        }
        let current = if visible {
            self.picker.cursor.min(tabs - 1)
        } else {
            items
                .iter()
                .position(|item| self.is_current(&item.choice, cx))
                .unwrap_or_default()
        };
        let delta = if forward { 1 } else { tabs - 1 };
        self.picker.cursor = (current + delta) % tabs;
        self.picker.scroll.scroll_to_item(self.picker.cursor);
        self.picker.switch_on_release = w.modifiers().control && !self.picker.filtering;
        cx.notify();
    }

    fn switch_on_release(
        &mut self,
        event: &ModifiersChangedEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !event.modifiers.control
            && self.picker.open == Some(Menu::Threads)
            && std::mem::take(&mut self.picker.switch_on_release)
            && !self.picker.query.read(cx).is_composing()
        {
            let items = self.menu_items(Menu::Threads, cx);
            if let Some(item) = items.get(self.picker.cursor)
                && matches!(item.choice, Choice::Switch(_))
            {
                self.activate(&item.choice, w, cx);
            }
        }
    }

    fn picker_key(&mut self, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.picker.open else { return };
        if self.picker.query.read(cx).is_composing() {
            return;
        }
        let key = &event.keystroke;
        match key.key.as_str() {
            "escape" => self.close_menu(w, cx),
            // A footer action or favorite button reached with Tab owns Enter.
            _ if !self.picker.query.focus_handle(cx).is_focused(w)
                && !self.picker.focus.is_focused(w) =>
            {
                return;
            }
            "tab" if menu == Menu::Threads && key.modifiers.control => {
                self.cycle_thread(!key.modifiers.shift, w, cx);
            }
            "up" | "down" => {
                let items = self.menu_items(menu, cx);
                let count = items.len();
                for _ in 0..count {
                    let step = if key.key == "down" { 1 } else { count - 1 };
                    self.picker.cursor = (self.picker.cursor + step) % count;
                    if items
                        .get(self.picker.cursor)
                        .is_some_and(|item| !item.disabled)
                    {
                        break;
                    }
                }
                self.picker.scroll.scroll_to_item(self.picker.cursor);
                cx.notify();
            }
            "enter" => {
                let items = self.menu_items(menu, cx);
                if let Some(item) = items.get(self.picker.cursor).filter(|item| !item.disabled) {
                    self.activate(&item.choice, w, cx);
                } else if menu == Menu::Models
                    && self.external().is_none()
                    && self.models.profiles().is_empty()
                {
                    self.activate(&Choice::Settings(Section::Providers), w, cx);
                }
            }
            _ => return,
        }
        w.prevent_default();
        cx.stop_propagation();
    }

    fn picker_row(&self, item: Item, highlight: bool, cx: &Context<Self>) -> Div {
        let current = self.is_current(&item.choice, cx);
        let name = match &item.choice {
            Choice::Resume(saved) => tf!("继续对话“{}”", "Go on with “{}”", saved.title),
            _ if !item.detail.is_empty() => format!("{} · {}", item.name, item.detail),
            _ => item.name.clone(),
        };
        let extra = match &item.choice {
            Choice::Profile(profile) => {
                let chosen = profile.clone();
                let active = self.models.agent_profiles.starting() == chosen.as_ref();
                let id = profile
                    .as_ref()
                    .map_or_else(|| "standard".to_owned(), |p| p.id.to_string());
                let name = &item.name;
                let hint = if active {
                    tf!("默认方案 · {name}", "Default profile · {name}")
                } else {
                    tf!("将“{name}”设为默认方案", "Set “{name}” as default profile")
                };
                Some(
                    switched(
                        icon_btn(
                            SharedString::from(format!("agent-default-profile-{id}")),
                            I::Star,
                            hint,
                        ),
                        active,
                    )
                    .disabled(active || item.disabled)
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.close_menu(w, cx);
                        let selected = chosen.clone();
                        s.save_model_preference(
                            move || agent_profiles::set_default(selected.as_ref()),
                            cx,
                        );
                    })),
                )
            }
            Choice::Model(id) => {
                let favorite = self.models.favorite(id);
                let id = id.clone();
                Some(
                    switched(
                        icon_btn(
                            SharedString::from(format!("agent-favorite-{id}")),
                            I::Star,
                            if favorite {
                                tr("取消收藏模型")
                            } else {
                                tr("收藏模型")
                            },
                        ),
                        favorite,
                    )
                    .on_click(cx.listener(move |s, _, _, cx| s.favorite_model(id.clone(), cx))),
                )
            }
            Choice::Switch(id) if item.archivable => {
                let id = *id;
                let title = &item.name;
                let label = tf!("归档对话“{title}”", "Archive thread “{title}”");
                Some(
                    icon_btn(("agent-archive-thread", id.as_u64()), I::Archive, label).on_click(
                        cx.listener(move |s, _, w, cx| {
                            s.close_menu(w, cx);
                            cx.emit(Ask::Archive(id));
                        }),
                    ),
                )
            }
            Choice::Resume(saved) => {
                let saved = saved.clone();
                Some(
                    icon_btn(
                        ("agent-remove-saved", saved.id.unsigned_abs()),
                        I::Trash,
                        tr("删除已保存的对话"),
                    )
                    .disabled(!matches!(self.phase, Phase::Idle))
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.close_menu(w, cx);
                        s.ask_to_forget(saved.clone(), w, cx);
                    })),
                )
            }
            _ => None,
        };
        let show_tools = matches!(item.choice, Choice::Profile(_));
        let choice = item.choice;
        row()
            .w_full()
            .rounded_md()
            .when(highlight, |r| r.bg(selected()))
            .child(
                row()
                    .id(choice.key())
                    .test_support()
                    .role(Role::ListBoxOption)
                    .aria_label(name)
                    .aria_selected(current)
                    .gap_2()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .py_1p5()
                    .rounded_md()
                    .when(item.disabled, |r| r.opacity(0.55))
                    .when(!item.disabled, |r| {
                        r.cursor_pointer()
                            .hover(|r| r.bg(hover()))
                            .on_click(cx.listener(move |s, _, w, cx| s.activate(&choice, w, cx)))
                    })
                    .child(
                        glyph(if current { I::Check } else { item.icon }, 14.)
                            .text_color(if current { accent() } else { muted() }),
                    )
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(div().line_clamp(2).child(item.name))
                            .when(!item.detail.is_empty(), |col| {
                                col.child(
                                    div()
                                        .when(!show_tools, |line| line.truncate())
                                        .text_xs()
                                        .text_color(muted())
                                        .child(item.detail),
                                )
                            }),
                    )
                    .a11y_disabled(item.disabled),
            )
            .children(extra)
    }

    fn default_actions(&self, cx: &Context<Self>) -> Option<Div> {
        let Recipient::Profile(id) = self.receiver()? else {
            return None;
        };
        let default = self.models.default_profile()?;
        if default.id == id {
            return None;
        }
        let current = self.models.get(&id)?;
        let reset = default.id.clone();
        Some(
            row()
                .gap_1()
                .flex_wrap()
                .child(
                    tool("agent-model-reset", I::RotateCcw, tr("重置为默认模型"))
                        .disabled(default.target().is_err())
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.activate(&Choice::Model(reset.clone()), w, cx)
                        })),
                )
                .child(
                    tool("agent-model-default", I::Check, tr("设为默认模型"))
                        .disabled(current.target().is_err())
                        .on_click(cx.listener(move |s, _, w, cx| {
                            if s.receiver() == Some(Recipient::Profile(id.clone())) {
                                let chosen = id.clone();
                                s.close_menu(w, cx);
                                s.save_model_preference(move || ai::choose_default(&chosen), cx);
                            }
                        })),
                ),
        )
    }

    fn model_footer(&self, cx: &Context<Self>) -> Div {
        let external = self.external().is_some();
        let (section, name) = if external {
            (Section::External, tr("配置外部 Agent…"))
        } else {
            (Section::Providers, tr("配置提供商…"))
        };
        let notice = match &self.vendor.discovery {
            Discovery::Loading { .. } => Some((tr("正在读取可用模型…"), muted())),
            Discovery::Failed(error) => Some((error.as_str(), danger())),
            Discovery::Ready if self.vendor.catalog.models.choices.is_empty() => Some((
                tr("此 Agent 没有提供可选模型，将使用它的默认配置。"),
                muted(),
            )),
            _ => None,
        };
        column()
            .mt_1()
            .pt_1()
            .border_t_1()
            .border_color(line())
            .children(self.default_actions(cx))
            .when_some(notice.filter(|_| external), |col, (text, color)| {
                col.child(
                    div()
                        .id("agent-discovery")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(text.to_owned())
                        .p_2()
                        .text_xs()
                        .text_color(color)
                        .child(text.to_owned()),
                )
            })
            .child(
                row()
                    .justify_between()
                    .child(tool("agent-configure-models", I::Settings2, name).on_click(
                        cx.listener(move |s, _, w, cx| {
                            s.activate(&Choice::Settings(section), w, cx)
                        }),
                    ))
                    .when(external, |footer| {
                        footer.child(
                            icon_btn("agent-refresh-models", I::RefreshCw, tr("刷新模型列表"))
                                .disabled(matches!(
                                    self.vendor.discovery,
                                    Discovery::Loading { .. }
                                ))
                                .on_click(cx.listener(|s, _, _, cx| s.read_options(cx))),
                        )
                    }),
            )
    }

    fn item_rows(&self, items: Vec<Item>, selected: Option<usize>, cx: &Context<Self>) -> Vec<Div> {
        let mut last_group = None;
        items
            .into_iter()
            .enumerate()
            .map(|(index, item)| {
                // A heading belongs to its first result so keyboard and scroll indices match.
                let heading = if item.group == last_group {
                    None
                } else {
                    last_group.clone_from(&item.group);
                    last_group.clone()
                };
                column()
                    .flex_shrink_0()
                    .when_some(heading, |col, title| {
                        col.child(
                            div()
                                .px_2()
                                .pt_1p5()
                                .pb_1()
                                .truncate()
                                .font_medium()
                                .text_xs()
                                .text_color(muted())
                                .child(title),
                        )
                    })
                    .child(self.picker_row(item, selected == Some(index), cx))
            })
            .collect()
    }

    fn panel(&self, menu: Menu, cx: &Context<Self>) -> Div {
        let items = self.menu_items(menu, cx);
        let query = menu.search();
        let wide = query.is_some() || matches!(menu, Menu::Modes | Menu::Context | Menu::Usage);
        column()
            .w(rems(if wide { 22. } else { 15. }))
            .text_size(rems(0.84))
            .text_color(ink())
            .when(menu == Menu::Threads, |section| {
                self.with_page_keys(section, Order::Recent, cx)
            })
            .track_focus(&self.picker.focus)
            .capture_key_down(cx.listener(Self::picker_key))
            .on_modifiers_changed(cx.listener(Self::switch_on_release))
            .when(menu == Menu::Usage, |panel| {
                panel.child(self.usage_details())
            })
            .when_some(query, |section, hint| {
                section.child(
                    div().mb_1().border_b_1().border_color(line()).child(
                        Input::new(&self.picker.query)
                            .appearance(false)
                            .aria_label(hint)
                            .prefix(glyph(I::Search, 14.))
                            .cleanable(true),
                    ),
                )
            })
            .child(
                column()
                    .id("agent-picker-list")
                    .overflow_y_scroll()
                    .track_scroll(&self.picker.scroll)
                    .max_h(rems(19.))
                    .when(
                        items.is_empty() && self.picker.history.loading.is_none(),
                        |list| {
                            list.child(div().p_2().text_color(muted()).child(match menu {
                                Menu::Models
                                    if self.external().is_none()
                                        && self.models.profiles().is_empty() =>
                                {
                                    tr("还没有模型配置。")
                                }
                                Menu::Models => tr("没有匹配的模型"),
                                Menu::Profiles => {
                                    by_locale("没有匹配的方案", "No matching profiles")
                                }
                                _ => tr("没有匹配的对话"),
                            }))
                        },
                    )
                    .children(self.item_rows(items, Some(self.picker.cursor), cx)),
            )
            .when(menu == Menu::Threads, |col| {
                col.children(self.history_controls(Order::Recent, cx))
                    .child(self.sidebar_action(cx))
            })
            .when(menu == Menu::Models, |col| col.child(self.model_footer(cx)))
    }

    pub(super) fn menu(&self, menu: Menu, trigger: Button, cx: &Context<Self>) -> Popover {
        let owner = cx.weak_entity();
        let focus = if menu.search().is_some() {
            self.picker.query.focus_handle(cx)
        } else {
            self.picker.focus.clone()
        };
        Popover::new(SharedString::from(format!("agent-menu-{menu:?}")))
            .trigger(trigger)
            .open(self.picker.open == Some(menu))
            .track_focus(&focus)
            .anchor(menu.anchor())
            .on_open_change(cx.listener(move |s, open: &bool, w, cx| {
                if *open && s.picker.open != Some(menu) {
                    s.toggle_menu(menu, w, cx);
                } else if !*open && s.picker.open == Some(menu) {
                    s.close_menu(w, cx);
                }
            }))
            .content(move |_, _, cx| {
                owner
                    .update(cx, |s, cx| s.panel(menu, cx))
                    .unwrap_or_else(|_| div())
            })
    }
}
