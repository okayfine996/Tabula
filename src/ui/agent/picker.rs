//! Menus attached to the thread toolbar and composer. Keyboard and pointer paths
//! share the same commands, availability checks and return focus.
use gpui_kit::{base::A11yDisabledExt as _, component::popover::Popover};

use super::{external::Discovery, *};
use crate::ai::external::OptionValue;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Menu {
    Threads,
    New,
    More,
    Context,
    Modes,
    Models,
    Effort,
}

impl Menu {
    fn search(self) -> Option<&'static str> {
        match self {
            Self::Threads => Some(tr("搜索对话")),
            Self::Models => Some(tr("搜索模型或提供商")),
            _ => None,
        }
    }

    fn anchor(self) -> Anchor {
        match self {
            Self::Threads => Anchor::TopLeft,
            Self::New | Self::More => Anchor::TopRight,
            Self::Context => Anchor::BottomLeft,
            Self::Modes | Self::Models | Self::Effort => Anchor::BottomRight,
        }
    }
}

pub(super) struct Picker {
    open: Option<Menu>,
    query: Entity<InputState>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    cursor: usize,
}

impl Picker {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Agent>) -> Self {
        let query = cx.new(|cx| InputState::new(w, cx));
        cx.subscribe(&query, |s, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                s.picker.cursor = 0;
                s.picker.scroll.scroll_to_item(0);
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
    Mode(Level),
    Switch(EntityId),
    Resume(SavedTitle),
    Rename,
    Find,
    Copy,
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
            Self::VendorModel(Some(value)) => format!("external-{}", value.id()),
            Self::Effort(Some(value)) => format!("effort-{}", value.id()),
            other => format!("{other:?}"),
        };
        format!("agent-choice-{part}").into()
    }
}

struct Item {
    choice: Choice,
    icon: I,
    name: String,
    detail: String,
    group: Option<String>,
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
            disabled: false,
        }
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
    fn thread_items(&self, cx: &Context<Self>) -> Vec<Item> {
        let mut items = Vec::new();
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
                let activity = match &agent.phase {
                    Phase::Working(work) if work.waiting.is_some() => tr("等待确认"),
                    Phase::Working(_) => tr("正在执行"),
                    _ if id == cx.entity_id() => tr("当前对话"),
                    _ => tr("已打开"),
                };
                let provider = agent.external().map_or("Tabula Agent", Kind::vendor);
                let detail = format!(
                    "{activity} · {provider} · {} · {}",
                    config.name,
                    config.target_name()
                );
                items.push(
                    Item::new(Choice::Switch(id), I::MessagesSquare, name)
                        .detail(detail)
                        .group(tr("已打开")),
                );
            }
        }
        for saved in self.saved.iter().filter(|saved| !open.contains(&saved.id)) {
            let detail = format!("{} · {}", tr("已保存的对话"), saved.saved_at);
            items.push(
                Item::new(
                    Choice::Resume(saved.clone()),
                    I::ClockArrowLeft,
                    saved.title.clone(),
                )
                .detail(detail)
                .group(tr("已保存的对话")),
            );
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

    fn menu_items(&self, menu: Menu, cx: &Context<Self>) -> Vec<Item> {
        use Choice as C;
        let settings = |section: Section, icon, label: &'static str| {
            Item::new(C::Settings(section), icon, label)
        };
        let mut items = match menu {
            Menu::Threads => self.thread_items(cx),
            Menu::Models if self.external().is_some() => self.adapter_items(false),
            Menu::Models => self.model_items(),
            Menu::Effort => self.adapter_items(true),
            Menu::Modes => {
                let mut items = Level::ALL
                    .map(|level| {
                        let blocked = self.access.blocked(level);
                        let name = format!(
                            "{} — {}",
                            level.name(),
                            blocked.unwrap_or_else(|| level.explanation())
                        );
                        Item::new(C::Mode(level), I::ShieldCheck, name).disabled(blocked.is_some())
                    })
                    .into_iter()
                    .collect::<Vec<_>>();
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
                    Item::new(C::Rename, I::Pencil, tr("重命名对话")),
                    Item::new(C::Find, I::Search, tr("在对话中查找")).disabled(empty),
                    Item::new(C::Copy, I::Copy, tr("复制对话为 Markdown")).disabled(empty),
                    Item::new(C::Expand, I::Maximize2, self.expand_label()).disabled(empty),
                    settings(Section::Skills, I::BookOpen, tr("Agent 技能")),
                    settings(Section::Tools, I::ShieldCheck, tr("工具与权限")),
                    settings(Section::Providers, I::Server, tr("模型提供商")),
                    settings(Section::External, I::Bot, tr("外部 Agent")),
                    settings(Section::Journal, I::ScrollText, tr("发送记录")),
                    settings(Section::General, I::Settings2, tr("Agent 设置")),
                ]
            }
            Menu::Context => {
                let mut items = vec![
                    Item::new(C::Quote, I::AtSign, tr("引用数据库对象或 SQL")),
                    Item::new(C::Editor, I::SquareTerminal, tr("编辑器中的 SQL"))
                        .disabled(!self.has_editor_sql(cx)),
                    Item::new(C::File, I::Paperclip, tr("附加文件或图片…")),
                    Item::new(C::Commands, I::Slash, tr("斜杠命令")),
                ];
                let (_, examples) = words::start(self.model(), self.level.get());
                items.extend(
                    examples
                        .map(|(id, text)| Item::new(C::Example(id, text), I::MessageSquare, text)),
                );
                items
            }
        };
        if menu.search().is_some() {
            let query = self.picker.query.read(cx).value().trim().to_lowercase();
            if !query.is_empty() {
                items.retain(|item| {
                    let text = format!(
                        "{} {} {}",
                        item.name,
                        item.detail,
                        item.group.as_deref().unwrap_or_default()
                    )
                    .to_lowercase();
                    query.split_whitespace().all(|term| text.contains(term))
                });
            }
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
        self.picker.open = Some(menu);
        self.picker.query.update(cx, |input, cx| {
            input.set_value("", w, cx);
            input.set_placeholder(menu.search().unwrap_or_default(), w, cx);
        });
        if menu == Menu::Threads {
            self.list_saved(w, cx);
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
        self.focus_editor(w, cx);
        cx.notify();
    }

    fn is_current(&self, choice: &Choice, cx: &Context<Self>) -> bool {
        match choice {
            Choice::Switch(id) => *id == cx.entity_id(),
            Choice::Mode(level) => *level == self.level.get(),
            Choice::VendorModel(value) => value == &self.vendor.selection.model,
            Choice::Effort(value) => value == &self.vendor.selection.effort,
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
                    && !self.files.is_reading()
                {
                    self.open_saved(saved.clone(), w, cx);
                } else {
                    cx.emit(Ask::Restore(saved.clone()));
                }
            }
            Choice::Rename => self.rename(w, cx),
            Choice::Find => self.find_in_thread(w, cx),
            Choice::Copy => self.copy_thread(cx),
            Choice::Expand => self.expand_editor(w, cx),
            Choice::Quote => self.insert_text("@", w, cx),
            Choice::Editor => self.quote_editor(w, cx),
            Choice::File => self.choose_files(cx),
            Choice::Commands => self.insert_text("/", w, cx),
            Choice::Example(_, text) => self.insert_text(text, w, cx),
        }
        cx.notify();
    }

    fn select_profile(&mut self, id: ProfileId, cx: &mut Context<Self>) {
        if self.models.get(&id).is_some() && self.external().is_none() {
            self.wanted = None;
            self.chosen = Some(Recipient::Profile(id));
            self.problem = None;
            if matches!(self.phase, Phase::Consent(_)) {
                self.phase = Phase::Idle;
            }
            cx.notify();
        }
    }

    pub(super) fn cycle_favorite(&mut self, cx: &mut Context<Self>) {
        let favorites = ai_parts::ordered_profiles(&self.models)
            .into_iter()
            .filter(|p| self.models.favorite(&p.id) && p.target().is_ok())
            .map(|p| p.id.clone())
            .collect::<Vec<_>>();
        let current = self.receiver();
        let index = favorites
            .iter()
            .position(|id| current == Some(Recipient::Profile(id.clone())))
            .map_or(0, |index| index + 1);
        if let Some(next) = favorites.get(index).or_else(|| favorites.first()).cloned() {
            self.select_profile(next, cx);
        }
    }

    fn favorite_model(&mut self, id: ProfileId, cx: &mut Context<Self>) {
        let enabled = !self.models.favorite(&id);
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || ai::set_favorite(&id, enabled))
                .await;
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
                                        .truncate()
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

    fn panel(&self, menu: Menu, cx: &Context<Self>) -> Div {
        let items = self.menu_items(menu, cx);
        let query = menu.search();
        let wide = query.is_some() || menu == Menu::Modes || menu == Menu::Context;
        let mut last_group = None;
        column()
            .w(rems(if wide { 22. } else { 15. }))
            .text_size(rems(0.84))
            .text_color(ink())
            .track_focus(&self.picker.focus)
            .capture_key_down(cx.listener(Self::picker_key))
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
                    .when(items.is_empty(), |list| {
                        list.child(div().p_2().text_color(muted()).child(match menu {
                            Menu::Models
                                if self.external().is_none()
                                    && self.models.profiles().is_empty() =>
                            {
                                tr("还没有模型配置。")
                            }
                            Menu::Models => tr("没有匹配的模型"),
                            _ => tr("没有匹配的对话"),
                        }))
                    })
                    .children(items.into_iter().enumerate().map(|(index, item)| {
                        // A heading belongs to its first result so keyboard and scroll
                        // indices still count exactly one child per selectable item.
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
                            .child(self.picker_row(item, self.picker.cursor == index, cx))
                    })),
            )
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
