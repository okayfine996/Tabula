use super::*;
use crate::{
    engine::DataModel,
    i18n::{by_locale, reads_as_failure, tr},
};

type MakeAction = fn() -> Box<dyn Action>;

#[derive(Clone, Copy)]
pub(super) struct ClosingOverlay {
    width: Pixels,
    height: Pixels,
    is_palette: bool,
}

#[derive(Clone)]
enum Command {
    Connect(usize),
    Table(String),
    ObjectLink(crate::studio::collections::ObjectLink),
    OpenSql(String),
    OpenScript,
    SaveScript,
    ReopenQuery,
    Query,
    Agent,
    Connection,
    Refresh,
    SearchObjects,
    NewTable,
    Export,
    Panel(DockPlacement),
    Focus,
    Theme,
    SystemTheme,
    Preferences,
    Help(MakeAction),
    Tool(studio::Page),
    ReadOnly,
    Safe,
    Demo,
}
struct Choice {
    icon: I,
    name: String,
    detail: String,
    command: Command,
}

/// The height of the command palette with a full list.
const PALETTE_HEIGHT: f32 = 406.;

/// How well a command answers what was typed, from the best to the weakest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Relevance {
    Exact,
    WordStart,
    InName,
    /// The words are in the name, the keywords or the detail.
    Words,
    /// The letters are in the name in this order, and the first one starts a word.
    Letters,
}

impl Relevance {
    fn of(query: &str, name: &str, others: &[&str]) -> Option<Self> {
        let query = query.to_lowercase();
        let name = name.to_lowercase();
        if name == query {
            return Some(Self::Exact);
        }
        if query.is_empty() || word_starts(&name).any(|word| word.starts_with(&query)) {
            return Some(Self::WordStart);
        }
        if name.contains(&query) {
            return Some(Self::InName);
        }
        let others = others
            .iter()
            .map(|text| text.to_lowercase())
            .collect::<Vec<_>>();
        if query
            .split_whitespace()
            .all(|word| name.contains(word) || others.iter().any(|text| text.contains(word)))
        {
            return Some(Self::Words);
        }
        let first = query.chars().next()?;
        word_starts(&name)
            .any(|word| word.starts_with(first) && fuzzy_match(&query, word))
            .then_some(Self::Letters)
    }
}

/// The rest of the text from the start of each word. Chinese has no spaces, so there every
/// character starts a word.
fn word_starts(text: &str) -> impl Iterator<Item = &str> {
    let mut after_letter = false;
    text.char_indices().filter_map(move |(index, character)| {
        let starts = character.is_alphanumeric() && (!after_letter || !character.is_ascii());
        after_letter = character.is_ascii_alphanumeric();
        starts.then(|| &text[index..])
    })
}

/// The names in the order to offer them. What was typed is the greater part of a shorter name, so
/// `ord` finds `orders` before `order_details`.
fn closest_names<'a>(names: &'a [String], query: &str) -> Vec<&'a String> {
    let mut names = names.iter().collect::<Vec<_>>();
    if !query.is_empty() {
        names.sort_by_key(|name| name.chars().count());
    }
    names
}

/// Puts the best answers first. Equal ones keep their order.
fn best_first(mut choices: Vec<(Relevance, Choice)>) -> Vec<Choice> {
    choices.sort_by_key(|(relevance, _)| *relevance);
    choices.into_iter().map(|(_, choice)| choice).collect()
}

impl Workspace {
    pub(super) fn has_overlay(&self) -> bool {
        self.close_warning.is_some()
            || self.studio.is_some()
            || self.param_prompt.is_some()
            || self.records.is_some()
            || self.cell_detail.is_some()
            || self.palette_open
            || self.connection_form_open
            || self.workspace_tools_open
            || self.status_detail.is_some()
            || self.login_request.is_some()
            || self.danger_pending
            || self.remove_connection_id.is_some()
            || self.ddl_draft_open
            || self.file_dialog.is_some()
            || self.import_proposal.is_some()
            || self.import_preview.is_some()
            || self.grid_sql_preview.is_some()
    }
    pub(super) fn dismiss_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(warning) = self.close_warning.take() {
            if let Some(focus) = warning.previous_focus {
                // Retain the exact insertion point on return. The ordinary
                // modal close path would otherwise focus the active tab.
                self.overlay_was_open = self.has_overlay();
                window.focus(&focus, cx);
            }
            cx.notify();
            return;
        }
        if let Some(detail) = &self.cell_detail {
            if detail.update(cx, |s, cx| s.may_close(cx)) {
                self.cell_detail = None;
            }
            cx.notify();
            return;
        }
        if let Some(records) = &self.records {
            if records.update(cx, |r, cx| r.may_close(cx)) {
                self.records = None;
            }
            cx.notify();
            return;
        }
        if self.param_prompt.take().is_some() {
            cx.notify();
            return;
        }
        if let Some(tool) = &self.studio {
            if tool.update(cx, |s, cx| s.dismiss_detail(window, cx)) {
                return;
            }
            if tool.read(cx).may_close() {
                self.studio = None;
                cx.notify();
            }
            return;
        }
        if self.login_request.take().is_some() {
            self.fields
                .connection_password
                .update(cx, |input, cx| input.set_value("", window, cx));
            *self.notice.lock() = tr("已取消连接").into();
            cx.notify();
            return;
        }
        if self.status_detail.take().is_some() {
            cx.notify();
            return;
        }
        if let Some(form) = &self.file_dialog {
            if !self.is_importing && !form.busy() {
                self.file_dialog = None;
                self.overlay_feedback = None;
                *self.notice.lock() = tr("已关闭文件选项").into();
                cx.notify();
            }
            return;
        }
        if self.grid_sql_preview.is_some() {
            if !self.is_importing {
                self.grid_conflict = None;
                self.grid_sql_preview = None;
            }
            cx.notify();
            return;
        }
        if self.danger_pending {
            self.danger_pending = false;
            self.pending_restore_path = None;
            if self
                .pending_sql
                .take()
                .is_some_and(|(_, intent)| intent.is_designer_action())
                && self.import_proposal.is_none()
            {
                self.ddl_draft_open = true;
            }
            *self.notice.lock() = tr("已取消操作").into();
        } else if self.remove_connection_id.take().is_none() {
            if self.connection_form_open {
                self.clear_connection_secrets(window, cx);
                self.form_revision += 1;
                self.form_test = None;
            }
            self.palette_open = false;
            self.workspace_tools_open = false;
            self.connection_form_open = false;
            self.shortcut_capture = None;
            self.editing_connection_id = None;
            self.overlay_feedback = None;
            self.ddl_draft_open = false;
            self.ddl_form.suggest = ddl::Suggest::Idle;
            if !self.is_importing && !self.session.is_running {
                self.import_preview = None;
                self.import_proposal = None;
            }
        }
        if let Some(handle) = &self.workspace_focus {
            window.focus(handle, cx);
        }
        cx.notify();
    }

    pub(super) fn open_palette(
        &mut self,
        connections: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_overlay() {
            return;
        }
        self.palette_open = true;
        self.palette_connections = connections;
        self.palette_scroll.set_offset(point(px(0.), px(0.)));
        // Switching starts at the connection in use, so that Enter alone changes nothing.
        self.palette_index = if connections {
            self.configs
                .iter()
                .position(|config| self.in_use(config))
                .unwrap_or_default()
        } else {
            0
        };
        self.palette_scroll.scroll_to_item(self.palette_index);
        {
            let input = &self.fields.palette;
            input.update(cx, |s, cx| {
                let hint = if connections {
                    tr("搜索连接")
                } else {
                    tr("搜索命令、连接、表或 SQL 片段")
                };
                s.set_placeholder(hint, w, cx);
                s.set_value("", w, cx);
                w.focus(s.presentation().focus_handle(), cx);
            });
        }
        cx.notify();
    }

    /// Whether `config` is the connection the workspace is on.
    fn in_use(&self, config: &ConnectionConfig) -> bool {
        self.session
            .active
            .as_ref()
            .is_some_and(|active| active.config.id == config.id)
    }

    fn choices(&self, cx: &App) -> Vec<Choice> {
        let q = self.fields.palette.read(cx).value().trim().to_owned();
        if let Some(link) = crate::studio::collections::ObjectLink::parse(&q) {
            let active = self
                .session
                .active
                .as_ref()
                .is_some_and(|a| link.matches(&a.config));
            let (label, detail) = if let Some(profile) = self.link_profile(&link) {
                (
                    if active {
                        tr("打开对象")
                    } else {
                        tr("连接并打开")
                    },
                    format!("{} · {}", profile.name, database_title(profile)),
                )
            } else {
                (
                    tr("找不到对应的数据库"),
                    tr("请核对已保存的连接及当前架构").into(),
                )
            };
            return vec![Choice {
                icon: I::Link2,
                name: format!("{label} · {}", link.name),
                detail,
                command: Command::ObjectLink(link),
            }];
        }
        let mut choices = Vec::new();
        let mut add = |icon: I, name: String, detail: String, command: Command, keywords: &str| {
            if let Some(relevance) = Relevance::of(&q, &name, &[keywords, &detail]) {
                let choice = Choice {
                    icon,
                    name,
                    detail,
                    command,
                };
                choices.push((relevance, choice));
            }
        };
        if !self.palette_connections {
            add(
                I::SquareTerminal,
                tr("新建 SQL 查询").into(),
                self.shortcut_hint("new_query", cx),
                Command::Query,
                "new query sql",
            );
        }
        let new_connection = (
            I::DatabasePlus,
            tr("新建连接"),
            self.shortcut_hint("new_connection", cx),
            "new add connection",
        );
        if !self.palette_connections {
            let (icon, name, hint, keywords) = new_connection.clone();
            add(icon, name.into(), hint, Command::Connection, keywords);
        }
        for (i, c) in self.configs.iter().enumerate() {
            add(
                I::Database,
                c.name.clone(),
                format!(
                    "{}{} · {}",
                    if self.palette_connections && self.in_use(c) {
                        tr("当前 · ")
                    } else {
                        ""
                    },
                    c.kind.info().name,
                    if c.is_demo {
                        tr("内存示例").into()
                    } else {
                        environment_label(&c.environment)
                    }
                ),
                if c.is_demo {
                    Command::Demo
                } else {
                    Command::Connect(i)
                },
                "connect database",
            );
        }
        if self.palette_connections {
            let (icon, name, hint, keywords) = new_connection;
            add(icon, name.into(), hint, Command::Connection, keywords);
            return best_first(choices);
        }
        if !self.closed_queries.is_empty() {
            add(
                I::FolderClock,
                tr("重新打开已关闭的查询").into(),
                self.shortcut_hint("reopen_query", cx),
                Command::ReopenQuery,
                "reopen closed query",
            );
        }
        add(
            I::FolderOpen,
            tr("打开 SQL 脚本…").into(),
            self.shortcut_hint("open_script", cx),
            Command::OpenScript,
            "open sql file",
        );
        if self
            .query_tabs
            .get(self.active_tab_index)
            .is_some_and(QueryTab::is_sql)
        {
            add(
                I::Save,
                tr("另存 SQL 脚本…").into(),
                self.shortcut_hint("commit_grid", cx),
                Command::SaveScript,
                "save sql file",
            );
        }
        if self.offers_agent() {
            add(
                I::Bot,
                tr("新建 Agent 对话").into(),
                self.shortcut_hint("new_agent", cx),
                Command::Agent,
                "new agent ai chat conversation",
            );
        }
        if let Some(a) = &self.session.active {
            for &page in studio::Page::ALL {
                if page.supported(&a.config.kind) {
                    let (title, icon, keywords) = page.info();
                    add(
                        icon,
                        title.into(),
                        tr("数据库工具").into(),
                        Command::Tool(page),
                        keywords,
                    );
                }
            }
            add(
                I::Search,
                tr("搜索数据库对象").into(),
                self.shortcut_hint("search_objects", cx),
                Command::SearchObjects,
                "search tables views",
            );
            add(
                I::RefreshCw,
                tr("刷新数据库对象").into(),
                self.shortcut_hint("refresh_objects", cx),
                Command::Refresh,
                "refresh",
            );
            add(
                I::Table2,
                tr("新建数据表").into(),
                String::new(),
                Command::NewTable,
                "create table",
            );
            if self
                .results
                .lock()
                .get(self.selected_result)
                .is_some_and(|r| !r.columns.is_empty())
            {
                add(
                    I::FileDown,
                    tr("导出当前结果为 CSV").into(),
                    String::new(),
                    Command::Export,
                    "export csv",
                );
            }
            add(
                I::LockKeyhole,
                if a.config.read_only {
                    tr("允许写入")
                } else {
                    tr("开启只读模式")
                }
                .into(),
                String::new(),
                Command::ReadOnly,
                "read only",
            );
            add(
                I::ShieldCheck,
                if a.config.safe_mode {
                    tr("关闭安全模式")
                } else {
                    tr("开启安全模式")
                }
                .into(),
                String::new(),
                Command::Safe,
                "safe mode",
            );
        }
        add(
            I::Maximize2,
            if self.focus_layout.is_some() {
                tr("退出专注模式")
            } else {
                tr("进入专注模式")
            }
            .into(),
            self.shortcut_hint("focus_mode", cx),
            Command::Focus,
            tr("focus mode 专注"),
        );
        for (icon, name, key, p) in [
            (I::PanelLeft, tr("切换侧栏"), "sidebar", DockPlacement::Left),
            (
                I::PanelRight,
                tr("切换单元格检查器"),
                "inspector",
                DockPlacement::Right,
            ),
            (
                I::PanelBottom,
                tr("切换查询日志"),
                "query log",
                DockPlacement::Bottom,
            ),
        ] {
            add(icon, name.into(), String::new(), Command::Panel(p), key);
        }
        add(
            I::SunMoon,
            tr("切换深浅主题").into(),
            String::new(),
            Command::Theme,
            "change theme dark light",
        );
        add(
            I::Monitor,
            tr("外观跟随系统").into(),
            String::new(),
            Command::SystemTheme,
            "follow system",
        );
        add(
            I::Settings2,
            tr("设置").into(),
            self.shortcut_hint("preferences", cx),
            Command::Preferences,
            "preferences settings",
        );
        let help: [(I, &str, MakeAction, &str); 5] = [
            (
                I::Info,
                tr("关于 Tabula"),
                || Box::new(ShowAbout),
                "about version license",
            ),
            (
                I::RefreshCw,
                tr("检查更新"),
                || Box::new(CheckForUpdates),
                "check update version",
            ),
            (
                I::BookOpen,
                tr("使用指南"),
                || Box::new(OpenGuide),
                "help guide manual documentation",
            ),
            (
                I::MessageCircleWarning,
                tr("反馈问题"),
                || Box::new(ReportIssue),
                "report issue bug feedback",
            ),
            (
                I::FolderOpen,
                tr("打开日志文件夹"),
                || Box::new(OpenLogs),
                "open log folder crash report",
            ),
        ];
        for (icon, name, action, keywords) in help {
            add(
                icon,
                name.into(),
                tr("帮助").into(),
                Command::Help(action),
                keywords,
            );
        }
        let views = self.session.object_views.lock();
        let objects = self.session.objects.lock();
        let model = self.data_model();
        for name in closest_names(&objects, &q) {
            add(
                if self.session.collections.saved.data.stars.contains(name) {
                    I::Star
                } else {
                    object_icon(model, views.contains(name))
                },
                name.to_owned(),
                if views.contains(name) {
                    tr("视图")
                } else {
                    match model {
                        Some(DataModel::Document) => by_locale("集合", "Collection"),
                        Some(DataModel::KeyValue) => by_locale("键", "Key"),
                        _ => tr("表"),
                    }
                }
                .into(),
                Command::Table(name.to_owned()),
                "table view",
            );
        }
        for snippet in &self.snippet_entries {
            add(
                I::Bookmark,
                snippet.name.clone(),
                tr("SQL 片段").into(),
                Command::OpenSql(snippet.sql.clone()),
                &snippet.sql,
            );
        }
        for entry in &self.favorite_entries {
            add(
                I::Star,
                one_line(&entry.sql),
                tr("已收藏").into(),
                Command::OpenSql(entry.sql.clone()),
                "favorite",
            );
        }
        best_first(choices)
    }
    fn execute_command(&mut self, command: &Command, w: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_overlay(w, cx);
        match command {
            Command::Connect(i) => {
                if self
                    .configs
                    .get(*i)
                    .is_some_and(|c| self.session.id() != Some(c.id.as_str()))
                {
                    self.connect(*i, cx)
                }
            }
            Command::Table(name) => self.open_sidebar_table(name, w, cx),
            Command::ObjectLink(link) => self.open_link(link, w, cx),
            Command::ReopenQuery => self.reopen_query(w, cx),
            Command::OpenScript => self.open_script(w, cx),
            Command::SaveScript => self.save_script_as(cx),
            Command::Query => self.new_query_tab(w, cx),
            Command::Agent => self.open_agent(None, w, cx),
            Command::Connection => self.new_connection(w, cx),
            Command::Demo => self.open_demo(w, cx),
            Command::Refresh => self.refresh_objects(cx),
            Command::SearchObjects => self.search_objects(w, cx),
            Command::Tool(page) => self.show_tool(*page, None, w, cx),
            Command::NewTable => self.open_ddl_designer(true, w, cx),
            Command::OpenSql(sql) => self.open_sql_copy(sql, w, cx),
            Command::Export => self.export_current("csv", cx),
            Command::Panel(p) => self.toggle_panel(*p, w, cx),
            Command::Focus => self.toggle_focus(w, cx),
            Command::Theme => self.toggle_theme(cx),
            Command::SystemTheme => self.use_system_theme(cx),
            Command::Preferences => self.preferences(0, w, cx),
            Command::Help(action) => w.dispatch_action(action(), cx),
            Command::ReadOnly => self.set_active_read_only(
                !self
                    .session
                    .active
                    .as_ref()
                    .is_some_and(|a| a.config.read_only),
                cx,
            ),
            Command::Safe => self.set_active_safe_mode(
                !self
                    .session
                    .active
                    .as_ref()
                    .is_some_and(|a| a.config.safe_mode),
                cx,
            ),
        }
    }

    fn palette(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let choices = self.choices(cx);
        let count = choices.len();
        let selected_index = self.palette_index.min(count.saturating_sub(1));
        let highlight_y = motion::spring_px(
            "palette-highlight-y",
            px(8.0 + selected_index as f32 * 38.0),
            window,
            cx,
        );
        let scroll_y = self.palette_scroll.offset().y;
        let list = column()
            .id("command-list")
            .relative()
            .max_h(px(312.))
            .p_2()
            .overflow_y_scroll()
            .track_scroll(&self.palette_scroll)
            .when(count == 0, |list| {
                list.child(div().p_4().text_color(muted()).child(tr("没有匹配项")))
            })
            .children(
                choices
                    .into_iter()
                    .enumerate()
                    .take(300)
                    .map(|(ix, choice)| {
                        let selected_row = ix == selected_index;
                        // A connection looks as it does in the sidebar.
                        let connection = match &choice.command {
                            Command::Connect(index) => self.configs.get(*index),
                            Command::Demo => self.configs.iter().find(|config| config.is_demo),
                            _ => None,
                        };
                        let icon = connection.map_or_else(
                            || glyph(choice.icon, 16.),
                            |config| engine_icon(&config.kind).size(px(16.)),
                        );
                        row()
                            .id(("command", ix))
                            .relative()
                            .flex_shrink_0()
                            .h(px(38.))
                            .gap_2()
                            .px_3()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .when(selected_row, |r| r.text_color(accent()))
                            .when(!selected_row, |r| r.hover(|s| s.bg(hover())))
                            .child(icon)
                            .child(div().truncate().flex_1().child(choice.name))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(muted())
                                    .child(choice.detail),
                            )
                            .when(selected_row, |r| r.child(glyph(I::CornerDownLeft, 14.)))
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.execute_command(&choice.command, w, cx)
                            }))
                    }),
            );
        let list_wrap = div()
            .relative()
            .max_h(px(312.))
            .overflow_hidden()
            .when(count > 0, |wrap| {
                wrap.child(
                    div()
                        .absolute()
                        .left(px(8.))
                        .right(px(8.))
                        .top(highlight_y + scroll_y)
                        .h(px(38.))
                        .rounded(px(6.))
                        .bg(selected()),
                )
            })
            .child(list)
            .child(scroll_fade_around(
                &self.palette_scroll,
                Some(self.palette_index),
                paper(),
            ));
        column()
            .w(px(540.))
            .child(
                row()
                    .p_3()
                    .gap_2()
                    .child(glyph(I::Search, 18.).text_color(muted()))
                    .child(
                        div().flex_1().child(
                            Input::new(&self.fields.palette)
                                .appearance(false)
                                .bordered(false)
                                .aria_label(tr("搜索命令")),
                        ),
                    )
                    .child(
                        chip("dismiss-palette")
                            .h(px(22.))
                            .bg(panel())
                            .text_size(px(11.))
                            .child("Esc")
                            .on_click(cx.listener(|s, _, w, cx| s.dismiss_overlay(w, cx))),
                    ),
            )
            .child(rule())
            .child(list_wrap)
            .child(
                row()
                    .px_4()
                    .h(px(36.))
                    .text_color(muted())
                    .text_size(px(12.))
                    .bg(panel())
                    .rounded_b(px(FRAME_RADIUS - 1.))
                    .gap_2()
                    .child(if self.palette_connections {
                        tr("切换连接")
                    } else {
                        tr("命令面板")
                    })
                    .child(div().flex_1())
                    .child(glyph(I::ArrowUpDown, 13.))
                    .child(tr("选择"))
                    .child(glyph(I::CornerDownLeft, 13.))
                    .child(tr("确认")),
            )
    }

    pub(super) fn overlay_key(
        &mut self,
        event: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.has_overlay() {
            return;
        }
        let key = event.keystroke.key.as_str();
        if key == "escape" {
            self.dismiss_overlay(w, cx);
            cx.stop_propagation();
            return;
        }
        if self.close_warning.is_some() {
            return;
        }
        if key == "enter" && self.login_request.is_some() {
            self.confirm_login(w, cx);
            cx.stop_propagation();
            return;
        }
        if !self.palette_open || !matches!(key, "up" | "down" | "enter") {
            return;
        }
        cx.stop_propagation();
        let choices = self.choices(cx);
        let n = choices.len().min(300);
        if n == 0 {
            return;
        }
        let ix = self.palette_index.min(n - 1);
        match key {
            "enter" => {
                self.execute_command(&choices[ix].command, w, cx);
                return;
            }
            "up" => self.palette_index = (ix + n - 1) % n,
            _ => self.palette_index = (ix + 1) % n,
        }
        self.palette_scroll.scroll_to_item(self.palette_index);
        cx.notify();
    }

    pub(super) fn modal_header(&self, icon: I, title: &'static str, cx: &mut Context<Self>) -> Div {
        self.titled_header(icon, accent(), title.into(), cx)
    }

    pub(super) fn titled_header(
        &self,
        icon: I,
        tone: Rgba,
        title: SharedString,
        cx: &mut Context<Self>,
    ) -> Div {
        row()
            .px_5()
            .h(px(55.))
            .gap_2()
            .border_b_1()
            .border_color(line())
            .flex_shrink_0()
            .child(glyph(icon, 18.).text_color(tone))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_size(px(16.))
                    .font_semibold()
                    .child(title),
            )
            .child(
                icon_btn("close-dialog", I::X, tr("关闭  Esc"))
                    .on_click(cx.listener(|s, _, w, cx| s.dismiss_overlay(w, cx))),
            )
    }

    pub(super) fn overlay_kind(&self) -> Option<&'static str> {
        if self.close_warning.is_some() {
            Some("close-warning")
        } else if self.cell_detail.is_some() {
            Some("cell-detail")
        } else if self.records.is_some() {
            Some("records")
        } else if self.param_prompt.is_some() {
            Some("param-prompt")
        } else if self.studio.is_some() {
            Some("studio")
        } else if self.login_request.is_some() {
            Some("login")
        } else if self.status_detail.is_some() {
            Some("status-detail")
        } else if self.danger_pending || self.remove_connection_id.is_some() {
            Some("confirm")
        } else if self.grid_conflict.is_some() {
            Some("grid-conflict")
        } else if self.grid_sql_preview.is_some() {
            Some("grid-preview")
        } else if self.palette_open {
            Some("palette")
        } else if self.connection_form_open {
            Some("connection-form")
        } else if self.workspace_tools_open {
            Some("settings")
        } else if self.file_dialog.is_some() {
            Some("file-dialog")
        } else if self.import_proposal.is_some() {
            Some("import-proposal")
        } else if self.ddl_draft_open {
            Some("ddl-draft")
        } else if self.import_preview.is_some() {
            Some("import-preview")
        } else {
            None
        }
    }

    pub(super) fn overlay(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let active_key = self.overlay_kind();
        let has_overlay = active_key.is_some();
        let backdrop = motion::presence("workspace-overlay-backdrop", has_overlay, window, cx);
        if !backdrop.should_render() {
            self.last_overlay.set(None);
            return None;
        }
        let backdrop_color = if self.light_theme {
            Rgba {
                r: 0x14 as f32 / 255.0,
                g: 0x23 as f32 / 255.0,
                b: 0x37 as f32 / 255.0,
                a: (0x45 as f32 / 255.0) * backdrop.progress,
            }
        } else {
            Rgba {
                r: 0x06 as f32 / 255.0,
                g: 0x0a as f32 / 255.0,
                b: 0x11 as f32 / 255.0,
                a: (0x88 as f32 / 255.0) * backdrop.progress,
            }
        };
        let layer = div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(backdrop_color);
        // Never occlude while exiting so clicks, focus, and tests reach the workspace immediately.
        let Some(key) = active_key else {
            self.focused_overlay.set(None);
            if let Some(closing) = self.last_overlay.get() {
                let travel = if closing.is_palette { -10. } else { 14. };
                let shell = div()
                    .w(closing.width)
                    .h(closing.height)
                    .rounded(px(FRAME_RADIUS))
                    .shadow_xl()
                    .border_1()
                    .border_color(line())
                    .bg(paper())
                    .opacity(backdrop.progress);
                return Some(
                    layer
                        .child(motion::slide_offset(
                            point(px(0.), px(travel * (1.0 - backdrop.progress))),
                            shell.into_any_element(),
                        ))
                        .into_any_element(),
                );
            }
            return Some(layer.into_any_element());
        };
        self.focus_overlay(key, window);
        let h = f32::from(window.viewport_size().height);
        let (est_w, est_h) = match key {
            "palette" => (540., PALETTE_HEIGHT),
            "settings" => (686., (h - 90.).clamp(395., 510.)),
            "confirm" => (510., 260.),
            "status-detail" => (540., 260.),
            "grid-preview" => (680., 440.),
            "connection-form" => (640., 520.),
            _ => (700., 460.),
        };
        self.last_overlay.set(Some(ClosingOverlay {
            width: px(est_w),
            height: px(est_h.min((h - 42.).max(120.))),
            is_palette: key == "palette",
        }));
        let dialog =
            if let Some(warning) = &self.close_warning {
                self.close_dialog(warning, cx)
            } else if let Some(detail) = &self.cell_detail {
                div().child(detail.clone())
            } else if let Some(records) = &self.records {
                div().child(records.clone())
            } else if let Some(p) = &self.param_prompt {
                self.parameter_dialog(p, h, cx)
            } else if let Some(tool) = &self.studio {
                div().child(tool.clone())
            } else if let Some(login) = &self.login_request {
                self.login_dialog(login, cx)
            } else if let Some(detail) = self.status_detail.clone() {
                column()
                    .w(px(540.))
                    .child(if reads_as_failure(&detail) {
                        self.titled_header(I::CircleAlert, danger(), tr("操作详情").into(), cx)
                    } else {
                        self.modal_header(I::Info, tr("操作详情"), cx)
                    })
                    .child(
                        div()
                            .max_h(px(h - 220.))
                            .overflow_y_scrollbar()
                            .child(div().p_5().text_sm().child(detail.clone())),
                    )
                    .child(
                        row()
                            .px_5()
                            .pb_4()
                            .justify_end()
                            .gap_2()
                            .child(tool("copy-status", I::Copy, tr("复制详情")).on_click(
                                move |_, _, cx| cx.write_to_clipboard(detail.clone().into()),
                            ))
                            .child(
                                Button::new("dismiss-status")
                                    .primary()
                                    .small()
                                    .label(tr("关闭"))
                                    .on_click(cx.listener(|s, _, w, cx| s.dismiss_overlay(w, cx))),
                            ),
                    )
            } else if self.danger_pending || self.remove_connection_id.is_some() {
                self.confirm_dialog(cx)
            } else if let Some(conflict) = &self.grid_conflict {
                self.grid_conflict_dialog(conflict, h, cx)
            } else if let Some(sql) = &self.grid_sql_preview {
                self.grid_preview_dialog(sql.clone(), h, cx)
            } else if self.palette_open {
                self.palette(window, cx)
            } else if self.connection_form_open {
                self.connection_dialog(h, cx)
            } else if self.workspace_tools_open {
                self.settings_dialog(h, window, cx)
            } else {
                let (title, body) = if let Some(form) = &self.file_dialog {
                    (form.title(), self.file_dialog_body(form, h, cx))
                } else if let Some(proposal) = &self.import_proposal {
                    (
                        if proposal.file.format == import::Format::Odbc {
                            tr("从 ODBC 创建表")
                        } else {
                            tr("从文件创建表")
                        },
                        self.proposal_dialog(proposal, h, cx),
                    )
                } else if self.ddl_draft_open {
                    (
                        if self.ddl_new_table {
                            tr("新建表")
                        } else {
                            tr("修改表结构")
                        },
                        self.render_ddl_designer_dock(h, window, cx),
                    )
                } else {
                    (
                        tr("导入预览"),
                        self.render_import_preview_dock(h, cx).unwrap_or_else(div),
                    )
                };
                // The preview page shows the failure next to the SQL.
                let failure = self.overlay_feedback.clone().filter(|_| {
                    self.file_dialog.is_some() || self.ddl_draft_open && self.ddl_section != 5
                });
                let message = if self.ddl_draft_open && self.ddl_section == 5 {
                    // A failed run may have changed something without transactional DDL.
                    if self.overlay_feedback.is_some() {
                        tr("按上面的原因调整后，可以再次执行。").to_owned()
                    } else {
                        tr("核对 SQL 后再执行，此前数据库不会有变化。").to_owned()
                    }
                } else {
                    self.notice.lock().clone()
                };
                let is_failure = failure.is_some() || reads_as_failure(&message);
                let message = failure.unwrap_or(message);
                column()
                    .w(px(730.))
                    .child(self.modal_header(I::TableProperties, title, cx))
                    .child(div().p_4().child(body))
                    .child(
                        div()
                            .bg(panel())
                            .rounded_b(px(FRAME_RADIUS - 1.))
                            .py_2()
                            .px_4()
                            .text_xs()
                            .text_color(muted())
                            .child(div().max_h(px(40.)).overflow_y_scrollbar().map(|strip| {
                                if is_failure {
                                    strip.child(failure_text(message))
                                } else {
                                    strip.child(message)
                                }
                            })),
                    )
            };
        let (duration, offset_y) = if key == "palette" {
            (std::time::Duration::from_millis(180), px(-14.))
        } else {
            (std::time::Duration::from_millis(220), px(18.))
        };
        let card = div()
            .rounded(px(FRAME_RADIUS))
            .max_h(px(h - 42.))
            .shadow_xl()
            .overflow_hidden()
            .border_1()
            .border_color(line())
            .bg(paper())
            .child(dialog);
        // The search box stays in place while the list below it grows and shrinks.
        let layer = layer.when(key == "palette", |layer| {
            layer
                .items_start()
                .pt(px(((h - PALETTE_HEIGHT) / 2.).max(21.)))
        });
        let layer = layer.occlude().child(motion::enter_fade_slide(
            SharedString::from(format!("overlay-card-{key}")),
            card,
            px(0.),
            offset_y,
            0.0,
            duration,
            cx,
        ));
        Some(
            layer
                .focus_trap("workspace-overlay", &self.overlay_focus)
                .into_any_element(),
        )
    }

    /// Moves the focus into an overlay that just opened, unless it focused a field of its own.
    fn focus_overlay(&self, key: &'static str, window: &Window) {
        if self.focused_overlay.replace(Some(key)) == Some(key) {
            return;
        }
        let overlay = self.overlay_focus.clone();
        // Only a drawn frame can tell whether the focused field belongs to the overlay.
        window.on_next_frame(move |window, cx| {
            if !overlay.contains_focused(window, cx) {
                window.focus(&overlay, cx);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{Relevance, closest_names};

    #[test]
    fn test_should_offer_the_shorter_name_first_after_typing() {
        let names = ["order_details", "orders", "ordres"].map(str::to_owned);
        assert_eq!(
            closest_names(&names, "ord"),
            ["orders", "ordres", "order_details"]
        );
        assert_eq!(closest_names(&names, ""), names.each_ref());
    }

    #[test]
    fn test_should_rank_commands_by_how_well_they_match() {
        for (query, name, others, expected) in [
            ("", "Settings", "", Some(Relevance::WordStart)),
            ("warehouse", "Warehouse", "", Some(Relevance::Exact)),
            ("ware", "Warehouse", "", Some(Relevance::WordStart)),
            ("query", "New SQL query", "", Some(Relevance::WordStart)),
            ("items", "order_items", "", Some(Relevance::WordStart)),
            ("主题", "切换深浅主题", "", Some(Relevance::WordStart)),
            ("house", "Warehouse", "", Some(Relevance::InName)),
            (
                "dark",
                "切换深浅主题",
                "change theme dark light",
                Some(Relevance::Words),
            ),
            ("new sql", "SQL 查询", "new query", Some(Relevance::Words)),
            ("nq", "New SQL query", "", Some(Relevance::Letters)),
            ("oi", "order_items", "", Some(Relevance::Letters)),
            ("ware", "Follow system appearance", "follow system", None),
            ("ware", "SQL refactoring", "rewrite rename alias", None),
        ] {
            assert_eq!(
                Relevance::of(query, name, &[others]),
                expected,
                "{query} in {name}"
            );
        }
        assert!(Relevance::Exact < Relevance::WordStart);
        assert!(Relevance::Words < Relevance::Letters);
    }
}
