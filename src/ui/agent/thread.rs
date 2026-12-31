//! Thread-level actions, title editing and local transcript search.
use gpui_kit::component::input::Escape;

use super::{picker::Menu, *};

const CONTEXT: &str = "TabulaAgent";
const TITLE_LIMIT: usize = 80;

gpui_kit::actions!([
    AgentHistory,
    AgentNewMenu,
    AgentOptions,
    AgentSettings,
    AgentSkills,
    AgentTools,
    AgentModels,
    AgentEffort,
    AgentCycleEffort,
    AgentEditQueued,
    AgentPermissions,
    AgentFind,
    AgentNextMatch,
    AgentPreviousMatch,
    AgentExpand,
    AgentFavorites,
    AgentContext,
]);

pub(crate) fn bind_agent_keys(cx: &mut App) {
    let scope = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("ctrl-tab", AgentHistory, scope),
        KeyBinding::new("cmd-alt-shift-n", AgentNewMenu, scope),
        KeyBinding::new("ctrl-alt-shift-n", AgentNewMenu, scope),
        KeyBinding::new("cmd-alt-m", AgentOptions, scope),
        KeyBinding::new("ctrl-alt-m", AgentOptions, scope),
        KeyBinding::new("cmd-alt-c", AgentSettings, scope),
        KeyBinding::new("ctrl-alt-c", AgentSettings, scope),
        KeyBinding::new("cmd-alt-l", AgentSkills, scope),
        KeyBinding::new("ctrl-alt-l", AgentSkills, scope),
        KeyBinding::new("cmd-alt-p", AgentTools, scope),
        KeyBinding::new("ctrl-alt-p", AgentTools, scope),
        KeyBinding::new("cmd-alt-/", AgentModels, scope),
        KeyBinding::new("ctrl-alt-/", AgentModels, scope),
        KeyBinding::new("cmd-alt-'", AgentEffort, scope),
        KeyBinding::new("ctrl-alt-'", AgentEffort, scope),
        KeyBinding::new("ctrl-'", AgentCycleEffort, scope),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-ctrl-e", AgentEditQueued, scope),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-alt-e", AgentEditQueued, scope),
        KeyBinding::new("cmd-alt-a", AgentPermissions, scope),
        KeyBinding::new("ctrl-alt-a", AgentPermissions, scope),
        KeyBinding::new("cmd-f", AgentFind, scope),
        KeyBinding::new("ctrl-f", AgentFind, scope),
        KeyBinding::new("cmd-g", AgentNextMatch, scope),
        KeyBinding::new("ctrl-g", AgentNextMatch, scope),
        KeyBinding::new("cmd-shift-g", AgentPreviousMatch, scope),
        KeyBinding::new("ctrl-shift-g", AgentPreviousMatch, scope),
        KeyBinding::new("shift-alt-escape", AgentExpand, scope),
        KeyBinding::new("alt-tab", AgentFavorites, scope),
        KeyBinding::new("ctrl-;", AgentContext, scope),
    ]);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edit {
    Title,
    Search,
}

pub(super) struct Controls {
    pub(super) title: Option<SharedString>,
    pub(super) expanded: bool,
    pub(super) welcome_closed: bool,
    field: Entity<InputState>,
    editing: Option<Edit>,
    matches: Vec<usize>,
    cursor: usize,
}

impl Controls {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Agent>) -> Self {
        let field = cx.new(|cx| InputState::new(w, cx));
        cx.subscribe_in(&field, w, |s, _, event: &InputEvent, w, cx| match event {
            InputEvent::Change if s.thread.editing == Some(Edit::Search) => s.search(cx),
            InputEvent::PressEnter { shift, .. } => {
                if s.thread.editing == Some(Edit::Title) {
                    s.accept_title(w, cx);
                } else {
                    s.find_next(!shift, cx);
                }
            }
            _ => {}
        })
        .detach();
        Self {
            title: None,
            expanded: false,
            welcome_closed: false,
            field,
            editing: None,
            matches: Vec::new(),
            cursor: 0,
        }
    }
}

impl Entry {
    fn matches_search(&self, needle: &str) -> bool {
        self.visible_text().to_lowercase().contains(needle)
    }
}

impl Agent {
    /// Give untitled drafts a searchable label in the switcher. Keep their text
    /// out of the tab bar and off disk.
    pub(super) fn switcher_title(&self, cx: &App) -> SharedString {
        if self.entries.is_empty() && self.thread.title.is_none() {
            let draft = self.input.read(cx).value();
            if let Some(line) = draft.lines().map(str::trim).find(|line| !line.is_empty()) {
                let preview = line.chars().take(TITLE_LIMIT).collect::<String>();
                return tf!("草稿 · {preview}", "Draft · {preview}").into();
            }
        }
        self.thread_name()
    }

    pub(super) fn thread_name(&self) -> SharedString {
        if self.entries.is_empty() && self.thread.title.is_none() {
            let agent = self.external().map_or("Tabula Agent", Kind::vendor);
            tf!("新建 {agent} 对话", "New {agent} Thread").into()
        } else {
            Self::title(self)
        }
    }

    pub(super) fn rename(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.thread.editing = Some(Edit::Title);
        let title = self.thread_name();
        self.thread.field.update(cx, |field, cx| {
            field.set_placeholder(tr("对话标题"), w, cx);
            field.set_value(title, w, cx);
            field.focus(w, cx);
            field.select_all(w, cx);
        });
        cx.notify();
    }

    fn accept_title(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let title = self.thread.field.read(cx).value();
        let name = title.trim();
        if name.chars().count() > TITLE_LIMIT || name.chars().any(char::is_control) {
            self.problem = Some(tr("对话标题最多 80 个字符，不能包含控制字符").to_owned());
            cx.notify();
            return;
        }
        self.thread.title = (!name.is_empty()).then(|| name.to_owned().into());
        self.unsaved = true;
        self.problem = None;
        self.end_edit(w, cx);
    }

    fn end_edit(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.thread.editing = None;
        self.thread.matches.clear();
        self.focus_editor(w, cx);
        cx.notify();
    }

    pub(super) fn find_in_thread(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.entries.is_empty() {
            return;
        }
        let continuing = self.thread.editing == Some(Edit::Search);
        self.thread.expanded = false;
        self.thread.editing = Some(Edit::Search);
        self.thread.field.update(cx, |input, cx| {
            if !continuing {
                input.set_value("", w, cx);
            }
            input.set_placeholder(tr("在对话中查找"), w, cx);
            input.focus(w, cx);
            input.select_all(w, cx);
        });
        self.search(cx);
    }

    pub(super) fn search(&mut self, cx: &mut Context<Self>) {
        if self.thread.editing != Some(Edit::Search) {
            return;
        }
        let needle = self.thread.field.read(cx).value().trim().to_lowercase();
        self.thread.cursor = 0;
        self.thread.matches.clear();
        if !needle.is_empty() {
            self.thread.matches.extend(
                self.entries
                    .iter()
                    .enumerate()
                    .filter_map(|(i, entry)| entry.matches_search(&needle).then_some(i)),
            );
        }
        self.reveal_match(cx);
    }

    /// While an answer streams, only the changed row needs checking. Keep the reader
    /// on the same result when another match appears or a tool changes its title.
    pub(super) fn update_search_row(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.thread.editing != Some(Edit::Search) {
            return;
        }
        let Some(entry) = self.entries.get(index) else {
            return;
        };
        let position = self.thread.matches.binary_search(&index);
        if position.is_ok() && matches!(entry, Entry::Text { .. }) {
            // Reply text is append-only.
            return;
        }
        let needle = self.thread.field.read(cx).value().trim().to_lowercase();
        if needle.is_empty() {
            return;
        }
        let current = self.matched();
        let matches = &mut self.thread.matches;
        match (position, entry.matches_search(&needle)) {
            (Err(at), true) => matches.insert(at, index),
            (Ok(at), false) => {
                matches.remove(at);
            }
            _ => return,
        }
        if let Some(row) = current
            && let Ok(cursor) = matches.binary_search(&row)
        {
            self.thread.cursor = cursor;
        } else {
            self.thread.cursor = self.thread.cursor.min(matches.len().saturating_sub(1));
            self.reveal_match(cx);
        }
    }

    fn find_next(&mut self, forward: bool, cx: &mut Context<Self>) {
        let n = self.thread.matches.len();
        if self.thread.editing != Some(Edit::Search) || n == 0 {
            return;
        }
        let step = if forward { 1 } else { n - 1 };
        self.thread.cursor = (self.thread.cursor + step) % n;
        self.reveal_match(cx);
    }

    pub(super) fn matched(&self) -> Option<usize> {
        if self.thread.editing != Some(Edit::Search) {
            return None;
        }
        self.thread.matches.get(self.thread.cursor).copied()
    }

    fn reveal_match(&self, cx: &mut Context<Self>) {
        if let Some(index) = self.matched() {
            self.scroller
                .update(cx, |list, cx| list.scroll_to_item(index, cx));
        }
        cx.notify();
    }

    pub(super) fn edit_bar(&self, cx: &Context<Self>) -> Option<Div> {
        let edit = self.thread.editing?;
        let search = edit == Edit::Search;
        let label = if search {
            tr("在对话中查找")
        } else {
            tr("对话标题")
        };
        let n = self.thread.matches.len();
        let pos = if n == 0 { 0 } else { self.thread.cursor + 1 };
        Some(
            row()
                .px_2()
                .gap_1()
                .py_1()
                .border_b_1()
                .border_color(line())
                .capture_action(cx.listener(|s, _: &Escape, w, cx| {
                    if !s.thread.field.read(cx).is_composing() {
                        s.end_edit(w, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(glyph(if search { I::Search } else { I::Pencil }, 14.).text_color(muted()))
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(&self.thread.field)
                            .small()
                            .appearance(false)
                            .aria_label(label),
                    ),
                )
                .when(search, |r| {
                    r.child(
                        div()
                            .id("agent-match-count")
                            .test_support()
                            .role(Role::Status)
                            .aria_label(format!("{pos} / {n}"))
                            .text_xs()
                            .text_color(muted())
                            .child(format!("{pos} / {n}")),
                    )
                    .child(
                        icon_btn("agent-prev", I::ChevronUp, tr("上一个匹配"))
                            .disabled(n == 0)
                            .on_click(cx.listener(|s, _, _, cx| s.find_next(false, cx))),
                    )
                    .child(
                        icon_btn("agent-next", I::ChevronDown, tr("下一个匹配"))
                            .disabled(n == 0)
                            .on_click(cx.listener(|s, _, _, cx| s.find_next(true, cx))),
                    )
                })
                .when(!search, |r| {
                    r.child(
                        icon_btn("agent-rename-ok", I::Check, tr("确认重命名"))
                            .on_click(cx.listener(|s, _, w, cx| s.accept_title(w, cx))),
                    )
                })
                .child(
                    icon_btn("agent-edit-close", I::X, tr("关闭"))
                        .on_click(cx.listener(|s, _, w, cx| s.end_edit(w, cx))),
                ),
        )
    }

    /// Editing a prompt creates an unsent follow-up. Replacing an earlier turn would
    /// hide tool results and write confirmations without undoing database changes.
    pub(super) fn revise(&mut self, id: u64, w: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.phase, Phase::Idle) || self.thread.editing == Some(Edit::Title) {
            return;
        }
        if self.has_draft(cx) {
            self.problem = Some(tr("请先处理输入框里的草稿和附件").to_owned());
            self.focus_editor(w, cx);
            cx.notify();
            return;
        }
        let Some(typed) = self.entries.iter().find_map(|entry| match entry {
            Entry::Question(prompt) if prompt.id == id => Some(
                prompt
                    .original
                    .clone()
                    .unwrap_or_else(|| InputContent::new(prompt.shown.clone())),
            ),
            _ => None,
        }) else {
            return;
        };
        self.problem = None;
        self.restore_input(typed, w, cx);
        self.end_edit(w, cx);
    }

    pub(super) fn can_revise(&self, cx: &App) -> bool {
        matches!(self.phase, Phase::Idle)
            && self.thread.editing != Some(Edit::Title)
            && !self.has_draft(cx)
    }

    /// Capture only the visible message when the menu opens, even during streaming.
    pub(super) fn message_menu(
        owner: &WeakEntity<Self>,
        message: u64,
        mut menu: PopupMenu,
        cx: &App,
    ) -> PopupMenu {
        let Some(owner) = owner.upgrade() else {
            return menu;
        };
        let agent = owner.read(cx);
        let entry = agent.entries.iter().find(|entry| match entry {
            Entry::Question(prompt) => prompt.id == message,
            Entry::Text { id, .. } => *id == message,
            _ => false,
        });
        let (label, text) = match entry {
            Some(Entry::Question(prompt)) => {
                let id = prompt.id;
                menu = menu.item(
                    item(&owner, tr("编辑为追问"), I::Pencil, move |s, w, cx| {
                        s.revise(id, w, cx)
                    })
                    .disabled(!agent.can_revise(cx)),
                );
                (tr("复制这条问题"), prompt.shown.to_string())
            }
            Some(Entry::Text { text, .. }) => (tr("复制这条回复"), text.clone()),
            _ => return menu,
        };
        menu.item(
            PopupMenuItem::new(label)
                .icon(glyph(I::Copy, 15.))
                .on_click(move |_, _, cx| cx.write_to_clipboard(text.clone().into())),
        )
        .item(item(
            &owner,
            tr("复制对话为 Markdown"),
            I::FileText,
            |s, _, cx| s.copy_thread(cx),
        ))
        .separator()
        .item(item(
            &owner,
            tr("跳到对话开头"),
            I::ArrowUp,
            |s, _, cx| {
                s.scroller.update(cx, |list, cx| list.scroll_to_item(0, cx));
            },
        ))
        .item(item(
            &owner,
            tr("跳到最近的提问"),
            I::MessageSquare,
            |s, _, cx| {
                if let Some(last) = s
                    .entries
                    .iter()
                    .rposition(|e| matches!(e, Entry::Question(_)))
                {
                    s.scroller
                        .update(cx, |list, cx| list.scroll_to_item(last, cx));
                }
            },
        ))
        .item(item(
            &owner,
            tr("回到最新内容"),
            I::ArrowDown,
            |s, _, cx| {
                s.scroller.update(cx, |list, cx| list.scroll_to_end(cx));
            },
        ))
    }

    /// Copy visible messages and tool titles only. Hidden result rows and attachments stay local.
    pub(super) fn copy_thread(&self, cx: &mut Context<Self>) {
        let mut markdown = format!("# {}\n", self.thread_name());
        for entry in &self.entries {
            let role = match entry {
                Entry::Question(_) => tr("你"),
                Entry::Text { .. } => "Agent",
                Entry::Step { .. } => tr("工具"),
                Entry::Notice { .. } => "Tabula",
            };
            let text = entry.visible_text();
            markdown.push_str(&format!("\n## {role}\n\n{text}\n"));
        }
        cx.write_to_clipboard(markdown.into());
    }

    pub(super) fn expand_label(&self) -> &'static str {
        if self.thread.expanded {
            tr("收起输入区")
        } else {
            tr("展开输入区")
        }
    }

    pub(super) fn expand_editor(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.entries.is_empty() {
            self.thread.editing = None;
            self.thread.matches.clear();
            self.thread.expanded = !self.thread.expanded;
            self.focus_editor(w, cx);
            cx.notify();
        }
    }

    fn escape(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.picker.is_open() {
            self.close_menu(w, cx);
        } else if self.thread.editing.is_some() {
            self.end_edit(w, cx);
        } else if self.thread.expanded {
            self.expand_editor(w, cx);
        } else {
            self.stop(w, cx);
        }
    }

    pub(super) fn with_thread_keys(&self, body: Div, cx: &Context<Self>) -> Div {
        body.key_context(CONTEXT)
            .on_action(cx.listener(|s, _: &StopQuery, w, cx| s.escape(w, cx)))
            .on_action(cx.listener(|s, _: &ExecuteQuery, w, cx| s.submit(w, cx)))
            .on_action(cx.listener(|_, _: &CloseQueryTab, _, cx| cx.emit(Ask::Close)))
            .on_action(cx.listener(|s, _: &NewQuery, _, cx| cx.emit(Ask::New(s.external()))))
            .on_action(cx.listener(|s, _: &CommitGridChanges, w, cx| {
                if !s.entries.is_empty() && matches!(s.phase, Phase::Idle) {
                    s.keep(w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &EditWithAi, w, cx| s.toggle_menu(Menu::Modes, w, cx)))
            .on_action(cx.listener(|s, _: &AddSqlToAgent, w, cx| s.quote_editor(w, cx)))
            .on_action(cx.listener(|s, _: &AgentHistory, w, cx| {
                if s.input.focus_handle(cx).is_focused(w) {
                    s.toggle_menu(Menu::Threads, w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &AgentNewMenu, w, cx| s.toggle_menu(Menu::New, w, cx)))
            .on_action(cx.listener(|s, _: &AgentOptions, w, cx| s.toggle_menu(Menu::More, w, cx)))
            .on_action(cx.listener(|s, _: &AgentModels, w, cx| s.toggle_menu(Menu::Models, w, cx)))
            .on_action(
                cx.listener(|s, _: &AgentPermissions, w, cx| s.toggle_menu(Menu::Modes, w, cx)),
            )
            .on_action(cx.listener(|s, _: &AgentEffort, w, cx| {
                if s.vendor.effort().is_some() {
                    s.toggle_menu(Menu::Effort, w, cx);
                } else if s.external().is_some() {
                    s.toggle_menu(Menu::Models, w, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|s, _: &AgentCycleEffort, w, cx| {
                if s.input.focus_handle(cx).is_focused(w) && !s.input.read(cx).is_composing() {
                    s.cycle_effort(cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|s, _: &AgentEditQueued, w, cx| s.edit_next_pending(w, cx)))
            .on_action(
                cx.listener(|s, _: &AgentContext, w, cx| s.toggle_menu(Menu::Context, w, cx)),
            )
            .on_action(cx.listener(|_, _: &AgentSettings, _, cx| {
                cx.emit(Ask::OpenSettings(Section::General))
            }))
            .on_action(
                cx.listener(|_, _: &AgentTools, _, cx| cx.emit(Ask::OpenSettings(Section::Tools))),
            )
            .on_action(
                cx.listener(|_, _: &AgentSkills, _, cx| {
                    cx.emit(Ask::OpenSettings(Section::Skills))
                }),
            )
            .on_action(cx.listener(|s, _: &AgentFind, w, cx| s.find_in_thread(w, cx)))
            .on_action(cx.listener(|s, _: &AgentNextMatch, _, cx| s.find_next(true, cx)))
            .on_action(cx.listener(|s, _: &AgentPreviousMatch, _, cx| s.find_next(false, cx)))
            .on_action(cx.listener(|s, _: &AgentExpand, w, cx| s.expand_editor(w, cx)))
            .on_action(cx.listener(|s, _: &AgentFavorites, _, cx| s.cycle_favorite(cx)))
    }
}
