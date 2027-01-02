//! Agent and editor preferences. Both toggles and menus write one field at a time.
//! The user can keep an open draft or return a single option to its default.
use super::*;
use crate::{
    config::ai::{
        AgentDock, AgentSound, Amount, ContentWidth, InlineSchema, Preferences, ToolPolicy,
        agent_profiles::Tools,
    },
    studio::agent::permission::Operation,
};

type SetSwitch = fn(bool) -> anyhow::Result<AiSettings>;

#[derive(Clone, Copy, Debug)]
struct OptionRow<T> {
    id: &'static str,
    title: &'static str,
    help: &'static str,
    field: fn(&mut Preferences) -> &mut T,
}

fn option<T>(
    id: &'static str,
    title: &'static str,
    help: &'static str,
    field: fn(&mut Preferences) -> &mut T,
) -> OptionRow<T> {
    OptionRow {
        id,
        title,
        help,
        field,
    }
}

impl<T: Copy + Eq + Send + 'static> OptionRow<T> {
    fn value(self, mut prefs: Preferences) -> T {
        *(self.field)(&mut prefs)
    }

    fn change(self, value: T, panel: &mut AiPanel, cx: &mut Context<AiPanel>) {
        panel.write(
            move || ai::change_preferences(|prefs| *(self.field)(prefs) = value),
            cx,
        );
    }

    fn row(self, panel: &AiPanel, control: impl IntoElement, cx: &Context<AiPanel>) -> Div {
        let default = self.value(Preferences::default());
        let reset = (self.value(panel.saved.preferences) != default).then(|| {
            let title = self.title;
            let hint = tf!("恢复“{title}”的默认值", "Reset {title} to default");
            icon_btn(format!("reset-{}", self.id), I::RotateCcw, hint)
                .size(rems(1.3125))
                .disabled(panel.writing)
                .on_click(cx.listener(move |s, _, _, cx| self.change(default, s, cx)))
                .into_any_element()
        });
        setting_item(self.title, self.help, reset, control)
    }

    fn menu(
        self,
        panel: &AiPanel,
        choices: impl IntoIterator<Item = T>,
        label: impl Fn(T) -> String,
        cx: &Context<AiPanel>,
    ) -> Div {
        let active = self.value(panel.saved.preferences);
        let control = panel.choice_menu(
            self.id,
            self.title,
            active,
            choices.into_iter().map(|value| (value, label(value))),
            move |value, s, cx| self.change(value, s, cx),
            cx,
        );
        self.row(panel, control, cx)
    }
}

impl<const MIN: u8, const MAX: u8> OptionRow<Amount<MIN, MAX>> {
    fn numbers(
        self,
        panel: &AiPanel,
        values: &[u8],
        label: fn(u8) -> String,
        cx: &Context<AiPanel>,
    ) -> Div {
        let mut numbers = values.to_vec();
        numbers.push(self.value(panel.saved.preferences).get());
        numbers.sort_unstable();
        numbers.dedup();
        let choices = numbers.into_iter().filter_map(|n| Amount::try_from(n).ok());
        self.menu(panel, choices, |v| label(v.get()), cx)
    }
}

impl<const MIN: u8, const MAX: u8> OptionRow<Option<Amount<MIN, MAX>>> {
    fn size_menu(self, panel: &AiPanel, values: &[u8], cx: &Context<AiPanel>) -> Div {
        let mut sizes = values.to_vec();
        sizes.extend(self.value(panel.saved.preferences).map(Amount::get));
        sizes.sort_unstable();
        sizes.dedup();
        let custom = sizes
            .into_iter()
            .filter_map(|n| Amount::try_from(n).ok())
            .map(Some);
        self.menu(
            panel,
            std::iter::once(None).chain(custom),
            |n| n.map_or_else(|| tr("自动").to_owned(), |n| format!("{} rem", n.get())),
            cx,
        )
    }
}

impl OptionRow<bool> {
    fn toggle(self, panel: &AiPanel, cx: &Context<AiPanel>) -> Div {
        setting_item(
            self.title,
            self.help,
            None,
            Switch::new(self.id)
                .accessibility_label(self.title)
                .checked(self.value(panel.saved.preferences))
                .disabled(panel.writing)
                .on_change(cx.listener(move |s, on: &bool, _, cx| self.change(*on, s, cx))),
        )
    }
}

pub(super) struct ToolOption {
    pub(super) id: &'static str,
    pub(super) op: Operation,
    pub(super) help: &'static str,
    rule: fn(&mut Preferences) -> &mut ToolPolicy,
    pub(super) switch: fn(&mut Tools) -> &mut bool,
}

pub(super) fn available_tools() -> [ToolOption; 6] {
    [
        ToolOption {
            id: "ai-tool-structure",
            op: Operation::Structure,
            help: by_locale(
                "列出数据库、表、集合或键，读取字段和索引。",
                "List databases, tables, collections or keys and inspect fields and indexes.",
            ),
            rule: |p| &mut p.tool_permissions.structure,
            switch: |p| &mut p.structure,
        },
        ToolOption {
            id: "ai-tool-plan",
            op: Operation::Plan,
            help: by_locale(
                "获取查询计划。计划中可能包含数据值。",
                "Fetch query plans, which can contain data values.",
            ),
            rule: |p| &mut p.tool_permissions.plan,
            switch: |p| &mut p.plan,
        },
        ToolOption {
            id: "ai-tool-query",
            op: Operation::Query,
            help: by_locale(
                "读取数据行、文档或键值，并将结果交给模型。",
                "Read rows, documents or key values and send the results to the model.",
            ),
            rule: |p| &mut p.tool_permissions.query,
            switch: |p| &mut p.query,
        },
        ToolOption {
            id: "ai-tool-write",
            op: Operation::Write,
            help: by_locale(
                "修改数据或结构。连接和环境的写入限制始终生效。",
                "Change data or schema. Connection and environment write restrictions always \
                 apply.",
            ),
            rule: |p| &mut p.tool_permissions.write,
            switch: |p| &mut p.write,
        },
        ToolOption {
            id: "ai-tool-skill",
            op: Operation::Skill,
            help: by_locale(
                "控制 Agent 主动读取已启用的技能。你用 @ 附加的技能仍随问题发送。",
                "Control when the Agent can fetch an enabled skill. Skills you attach with @ \
                 still go with the question.",
            ),
            rule: |p| &mut p.tool_permissions.skill,
            switch: |p| &mut p.skill,
        },
        ToolOption {
            id: "ai-tool-plugin",
            op: Operation::Plugin,
            help: by_locale(
                "调用已启用的插件工具，并将参数交给插件。",
                "Send arguments to tools from enabled plugins.",
            ),
            rule: |p| &mut p.tool_permissions.plugin,
            switch: |p| &mut p.plugin,
        },
    ]
}

impl AiPanel {
    pub(super) fn choice_menu<T: Clone + Eq + 'static>(
        &self,
        id: &'static str,
        title: &'static str,
        active: T,
        choices: impl IntoIterator<Item = (T, String)>,
        change: impl Fn(T, &mut Self, &mut Context<Self>) + Clone + 'static,
        cx: &Context<Self>,
    ) -> AnyElement {
        let options = choices.into_iter().collect::<Vec<_>>();
        let label = options
            .iter()
            .find(|(value, _)| *value == active)
            .map_or_else(|| tr("请选择").to_owned(), |(_, label)| label.clone());
        let owner = cx.weak_entity();
        let trigger = menu_button(id, title, label).disabled(self.writing);
        ai_parts::choice_menu(id, trigger, move |menu| {
            options
                .iter()
                .fold(menu.scrollable(true), |menu, (value, label)| {
                    let value = value.clone();
                    let owner = owner.clone();
                    let change = change.clone();
                    menu.item(
                        PopupMenuItem::new(label.clone())
                            .checked(value == active)
                            .on_click(move |_, _, cx| {
                                let _ = owner.update(cx, |s, cx| change(value.clone(), s, cx));
                            }),
                    )
                })
        })
    }

    pub(super) fn toggles<'a>(
        &'a self,
        cx: &'a Context<Self>,
    ) -> impl Fn(&'static str, &'static str, &'static str, bool, SetSwitch) -> Div + 'a {
        move |id: &'static str,
              label: &'static str,
              help: &'static str,
              enabled: bool,
              save: fn(bool) -> anyhow::Result<AiSettings>| {
            setting_item(
                label,
                help,
                None,
                Switch::new(id)
                    .accessibility_label(label)
                    .checked(enabled)
                    .disabled(self.writing)
                    .on_change(cx.listener(move |s, on: &bool, _, cx| {
                        let on = *on;
                        s.write(move || save(on), cx);
                    })),
            )
        }
    }

    pub(super) fn ai_switch(&self, cx: &Context<Self>) -> Div {
        option(
            "ai-enabled",
            tr("启用 AI 功能"),
            by_locale(
                "关闭后停止生成、暂停队列，保留模型、授权和草稿。已发送内容无法撤回。",
                "Turning this off stops generation and pauses queues. Models, permissions and \
                 drafts stay. Sent data cannot be recalled.",
            ),
            |p| &mut p.enabled,
        )
        .toggle(self, cx)
    }

    pub(super) fn tool_options(&self, cx: &Context<Self>) -> Div {
        let default = option(
            "ai-tool-default",
            tr("默认工具规则"),
            by_locale(
                "未单独设置的工具采用此规则。“沿用原规则”遵循对话模式和连接设置。\
                 单项规则不能提高权限。",
                "Tools without an override use this policy. Follow mode uses the thread’s mode \
                 and connection rules. Overrides cannot raise permissions.",
            ),
            |p| &mut p.tool_permissions.default,
        );
        let choices = [ToolPolicy::Inherit, ToolPolicy::Confirm, ToolPolicy::Deny];
        let label = |policy| {
            match policy {
                ToolPolicy::Inherit => tr("沿用原规则"),
                ToolPolicy::Confirm => tr("每次询问"),
                ToolPolicy::Deny => tr("禁止"),
            }
            .to_owned()
        };
        let fallback = label(self.saved.preferences.tool_permissions.default);
        let specific = |policy| match policy {
            ToolPolicy::Inherit => tf!("默认 · {fallback}", "Default · {fallback}"),
            _ => label(policy),
        };
        column()
            .mt_2()
            .child(section_header(by_locale("工具限制", "Tool Restrictions")))
            .child(
                div()
                    .mt_1()
                    .mb_2()
                    .text_xs()
                    .text_color(muted())
                    .child(by_locale(
                        "对所有 Agent 对话生效，包括“跳过确认”模式。更改会停止当前生成并暂停队列。\
                         附加文本和文件仍随问题发送。",
                        "Applies to all threads, including Bypass mode. Changes stop generation \
                         and pause queues. Attached text and files are still sent.",
                    )),
            )
            .child(default.menu(self, choices, label, cx))
            .children(available_tools().map(|tool| {
                option(tool.id, tool.op.name(), tool.help, tool.rule)
                    .menu(self, choices, specific, cx)
            }))
    }

    pub(super) fn panel_options(&self, cx: &Context<Self>) -> Div {
        let size = match self.saved.dock {
            AgentDock::Left | AgentDock::Right => Some(
                option(
                    "ai-default-width",
                    tr("新面板宽度"),
                    by_locale(
                        "首次在查询旁打开 Agent 时生效。窗口较窄时自动为编辑器留出空间。",
                        "Applied when opening a new pane beside a query. Narrow windows reserve \
                         space for the editor.",
                    ),
                    |p| &mut p.default_width,
                )
                .size_menu(self, &[27, 30, 34, 40, 48, 54, 60], cx),
            ),
            AgentDock::Bottom => Some(
                option(
                    "ai-default-height",
                    tr("新面板高度"),
                    by_locale(
                        "首次在查询下方打开 Agent 时生效。窗口较矮时自动为编辑器留出空间。",
                        "Applied when opening a new pane below a query. Short windows reserve \
                         space for the editor.",
                    ),
                    |p| &mut p.default_height,
                )
                .size_menu(self, &[18, 20, 24, 28, 32, 36, 42], cx),
            ),
            AgentDock::Tab => None,
        };
        column()
            .child(section_header(by_locale("工作区", "Workspace")))
            .child(
                option(
                    "ai-agent-button",
                    tr("显示状态栏 Agent 按钮"),
                    by_locale(
                        "隐藏后仍可用快捷键切换到对话。",
                        "Use the keyboard shortcut to open a thread even when the button is \
                         hidden.",
                    ),
                    |p| &mut p.agent_button,
                )
                .toggle(self, cx),
            )
            .children(size)
            .child(
                option(
                    "ai-open-thread-list",
                    tr("打开面板时显示对话列表"),
                    by_locale(
                        "和当前工作区的对话同步。可在切换对话菜单中临时显示或隐藏。",
                        "Apply to open threads too. The thread switcher can temporarily show or \
                         hide the list.",
                    ),
                    |p| &mut p.open_thread_list,
                )
                .toggle(self, cx),
            )
            .child(
                option(
                    "ai-thread-position",
                    tr("对话列表位置"),
                    by_locale(
                        "空间不足时，列表显示在对话上方。",
                        "Narrow panels place the list above the conversation.",
                    ),
                    |p| &mut p.thread_list_on_right,
                )
                .menu(
                    self,
                    [false, true],
                    |right| if right { tr("右侧") } else { tr("左侧") }.to_owned(),
                    cx,
                ),
            )
            .child(
                option(
                    "ai-thread-width",
                    tr("对话列表宽度"),
                    by_locale(
                        "并排显示时，拖动分隔线可临时调整宽度。双击分隔线恢复此处的设置。",
                        "Drag the divider to adjust the width while the list is beside the \
                         thread. Double-click to restore this setting.",
                    ),
                    |p| &mut p.thread_list_width,
                )
                .numbers(
                    self,
                    &[12, 14, 16, 18, 20, 22, 24],
                    |n| format!("{n} rem"),
                    cx,
                ),
            )
            .child(
                option(
                    "ai-content-width",
                    tr("对话内容宽度"),
                    by_locale(
                        "在宽屏上限制消息和输入框的行长。",
                        "Limit line length for messages and the composer on wide displays.",
                    ),
                    |p| &mut p.content_width,
                )
                .menu(
                    self,
                    [
                        ContentWidth::Standard,
                        ContentWidth::Wide,
                        ContentWidth::Full,
                    ],
                    |width| {
                        match width {
                            ContentWidth::Standard => tr("标准宽度"),
                            ContentWidth::Wide => tr("较宽"),
                            ContentWidth::Full => tr("全宽"),
                        }
                        .to_owned()
                    },
                    cx,
                ),
            )
            .child(self.reply_options(cx))
    }

    fn reply_options(&self, cx: &Context<Self>) -> Div {
        let toggle = self.toggles(cx);
        column()
            .child(section_header(by_locale("输入与回复", "Input and Replies")).mt_4())
            .child(
                option(
                    "ai-message-lines",
                    tr("输入框最少行数"),
                    by_locale(
                        "调整常规输入框的高度。展开输入区后使用全部可用空间。",
                        "Set the height of the compact composer. Expanding it uses the available \
                         space.",
                    ),
                    |p| &mut p.message_editor_min_lines,
                )
                .numbers(
                    self,
                    &[1, 2, 3, 4, 5, 6, 7, 8],
                    |n| tf!("{n} 行", "{n} lines"),
                    cx,
                ),
            )
            .child(
                option(
                    "ai-turn-stats",
                    tr("显示每轮统计"),
                    by_locale(
                        "显示耗时和服务报告的输入、输出 token 数。",
                        "Show elapsed time and input and output tokens reported by the service.",
                    ),
                    |p| &mut p.show_turn_stats,
                )
                .toggle(self, cx),
            )
            .child(
                option(
                    "ai-expand-tools",
                    tr("展开新工具结果"),
                    by_locale(
                        "自动展开后续步骤返回的内容，可能包含数据库中的值。",
                        "Expand results from new tool steps. They may contain database values.",
                    ),
                    |p| &mut p.expand_tool_results,
                )
                .toggle(self, cx),
            )
            .child(
                option(
                    "ai-require-sql-review",
                    tr("替换前审阅 SQL"),
                    by_locale(
                        "将 Agent 回复或步骤中的 SQL \
                         填入当前查询前，先对照选区或光标所在的语句。仍可在新查询中打开。",
                        "Review the selection or current statement before applying SQL from an \
                         Agent reply or step. You can still open SQL in a new query.",
                    ),
                    |p| &mut p.require_sql_review,
                )
                .toggle(self, cx),
            )
            .child(section_header(by_locale("后台任务", "Background Tasks")).mt_5())
            .child(toggle(
                "ai-notify-when-agent-waiting",
                by_locale("显示 Agent 桌面通知", "Show Agent notifications"),
                by_locale(
                    "对话不可见时，收到回复或需要确认时提醒。通知不包含对话内容。",
                    "Notify me when a hidden thread has a reply or needs approval. Notifications \
                     omit conversation details.",
                ),
                self.saved.notify_when_agent_waiting(),
                ai::set_notify_when_agent_waiting,
            ))
            .child(
                option(
                    "ai-agent-sound",
                    tr("Agent 提示音"),
                    by_locale(
                        "回复完成或需要确认时播放系统提示音。可单独关闭桌面通知。",
                        "Play a system sound when a reply finishes or needs approval, \
                         independently of desktop notifications.",
                    ),
                    |p| &mut p.play_sound_when_agent_done,
                )
                .menu(
                    self,
                    [
                        AgentSound::Never,
                        AgentSound::WhenHidden,
                        AgentSound::Always,
                    ],
                    |sound| {
                        match sound {
                            AgentSound::Never => tr("从不"),
                            AgentSound::WhenHidden => tr("仅对话不可见时"),
                            AgentSound::Always => tr("始终"),
                        }
                        .to_owned()
                    },
                    cx,
                ),
            )
            .child(toggle(
                "ai-prevent-idle-sleep",
                by_locale(
                    "Agent 运行时阻止自动睡眠",
                    "Prevent idle sleep while the Agent runs",
                ),
                by_locale(
                    "等待确认时恢复自动睡眠。屏幕仍可关闭或锁定。",
                    "Allow sleep while waiting for approval. The display can still turn off or \
                     lock.",
                ),
                self.saved.prevent_idle_sleep(),
                ai::set_prevent_idle_sleep,
            ))
    }

    pub(super) fn context_options(&self, cx: &Context<Self>) -> Div {
        let mut page = column()
            .child(section_header(by_locale("对话历史", "Thread History")))
            .child(
                option(
                    "ai-auto-compact",
                    tr("自动压缩对话"),
                    by_locale(
                        "在本机缩短历史，保留原始消息。也可用 /compact 手动压缩。",
                        "Shorten earlier replies and tool results locally. The original timeline \
                         stays visible. Use /compact between turns.",
                    ),
                    |p| &mut p.auto_compact,
                )
                .toggle(self, cx),
            );
        if self.saved.preferences.auto_compact {
            page = page.child(
                option(
                    "ai-compact-threshold",
                    tr("自动压缩阈值"),
                    by_locale(
                        "按 Tabula 每次请求 64,000 字符的预算计算，包含工具说明和图片折算量。",
                        "Based on Tabula’s 64,000-character request budget, including tool \
                         definitions and the image allowance.",
                    ),
                    |p| &mut p.auto_compact_threshold,
                )
                .numbers(
                    self,
                    &[50, 60, 70, 75, 80, 85, 90, 95, 100],
                    |n| format!("{n}%"),
                    cx,
                ),
            );
        }
        page.child(setting_item(
            by_locale("自动生成对话标题", "Generate thread titles automatically"),
            by_locale(
                "Tabula Agent 首次回复后，额外发送一次对话摘录。开启逐次预览时暂停。",
                "After the first reply, Tabula Agent sends a thread excerpt in one extra request. \
                 Paused when previewing every request.",
            ),
            None,
            Switch::new("ai-auto-thread-title")
                .accessibility_label(by_locale(
                    "自动生成对话标题",
                    "Generate thread titles automatically",
                ))
                .checked(self.saved.auto_generate_thread_titles())
                .disabled(self.writing || self.saved.previews())
                .on_change(cx.listener(|s, on: &bool, _, cx| {
                    let on = *on;
                    s.write(move || ai::set_auto_generate_thread_titles(on), cx);
                })),
        ))
        .children(self.title_model(cx))
        .child(section_header(by_locale("单轮限制", "Turn Limits")).mt_4())
        .child(
            option(
                "ai-request-limit",
                tr("每轮最多请求次数"),
                by_locale(
                    "Tabula Agent 留出最后一次请求做总结。外部 Agent 自行管理请求。",
                    "Tabula Agent reserves the last request for a summary. External agents manage \
                     their own model calls.",
                ),
                |p| &mut p.max_requests,
            )
            .numbers(
                self,
                &[2, 3, 5, 8, 10, 15, 20],
                |n| tf!("{n} 次", "{n} requests"),
                cx,
            ),
        )
        .child(
            option(
                "ai-result-rows",
                tr("每次查询最多发送行数"),
                by_locale(
                    "仅限制 Agent 向模型发送的新查询结果。本机图表可读取更多行。\
                     更改会停止当前生成并暂停队列。",
                    "Limit new query results sent to the model. Local charts can use more rows. \
                     Changing this stops generation and pauses queues.",
                ),
                |p| &mut p.max_result_rows,
            )
            .numbers(
                self,
                &[1, 5, 10, 20, 25, 30, 40, 50],
                |n| {
                    if n == 1 {
                        tr("1 行").to_owned()
                    } else {
                        tf!("{n} 行", "{n} rows")
                    }
                },
                cx,
            ),
        )
        .child(
            option(
                "ai-query-timeout",
                tr("单步数据库查询超时"),
                by_locale(
                    "从下一轮起限制单次数据库操作的等待时间。手动运行 SQL 的设置不变。",
                    "Limit the wait for one database step starting with the next turn. Manual SQL \
                     execution is unchanged.",
                ),
                |p| &mut p.query_timeout_seconds,
            )
            .numbers(
                self,
                &[1, 3, 5, 10, 15, 20, 30],
                |n| tf!("{n} 秒", "{n} s"),
                cx,
            ),
        )
    }

    pub(super) fn inline_options(&self, cx: &Context<Self>) -> Div {
        let models = self.inline_models(cx).unwrap_or_else(|| {
            column()
                .child(section_header(tr("生成模型")))
                .child(setting_item(
                    tr("行内首选模型"),
                    by_locale(
                        "配置模型后，可同时比较最多三个候选结果。",
                        "Configure a provider to compare up to three responses.",
                    ),
                    None,
                    self.default_model(cx),
                ))
        });
        column()
            .child(models)
            .child(section_header(by_locale("SQL 编辑器", "SQL Editor")).mt_4())
            .child(
                option(
                    "ai-inline-button",
                    tr("显示编辑器 AI 按钮"),
                    by_locale(
                        "隐藏后仍可用快捷键打开行内助手。",
                        "The keyboard shortcut still opens the inline assistant.",
                    ),
                    |p| &mut p.inline_button,
                )
                .toggle(self, cx),
            )
            .child(
                option(
                    "ai-inline-insert",
                    tr("未选中 SQL 时"),
                    by_locale(
                        "仅影响编写和修改。解释、修复和优化仍会使用目标语句。",
                        "Applies to writing and editing. Explain, fix and optimize still use the \
                         target statement.",
                    ),
                    |p| &mut p.insert_at_cursor,
                )
                .menu(
                    self,
                    [false, true],
                    |insert| {
                        if insert {
                            tr("在光标处插入")
                        } else {
                            tr("修改当前语句")
                        }
                        .to_owned()
                    },
                    cx,
                ),
            )
            .child(
                option(
                    "ai-inline-schema",
                    tr("自动附加表结构"),
                    by_locale(
                        "控制根据哪些内容匹配表名。手动选取的表、@ 引用和筛选目标会保留。",
                        "Choose how to infer tables. Manually selected tables, @ mentions and \
                         filter targets stay included.",
                    ),
                    |p| &mut p.inline_schema,
                )
                .menu(
                    self,
                    [
                        InlineSchema::SqlAndPrompt,
                        InlineSchema::Sql,
                        InlineSchema::Manual,
                    ],
                    |value| {
                        match value {
                            InlineSchema::SqlAndPrompt => tr("SQL 和提示词"),
                            InlineSchema::Sql => tr("仅根据 SQL"),
                            InlineSchema::Manual => tr("仅手动添加"),
                        }
                        .to_owned()
                    },
                    cx,
                ),
            )
            .child(
                option(
                    "ai-prompt-history",
                    tr("记住最近的提示词"),
                    by_locale(
                        "用 ↑ 和 ↓ 翻阅此标签页最近 20 条提示词。仅存于内存，关闭后清除。",
                        "Use ↑ and ↓ to recall up to 20 prompts in this tab. Turning this off \
                         clears the in-memory history.",
                    ),
                    |p| &mut p.prompt_history,
                )
                .toggle(self, cx),
            )
            .child(setting_item(
                tr("助手操作"),
                by_locale(
                    "管理常用提示词、置顶操作和快捷键。",
                    "Manage prompts, pinned actions and shortcuts.",
                ),
                None,
                setting_button("ai-manage-actions", tr("管理助手操作"))
                    .on_click(cx.listener(|s, _, w, cx| s.begin(Section::Actions, w, cx))),
            ))
    }
}
