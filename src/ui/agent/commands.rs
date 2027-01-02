//! Local slash commands. Accepting a command never sends a message or runs SQL.
use std::ops::Range;

use gpui_kit::component::input::{Enter, Escape, IndentInline, MoveDown, MoveUp};

use super::{picker::Menu, *};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Command {
    New,
    History,
    Model,
    Mode,
    Profile,
    Thread,
    Explain,
    Optimize,
    Schema,
    Table,
    Sql,
    File,
    Skills,
    Instructions,
    Settings,
    Rename,
    Find,
    Fork,
    Compact,
    Transcript,
}

impl Command {
    const ALL: [Self; 20] = [
        Self::New,
        Self::History,
        Self::Model,
        Self::Mode,
        Self::Profile,
        Self::Thread,
        Self::Explain,
        Self::Optimize,
        Self::Schema,
        Self::Table,
        Self::Sql,
        Self::File,
        Self::Skills,
        Self::Instructions,
        Self::Settings,
        Self::Rename,
        Self::Find,
        Self::Fork,
        Self::Compact,
        Self::Transcript,
    ];

    pub(super) fn label(self) -> (&'static str, &'static str) {
        match self {
            Self::New => ("new", tr("新建 Agent 对话")),
            Self::History => ("history", tr("切换对话")),
            Self::Mode => ("mode", tr("选择权限模式")),
            Self::Profile => (
                "profile",
                by_locale("选择 Agent 方案", "Select Agent profile"),
            ),
            Self::Thread => ("thread", by_locale("引用对话摘录", "Quote a thread")),
            Self::Model => ("model", tr("选择模型")),
            Self::Explain => ("explain", tr("解释并分析当前 SQL")),
            Self::Optimize => ("optimize", tr("优化当前 SQL 与索引建议")),
            Self::Schema => ("schema", tr("梳理数据库表结构与关联")),
            Self::Table => ("table", tr("引用数据库表或对象")),
            Self::Sql => ("sql", tr("编辑器中的 SQL")),
            Self::File => ("file", tr("附加文件或图片…")),
            Self::Skills => ("skills", tr("Agent 技能")),
            Self::Instructions => ("instructions", tr("常驻指令")),
            Self::Settings => ("settings", tr("Agent 设置")),
            Self::Rename => ("rename", tr("重命名对话")),
            Self::Fork => ("fork", by_locale("创建对话分支", "Fork thread")),
            Self::Transcript => (
                "markdown",
                by_locale("以 Markdown 打开对话", "Open thread as Markdown"),
            ),
            Self::Compact => ("compact", tr("压缩当前对话")),
            Self::Find => ("find", tr("在对话中查找")),
        }
    }
}

#[derive(Default)]
pub(super) struct Slash {
    range: Range<usize>,
    commands: Vec<Command>,
    cursor: usize,
    dismissed: Option<usize>,
    scroll: ScrollHandle,
}

impl Slash {
    pub(super) fn is_open(&self) -> bool {
        !self.commands.is_empty()
    }
}

fn prefix(value: &str, cursor: usize) -> Option<(Range<usize>, &str)> {
    let before = value.get(..cursor)?;
    let line = before.rsplit('\n').next()?.trim_start();
    let command = line.strip_prefix('/')?;
    if command.len() > 32 || !command.chars().all(|ch| ch.is_ascii_alphabetic()) {
        return None;
    }
    if value
        .get(cursor..)?
        .starts_with(|ch: char| !ch.is_whitespace())
    {
        return None;
    }
    Some((cursor - line.len()..cursor, command))
}

impl Agent {
    pub(super) fn insert_text(
        &mut self,
        text: &'static str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if text == "@" {
            self.add_context(w, cx);
            return;
        }
        let input = self.input.read(cx);
        let value = input.value();
        let selection = input.selected_range();
        let before = value.get(..selection.start).unwrap_or_default();
        let line = before.rsplit('\n').next().unwrap_or_default();
        if selection.is_empty() && text == "/" && line.trim_start() == "/" {
            self.slash.dismissed = None;
            self.look_for_command(cx);
            return;
        }
        let separator = if line.trim().is_empty() { "" } else { "\n" };
        self.input.update(cx, |input, cx| {
            input.insert(format!("{separator}{text}"), w, cx);
            input.focus(w, cx);
        });
    }

    pub(super) fn look_for_command(&mut self, cx: &mut Context<Self>) {
        let input = self.input.read(cx);
        let text = input.value();
        let Some((range, needle)) = prefix(&text, input.cursor()) else {
            if self.slash.is_open() {
                self.slash.commands.clear();
                cx.notify();
            }
            self.slash.dismissed = None;
            return;
        };
        if self.slash.dismissed == Some(range.start) {
            return;
        }
        let commands = Command::ALL
            .into_iter()
            .filter(|cmd| cmd.label().0.starts_with(&needle.to_ascii_lowercase()))
            .filter(|cmd| match cmd {
                Command::Find | Command::Transcript => !self.entries.is_empty(),
                Command::Schema | Command::Table => self.offers_schema(),
                Command::Instructions => self.external().is_none(),
                Command::Profile => self.external().is_none() && matches!(self.phase, Phase::Idle),
                Command::Fork => self.can_branch(),
                Command::Compact => self.can_compact(),
                _ => true,
            })
            .collect::<Vec<_>>();
        if self.slash.range != range || self.slash.commands != commands {
            self.slash.range = range;
            self.slash.commands = commands;
            self.slash.cursor = 0;
            self.slash.scroll.scroll_to_item(0);
            cx.notify();
        }
    }

    fn apply_command(&mut self, command: Command, w: &mut Window, cx: &mut Context<Self>) {
        let range = self.slash.range.clone();
        self.slash.commands.clear();
        self.input.update(cx, |input, cx| {
            input.set_selected_range(range, cx);
            input.replace("", w, cx);
            input.focus(w, cx);
        });
        self.perform_command(command, w, cx);
    }

    pub(super) fn perform_command(
        &mut self,
        command: Command,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match command {
            Command::New => self.toggle_menu(Menu::New, w, cx),
            Command::History => self.toggle_menu(Menu::Threads, w, cx),
            Command::Mode => self.toggle_menu(Menu::Modes, w, cx),
            Command::Thread => self.insert_text("@thread:", w, cx),
            Command::Profile => {
                if self.external().is_none() && matches!(self.phase, Phase::Idle) {
                    if self.profile.is_none() && self.models.agent_profiles.entries().is_empty() {
                        cx.emit(Ask::OpenSettings(Section::Profiles));
                    } else {
                        self.toggle_menu(Menu::Profiles, w, cx);
                    }
                }
            }
            Command::Model => self.toggle_menu(Menu::Models, w, cx),
            Command::Explain => {
                self.input.update(cx, |input, cx| {
                    input.insert(
                        tr("请解释下面 SQL 的执行逻辑，并指出潜在的性能问题和优化建议。"),
                        w,
                        cx,
                    );
                    input.focus(w, cx);
                });
                if self.has_editor_sql(cx) {
                    self.quote_editor(w, cx);
                }
            }
            Command::Optimize => {
                self.input.update(cx, |input, cx| {
                    input.insert(tr("请优化下面 SQL 的写法，并给出合适的索引建议。"), w, cx);
                    input.focus(w, cx);
                });
                if self.has_editor_sql(cx) {
                    self.quote_editor(w, cx);
                }
            }
            Command::Schema => {
                self.input.update(cx, |input, cx| {
                    input.insert(
                        tr("请梳理当前数据库的核心表、字段和关联关系，列出关键结论。"),
                        w,
                        cx,
                    );
                    input.focus(w, cx);
                });
            }
            Command::Table => self.insert_text("@object:", w, cx),
            Command::File => self.choose_files(cx),
            Command::Sql => self.quote_editor(w, cx),
            Command::Skills => cx.emit(Ask::OpenSettings(Section::Skills)),
            Command::Instructions => cx.emit(Ask::OpenSettings(Section::Instructions)),
            Command::Settings => cx.emit(Ask::OpenSettings(Section::General)),
            Command::Rename => self.rename(w, cx),
            Command::Fork => cx.emit(Ask::Branch(Branch::Latest)),
            Command::Compact => self.compact_thread(w, cx),
            Command::Transcript => cx.emit(Ask::OpenTranscript),
            Command::Find => self.find_in_thread(w, cx),
        }
        cx.notify();
    }

    pub(super) fn dismiss_completions(&mut self, cx: &mut Context<Self>) {
        if self.slash.is_open() {
            self.slash.dismissed = Some(self.slash.range.start);
            self.slash.commands.clear();
        }
        self.dismiss_mentions();
        cx.notify();
    }

    fn cancel_completions(&mut self, cx: &mut Context<Self>) {
        self.dismiss_completions(cx);
        cx.stop_propagation();
    }

    fn move_completion(&mut self, forward: bool, cx: &mut Context<Self>) {
        let n = self.slash.commands.len();
        if n > 0 {
            self.slash.cursor = (self.slash.cursor + if forward { 1 } else { n - 1 }) % n;
            self.slash.scroll.scroll_to_item(self.slash.cursor);
            cx.stop_propagation();
            cx.notify();
        } else {
            self.move_choice(forward, cx);
        }
    }

    fn accept_completion(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(command) = self.slash.commands.get(self.slash.cursor).copied() {
            cx.stop_propagation();
            self.apply_command(command, w, cx);
        } else {
            self.accept_choice(w, cx);
        }
    }

    pub(super) fn with_completion_keys(&self, field: Div, cx: &Context<Self>) -> Div {
        if self.input.read(cx).is_composing() || (!self.slash.is_open() && !self.mentions.is_open())
        {
            return field;
        }
        field
            .capture_action(cx.listener(|s, _: &MoveDown, _, cx| s.move_completion(true, cx)))
            .capture_action(cx.listener(|s, _: &MoveUp, _, cx| s.move_completion(false, cx)))
            .capture_action(cx.listener(|s, key: &Enter, w, cx| {
                if !key.shift && !s.input.read(cx).is_composing() {
                    s.accept_completion(w, cx);
                }
            }))
            .capture_action(cx.listener(|s, _: &IndentInline, w, cx| s.accept_completion(w, cx)))
            .capture_action(cx.listener(|s, _: &Escape, _, cx| s.cancel_completions(cx)))
            .capture_action(cx.listener(|s, _: &StopQuery, _, cx| s.cancel_completions(cx)))
    }

    pub(super) fn command_list(&self, cx: &Context<Self>) -> Option<Stateful<Div>> {
        if !self.slash.is_open() {
            return None;
        }
        let options = self
            .slash
            .commands
            .iter()
            .copied()
            .enumerate()
            .map(|(i, cmd)| {
                let (name, text) = cmd.label();
                let active = self.slash.cursor == i;
                choice_chip(SharedString::from(format!("agent-slash-{name}")), active)
                    .role(Role::ListBoxOption)
                    .test_support()
                    .aria_label(format!("/{name}  {text}"))
                    .aria_selected(active)
                    .child(
                        div()
                            .font_family(mono_font())
                            .min_w(rems(7.))
                            .child(format!("/{name}")),
                    )
                    .child(div().text_xs().text_color(muted()).child(text))
                    .on_click(cx.listener(move |s, _, w, cx| s.apply_command(cmd, w, cx)))
            });
        Some(
            column()
                .id("agent-commands")
                .role(Role::ListBox)
                .aria_label(tr("斜杠命令"))
                .max_h(rems(13.))
                .overflow_y_scroll()
                .track_scroll(&self.slash.scroll)
                .children(options),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::prefix;

    #[test]
    fn test_should_only_complete_commands_at_the_start_of_a_line() {
        let text = "问题\n  /mod";
        assert_eq!(
            prefix(text, text.len()),
            Some((text.len() - 4..text.len(), "mod"))
        );
        for text in ["select 2/3", "https://", "/tmp/sql", "/a b", "/*", "//"] {
            assert_eq!(prefix(text, text.len()), None);
        }
        assert_eq!(prefix("你", 1), None);
        assert_eq!(prefix("/models", 3), None);
    }
}
