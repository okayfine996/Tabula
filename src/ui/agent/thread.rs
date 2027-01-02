//! Thread-level actions, title editing and local transcript search.
use gpui_kit::component::input::Escape;
use regex::Regex;

use super::{
    super::editor_commands::{FindOptions, MAX_FIND_BYTES},
    picker::Menu,
    queue::Command as QueueCommand,
    *,
};

const CONTEXT: &str = "TabulaAgent";

gpui_kit::actions!([
    AgentHistory,
    AgentReverseHistory,
    AgentSidebar,
    AgentNewMenu,
    AgentOptions,
    AgentSettings,
    AgentSkills,
    AgentTools,
    AgentModels,
    AgentEffort,
    AgentCycleEffort,
    AgentEditQueued,
    AgentSendNow,
    AgentSendQueued,
    AgentSteerQueued,
    AgentRemoveQueued,
    AgentClearQueue,
    AgentPermissions,
    AgentFind,
    AgentWholeWord,
    AgentRegex,
    AgentFirst,
    AgentLatest,
    AgentPreviousMessage,
    AgentNextMessage,
    AgentPageUp,
    AgentPageDown,
    AgentLineUp,
    AgentLineDown,
    AgentNextMatch,
    AgentPreviousMatch,
    AgentExpand,
    AgentFavorites,
    AgentContext,
    AgentPastePlain,
]);

pub(crate) fn bind_agent_keys(cx: &mut App) {
    activity::init(cx);
    let scope = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("ctrl-tab", AgentHistory, scope),
        KeyBinding::new("ctrl-shift-tab", AgentReverseHistory, scope),
        KeyBinding::new("cmd-alt-j", AgentSidebar, scope),
        KeyBinding::new("ctrl-alt-j", AgentSidebar, scope),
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
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-shift-enter"
            } else {
                "ctrl-shift-enter"
            },
            AgentSendNow,
            scope,
        ),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-shift-alt-enter"
            } else {
                "ctrl-shift-alt-enter"
            },
            AgentSendQueued,
            scope,
        ),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-shift-backspace"
            } else {
                "ctrl-shift-backspace"
            },
            AgentRemoveQueued,
            scope,
        ),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-alt-backspace"
            } else {
                "ctrl-alt-backspace"
            },
            AgentClearQueue,
            scope,
        ),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-ctrl-s", AgentSteerQueued, scope),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-alt-s", AgentSteerQueued, scope),
        KeyBinding::new("cmd-alt-a", AgentPermissions, scope),
        KeyBinding::new("ctrl-alt-a", AgentPermissions, scope),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-alt-w"
            } else {
                "ctrl-alt-w"
            },
            AgentWholeWord,
            scope,
        ),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-alt-x"
            } else {
                "ctrl-alt-x"
            },
            AgentRegex,
            scope,
        ),
        KeyBinding::new("ctrl-home", AgentFirst, scope),
        KeyBinding::new("ctrl-end", AgentLatest, scope),
        KeyBinding::new("shift-pageup", AgentPreviousMessage, scope),
        KeyBinding::new("shift-pagedown", AgentNextMessage, scope),
        KeyBinding::new("ctrl-alt-pageup", AgentPreviousMessage, scope),
        KeyBinding::new("ctrl-alt-pagedown", AgentNextMessage, scope),
        KeyBinding::new("ctrl-pageup", AgentPageUp, scope),
        KeyBinding::new("ctrl-pagedown", AgentPageDown, scope),
        KeyBinding::new("ctrl-alt-up", AgentLineUp, scope),
        KeyBinding::new("ctrl-alt-down", AgentLineDown, scope),
        KeyBinding::new("cmd-f", AgentFind, scope),
        KeyBinding::new("ctrl-f", AgentFind, scope),
        KeyBinding::new("cmd-g", AgentNextMatch, scope),
        KeyBinding::new("ctrl-g", AgentNextMatch, scope),
        KeyBinding::new("cmd-shift-g", AgentPreviousMatch, scope),
        KeyBinding::new("ctrl-shift-g", AgentPreviousMatch, scope),
        KeyBinding::new("shift-alt-escape", AgentExpand, scope),
        KeyBinding::new("alt-tab", AgentFavorites, scope),
        KeyBinding::new("ctrl-;", AgentContext, scope),
        KeyBinding::new("cmd-shift-v", AgentPastePlain, scope),
        KeyBinding::new("ctrl-shift-v", AgentPastePlain, scope),
    ]);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edit {
    Title,
    Search,
}

#[derive(Clone, Copy)]
enum SearchOption {
    Case,
    Word,
    Regex,
}

#[derive(Clone, Copy)]
enum Jump {
    First,
    Latest,
    Previous,
    Next,
    Page(f32),
    Line(f32),
}

pub(super) struct Controls {
    pub(super) title: Option<SharedString>,
    pub(super) expanded: bool,
    pub(super) welcome_closed: bool,
    pub(super) unread: bool,
    field: Entity<InputState>,
    editing: Option<Edit>,
    options: FindOptions,
    pattern: Option<Regex>,
    invalid: Option<&'static str>,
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
            unread: false,
            field,
            editing: None,
            options: FindOptions::default(),
            pattern: None,
            invalid: None,
            matches: Vec::new(),
            cursor: 0,
        }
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
        if matches!(self.phase, Phase::Title(_) | Phase::Saving) {
            return;
        }
        self.title_job = None;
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

    fn toggle_option(&mut self, option: SearchOption, w: &mut Window, cx: &mut Context<Self>) {
        if self.thread.editing != Some(Edit::Search) {
            cx.propagate();
            return;
        }
        let options = &mut self.thread.options;
        let on = match option {
            SearchOption::Case => &mut options.case_sensitive,
            SearchOption::Word => &mut options.whole_word,
            SearchOption::Regex => &mut options.regex,
        };
        *on = !*on;
        self.search(cx);
        self.thread.field.update(cx, |field, cx| field.focus(w, cx));
    }

    pub(super) fn search(&mut self, cx: &mut Context<Self>) {
        if self.thread.editing != Some(Edit::Search) {
            return;
        }
        let needle = self.thread.field.read(cx).value();
        let thread = &mut self.thread;
        thread.cursor = 0;
        thread.matches.clear();
        thread.pattern = None;
        thread.invalid = None;
        if !needle.is_empty() {
            match thread.options.pattern(&needle) {
                Ok(pattern) => {
                    thread
                        .matches
                        .extend(self.entries.iter().enumerate().filter_map(|(i, entry)| {
                            pattern.is_match(entry.visible_text()).then_some(i)
                        }));
                    thread.pattern = Some(pattern);
                }
                Err(_) => {
                    thread.invalid = Some(if needle.len() > MAX_FIND_BYTES {
                        by_locale("查找内容过长", "Search text too long")
                    } else {
                        by_locale("正则表达式无效", "Invalid regular expression")
                    });
                }
            }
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
        // Word boundaries and end anchors can cease to match when a chunk is appended.
        if position.is_ok()
            && matches!(entry, Entry::Text { .. })
            && !self.thread.options.regex
            && !self.thread.options.whole_word
        {
            return;
        }
        let Some(pattern) = &self.thread.pattern else {
            return;
        };
        let current = self.matched();
        let matches = &mut self.thread.matches;
        match (position, pattern.is_match(entry.visible_text())) {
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

    fn search_options(&self, cx: &Context<Self>) -> Div {
        let options = self.thread.options;
        let toggle = |id: &'static str, icon, text, enabled, option| {
            switched(icon_btn(id, icon, text).size(rems(1.5)), enabled)
                .on_click(cx.listener(move |s, _, w, cx| s.toggle_option(option, w, cx)))
        };
        row()
            .child(toggle(
                "agent-match-case",
                I::CaseSensitive,
                tr("区分大小写"),
                options.case_sensitive,
                SearchOption::Case,
            ))
            .child(toggle(
                "agent-match-word",
                I::WholeWord,
                tr("全词匹配"),
                options.whole_word,
                SearchOption::Word,
            ))
            .child(toggle(
                "agent-match-regex",
                I::Regex,
                tr("正则表达式"),
                options.regex,
                SearchOption::Regex,
            ))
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
        let invalid = self.thread.invalid.filter(|_| search);
        let bar = row()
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
                r.child(self.search_options(cx))
                    .child(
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
                            .size(rems(1.5))
                            .disabled(n == 0)
                            .on_click(cx.listener(|s, _, _, cx| s.find_next(false, cx))),
                    )
                    .child(
                        icon_btn("agent-next", I::ChevronDown, tr("下一个匹配"))
                            .size(rems(1.5))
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
            );
        Some(column().child(bar).when_some(invalid, |c, message| {
            c.child(
                div()
                    .id("agent-match-error")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(message)
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(danger())
                    .child(message),
            )
        }))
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

    pub(super) fn editing_title(&self) -> bool {
        self.thread.editing == Some(Edit::Title)
    }

    pub(super) fn can_revise(&self, cx: &App) -> bool {
        matches!(self.phase, Phase::Idle)
            && self.thread.editing != Some(Edit::Title)
            && !self.has_draft(cx)
    }

    fn quote_message(&mut self, text: &str, w: &mut Window, cx: &mut Context<Self>) {
        if self.editing_title() {
            return;
        }
        match ai_input::quote([text]) {
            Ok(quote) => {
                self.problem = None;
                self.input.update(cx, |input, cx| {
                    let draft = input.value();
                    let end = draft.len();
                    let newline = if draft.is_empty() || draft.ends_with('\n') {
                        ""
                    } else {
                        "\n"
                    };
                    input.set_selected_range(end..end, cx);
                    input.insert(format!("{newline}{quote}"), w, cx);
                });
            }
            Err(error) => self.problem = Some(error_text(&error)),
        }
        self.end_edit(w, cx);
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
        let entry = agent
            .entries
            .iter()
            .find(|entry| entry.message_id() == Some(message));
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
        let quoted = text.clone();
        let branch_label = if matches!(entry, Some(Entry::Question(_))) {
            by_locale("在分支中编辑问题", "Edit question in a fork")
        } else {
            by_locale("从此处创建分支", "Fork from here")
        };
        menu.item(
            item(&owner, branch_label, I::GitBranch, move |_, _, cx| {
                cx.emit(Ask::Branch(Branch::Message(message)))
            })
            .disabled(!agent.can_branch()),
        )
        .item(
            item(
                &owner,
                by_locale("引用到输入框", "Quote in prompt"),
                I::MessageSquare,
                move |s, w, cx| s.quote_message(&quoted, w, cx),
            )
            .disabled(agent.editing_title()),
        )
        .item(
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
        .item(item(
            &owner,
            by_locale("以 Markdown 打开对话", "Open thread as Markdown"),
            I::FileText,
            |_, _, cx| cx.emit(Ask::OpenTranscript),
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
        cx.write_to_clipboard(self.markdown().into());
    }

    pub(in crate::ui) fn markdown(&self) -> String {
        let mut markdown = format!("# {}\n", self.thread_name());
        for entry in &self.entries {
            let role = match entry {
                Entry::Question(_) => tr("你"),
                Entry::Text { .. } => "Agent",
                Entry::Step { .. } => tr("工具"),
                Entry::Notice { .. } => "Tabula",
                Entry::Summary { .. } => tr("对话摘要"),
                Entry::Thought(_) => continue,
            };
            let text = entry.visible_text();
            markdown.push_str(&format!("\n## {role}\n\n{text}\n"));
        }
        markdown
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

    fn jump(&self, jump: Jump, w: &Window, cx: &mut Context<Self>) {
        if self.thread.expanded || self.entries.is_empty() || self.picker.is_open() {
            cx.propagate();
            return;
        }
        self.scroller.update(cx, |list, cx| {
            let mut top = list.logical_scroll_top();
            let is_message = |index: &usize| {
                matches!(
                    self.entries.get(*index),
                    Some(Entry::Question(_) | Entry::Text { .. })
                )
            };
            let index = match jump {
                Jump::First => Some(0),
                Jump::Latest => None,
                Jump::Previous => (0..top.item_ix).rev().find(is_message).or(Some(0)),
                Jump::Next => (top.item_ix.saturating_add(1)..self.entries.len()).find(is_message),
                Jump::Page(_) | Jump::Line(_) => {
                    let delta = match jump {
                        Jump::Page(sign) => w.viewport_size().height * (0.5 * sign),
                        Jump::Line(sign) => w.rem_size() * (1.4 * sign),
                        _ => return,
                    };
                    if top.item_ix >= list.item_count() {
                        top.item_ix = list.item_count().saturating_sub(1);
                    }
                    top.offset_in_item += delta;
                    list.scroll_to_offset(top, cx);
                    return;
                }
            };
            match index {
                Some(i) => {
                    list.scroll_to_item(i, cx);
                }
                None => list.scroll_to_end(cx),
            }
        });
    }

    pub(super) fn with_thread_keys(&self, body: Div, cx: &Context<Self>) -> Div {
        body.key_context(CONTEXT)
            .on_action(cx.listener(|s, _: &StopQuery, w, cx| s.escape(w, cx)))
            .on_action(cx.listener(|s, _: &ExecuteQuery, w, cx| {
                if s.input.focus_handle(cx).is_focused(w) && !s.input.read(cx).is_composing() {
                    s.submit(true, w, cx);
                }
            }))
            // Workspace execution shortcuts are registered globally before contextual
            // bindings. Keep both shortcuts local even while a prompt or review is open.
            .on_action(cx.listener(|s, _: &ExecuteAllQuery, w, cx| {
                if s.input.focus_handle(cx).is_focused(w) && !s.input.read(cx).is_composing() {
                    s.send_immediately(w, cx);
                }
            }))
            .on_action(cx.listener(|_, _: &CloseQueryTab, _, cx| cx.emit(Ask::Close)))
            .on_action(cx.listener(|s, _: &NewQuery, _, cx| cx.emit(Ask::New(s.external()))))
            .on_action(cx.listener(|s, _: &CommitGridChanges, w, cx| {
                if !s.entries.is_empty() && matches!(s.phase, Phase::Idle) {
                    s.keep(w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &EditWithAi, w, cx| s.toggle_menu(Menu::Modes, w, cx)))
            .on_action(cx.listener(|s, _: &AddSqlToAgent, w, cx| s.quote_editor(w, cx)))
            .on_action(cx.listener(|s, _: &AgentHistory, w, cx| s.cycle_thread(true, w, cx)))
            .on_action(
                cx.listener(|s, _: &AgentReverseHistory, w, cx| s.cycle_thread(false, w, cx)),
            )
            .on_action(cx.listener(|s, _: &AgentSidebar, w, cx| s.toggle_sidebar(w, cx)))
            .on_action(cx.listener(|s, _: &FocusAgentThreads, w, cx| s.focus_sidebar(w, cx)))
            .on_action(cx.listener(|s, _: &AgentNewMenu, w, cx| s.toggle_menu(Menu::New, w, cx)))
            .on_action(cx.listener(|s, _: &AgentOptions, w, cx| s.toggle_menu(Menu::More, w, cx)))
            .on_action(cx.listener(|s, _: &AgentModels, w, cx| s.toggle_menu(Menu::Models, w, cx)))
            .on_action(
                cx.listener(|s, _: &AgentPermissions, w, cx| s.toggle_menu(Menu::Modes, w, cx)),
            )
            .on_action(cx.listener(|s, _: &AgentEffort, w, cx| {
                if s.effort_label().is_some() {
                    s.toggle_menu(Menu::Effort, w, cx);
                } else if s.external().is_some() {
                    s.toggle_menu(Menu::Models, w, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|s, _: &AgentCycleEffort, w, cx| {
                if s.input.focus_handle(cx).is_focused(w) && !s.input.read(cx).is_composing() {
                    if let Some(default) = s.configured_effort() {
                        let next = match s.native_effort.unwrap_or(default) {
                            Effort::Low => Effort::Medium,
                            Effort::Medium => Effort::High,
                            Effort::High => Effort::Low,
                        };
                        s.set_native_effort(Some(next), cx);
                    } else {
                        s.cycle_effort(cx);
                    }
                } else {
                    cx.propagate();
                }
            }))
            .on_action(
                cx.listener(|s, _: &AgentEditQueued, w, cx| s.queue_key(QueueCommand::Edit, w, cx)),
            )
            .on_action(
                cx.listener(|s, _: &AgentSendNow, w, cx| s.queue_key(QueueCommand::SendNow, w, cx)),
            )
            .on_action(cx.listener(|s, _: &AgentSendQueued, w, cx| {
                s.queue_key(QueueCommand::SendNext, w, cx)
            }))
            .on_action(
                cx.listener(|s, _: &AgentSteerQueued, w, cx| {
                    s.queue_key(QueueCommand::Steer, w, cx)
                }),
            )
            .on_action(cx.listener(|s, _: &AgentRemoveQueued, w, cx| {
                s.queue_key(QueueCommand::Remove, w, cx)
            }))
            .on_action(
                cx.listener(|s, _: &AgentClearQueue, w, cx| {
                    s.queue_key(QueueCommand::Clear, w, cx)
                }),
            )
            .on_action(
                cx.listener(|s, _: &AgentContext, w, cx| s.toggle_menu(Menu::Context, w, cx)),
            )
            .on_action(cx.listener(|s, _: &AgentPastePlain, w, cx| {
                // Another field of the page, such as the search, has a paste of its own.
                if s.input.focus_handle(cx).is_focused(w) {
                    s.paste_plain(w, cx);
                }
            }))
            .on_action(cx.listener(|s, _: &AgentSettings, w, cx| {
                if s.thread.editing == Some(Edit::Search) {
                    s.toggle_option(SearchOption::Case, w, cx);
                } else {
                    cx.emit(Ask::OpenSettings(Section::General));
                }
            }))
            .on_action(cx.listener(|s, _: &AgentWholeWord, w, cx| {
                s.toggle_option(SearchOption::Word, w, cx)
            }))
            .on_action(
                cx.listener(|s, _: &AgentRegex, w, cx| s.toggle_option(SearchOption::Regex, w, cx)),
            )
            .on_action(cx.listener(|s, _: &AgentFirst, w, cx| s.jump(Jump::First, w, cx)))
            .on_action(cx.listener(|s, _: &AgentLatest, w, cx| s.jump(Jump::Latest, w, cx)))
            .on_action(
                cx.listener(|s, _: &AgentPreviousMessage, w, cx| s.jump(Jump::Previous, w, cx)),
            )
            .on_action(cx.listener(|s, _: &AgentNextMessage, w, cx| s.jump(Jump::Next, w, cx)))
            .on_action(cx.listener(|s, _: &AgentPageUp, w, cx| s.jump(Jump::Page(-1.), w, cx)))
            .on_action(cx.listener(|s, _: &AgentPageDown, w, cx| s.jump(Jump::Page(1.), w, cx)))
            .on_action(cx.listener(|s, _: &AgentLineUp, w, cx| s.jump(Jump::Line(-1.), w, cx)))
            .on_action(cx.listener(|s, _: &AgentLineDown, w, cx| s.jump(Jump::Line(1.), w, cx)))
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
