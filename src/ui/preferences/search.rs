//! A settings query selects both the navigation entries and their visible controls.
//! Compute the matches on input changes so rendering can't disagree with the sidebar.

use super::{PAGES, SHORTCUTS, about, ai_settings, by_locale, tr};
use crate::i18n::english;

/// Static metadata for a sub-section in the collapsible settings tree.
#[derive(Clone, Copy, Debug)]
pub(super) struct SubSection {
    pub(super) id: &'static str,
    title_zh: &'static str,
    title_en: &'static str,
    keywords: &'static str,
}

impl SubSection {
    pub(super) fn label(self) -> &'static str {
        by_locale(self.title_zh, self.title_en)
    }
}

const APPEARANCE_SECTIONS: [SubSection; 3] = [
    SubSection {
        id: "appearance",
        title_zh: "外观",
        title_en: "Appearance",
        keywords: "look style 样式",
    },
    SubSection {
        id: "editor",
        title_zh: "编辑器",
        title_en: "Editor",
        keywords: "editing 编辑",
    },
    SubSection {
        id: "formatter",
        title_zh: "SQL 格式化",
        title_en: "SQL Formatter",
        keywords: "format formatting 格式化",
    },
];

const SYNC_SECTIONS: [SubSection; 2] = [
    SubSection {
        id: "connections-io",
        title_zh: "导入与导出",
        title_en: "Import & Export",
        keywords: "connection toml navicat ncx import export 连接 导入 导出",
    },
    SubSection {
        id: "encrypted-sync",
        title_zh: "加密同步",
        title_en: "Encrypted Sync",
        keywords: "sync passphrase folder bundle encrypt 同步 口令 目录 加密包",
    },
];

const ABOUT_SECTIONS: [SubSection; 3] = [
    SubSection {
        id: "updates",
        title_zh: "版本更新",
        title_en: "Updates",
        keywords: "update check version github 更新 版本 检查",
    },
    SubSection {
        id: "help",
        title_zh: "帮助与反馈",
        title_en: "Help & Feedback",
        keywords: "help guide issue bug log diagnostics 帮助 指南 反馈 日志 诊断",
    },
    SubSection {
        id: "licenses",
        title_zh: "许可",
        title_en: "Licenses",
        keywords: "license mit apache open source 许可 开源",
    },
];

pub(super) fn page_subsections(page: usize) -> &'static [SubSection] {
    match page {
        0 => &APPEARANCE_SECTIONS,
        2 => &SYNC_SECTIONS,
        about::PAGE => &ABOUT_SECTIONS,
        _ => &[],
    }
}

pub(super) fn page_has_children(page: usize) -> bool {
    page == 3 || !page_subsections(page).is_empty()
}

fn ai_section_keywords(section: ai_settings::Section) -> &'static str {
    match section {
        ai_settings::Section::General => {
            "general enabled disable_ai default_agent default_model default_mode minimal dock tab \
             use_modifier_to_send schema_only 启用 关闭 默认 对话 模型 新对话位置 仅对话 跟随连接 \
             底部 标签 发送 换行 仅结构"
        }
        ai_settings::Section::Panel => {
            "panel sidebar threads_sidebar thread_list_width resize divider position auto_open \
             default_width default_height limit_content_width max_content_width agent_button \
             message_editor_min_lines show_turn_stats expand_tool_results expand_terminal_card \
             notify_when_agent_waiting single_file_review require_sql_review 替换前审阅 SQL \
             notifications play_sound_when_agent_done prevent_idle_sleep 对话列表 侧栏 位置 状态栏 \
             按钮 输入框 列表宽度 拖动 分隔线 对话内容宽度 行数 面板宽度 面板高度 提示音 声音 每轮 \
             统计 耗时 令牌 展开 工具结果 后台 桌面 通知 睡眠"
        }
        ai_settings::Section::Context => {
            "context usage max_requests auto_compact enabled threshold auto_generate_thread_titles \
             thread_summary_model title model 标题模型 query_timeout_seconds max_result_rows \
             output_limit budget tokens 上下文 压缩 阈值 标题 用量 次数 请求 上限 查询 超时 字符 \
             自动压缩 结果 发送行数"
        }
        ai_settings::Section::Inline => {
            "inline_assistant_model inline_alternatives inline_button compare inline_schema \
             prompt_history insert_at_cursor 行内助手 编辑器 模型 比较 候选 按钮 自动 表结构 提示 \
             历史 光标 选区 插入"
        }
        ai_settings::Section::Providers => {
            "provider api key endpoint model openai anthropic ollama model_parameters generation \
             temperature reasoning_effort max_output_tokens images 模型 参数 采样温度 思考强度 \
             输出上限 图片 提供商 密钥 接口"
        }
        ai_settings::Section::External => {
            "external agent cli install remove claude codex 外部 安装 移除"
        }
        ai_settings::Section::Profiles => {
            "profiles agent_profiles default_profile tool selection 方案 新建方案 复制方案 预设 \
             默认方案 可用工具"
        }
        ai_settings::Section::Tools => {
            "tool_permissions default skill read structure plan query write rules plugin mcp deny \
             confirm 工具 权限 规则 插件 禁止 每次询问 默认工具规则 工具限制 执行计划 只读查询 \
             执行写入 读取技能"
        }
        ai_settings::Section::Sharing => {
            "sharing privacy grants consent revoke preview 接收方 数据共享 隐私 发送授权 撤回 \
             发送前预览"
        }
        ai_settings::Section::Skills => "skill prompt markdown 技能",
        ai_settings::Section::Instructions => {
            "instructions personal database project agents.md rules 常驻指令 个人指令 数据库指令 \
             偏好"
        }
        ai_settings::Section::Actions => "action inline explain refactor 操作 助手",
        ai_settings::Section::Journal => "journal history audit log sent 记录 日志 发送",
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DisplaySetting {
    Theme,
    Motion,
    Language,
    Font,
    FontSize,
    RowHeight,
    Vim,
    Keywords,
    Indent,
}

impl DisplaySetting {
    pub(super) fn label(self) -> &'static str {
        tr(self.title())
    }

    const fn title(self) -> &'static str {
        match self {
            Self::Theme => "主题",
            Self::Motion => "动态效果",
            Self::Language => "语言 / Language",
            Self::Font => "SQL 编辑器字体",
            Self::FontSize => "编辑器字号",
            Self::RowHeight => "表格行高",
            Self::Vim => "Vim 模式",
            Self::Keywords => "关键字",
            Self::Indent => "缩进",
        }
    }

    pub(super) fn in_section(section: &'static str) -> impl Iterator<Item = Self> {
        Self::ALL
            .into_iter()
            .filter_map(move |(field, parent, _)| (parent == section).then_some(field))
    }

    const ALL: [(Self, &'static str, &'static str); 9] = [
        (
            Self::Theme,
            "appearance",
            "theme dark light system 主题 跟随系统 浅色 深色",
        ),
        (
            Self::Motion,
            "appearance",
            "motion animation system reduced standard 动态效果 动画 减弱 标准 跟随系统",
        ),
        (
            Self::Language,
            "appearance",
            "language locale chinese english 语言 中文 英文",
        ),
        (Self::Font, "editor", "sql font family monospace 字体 等宽"),
        (Self::FontSize, "editor", "font size 字号"),
        (
            Self::RowHeight,
            "editor",
            "grid row height compact standard relaxed comfortable 表格 行高 紧凑 标准 宽松",
        ),
        (
            Self::Vim,
            "editor",
            "vim mode modal editing keybindings 模式",
        ),
        (
            Self::Keywords,
            "formatter",
            "keyword keywords uppercase lowercase 关键字 大写 小写",
        ),
        (Self::Indent, "formatter", "indent width spaces 缩进 空格"),
    ];
}

#[derive(Debug)]
pub(super) struct SettingsSearch {
    pub(super) query: String,
    pub(super) pages: Vec<usize>,
    pub(super) sections: Vec<&'static str>,
    pub(super) ai: Vec<ai_settings::Section>,
    pub(super) display: Vec<DisplaySetting>,
    pub(super) shortcuts: Vec<usize>,
}

impl SettingsSearch {
    pub(super) fn new(text: &str) -> Self {
        let query = text.trim().to_owned();
        let mut result = Self {
            query,
            pages: Vec::with_capacity(PAGES.len()),
            sections: Vec::new(),
            ai: Vec::new(),
            display: Vec::new(),
            shortcuts: Vec::new(),
        };
        let query = result.query.to_lowercase();
        let matches_query = |query: &str, fields: &[&str]| {
            query.is_empty()
                || query.split_whitespace().all(|word| {
                    fields
                        .iter()
                        .any(|field| field.to_lowercase().contains(word))
                })
        };
        let matches = |fields: &[&str]| matches_query(&query, fields);
        // Also accept familiar dotted keys pasted from Zed's settings.
        let ai_query = query
            .strip_prefix("agent.")
            .unwrap_or(&query)
            .replace('.', " ");
        for (page, &(id, title)) in PAGES.iter().enumerate() {
            let full_page = matches(&[id, title, english(title)]);
            let start = result.sections.len();
            for group in page_subsections(page) {
                let show_group = matches(&[group.title_zh, group.title_en, group.keywords]);
                if page == 0 {
                    let first = result.display.len();
                    for (field, parent, keywords) in DisplaySetting::ALL {
                        if group.id == parent
                            && (show_group
                                || matches(&[
                                    group.title_zh,
                                    group.title_en,
                                    field.title(),
                                    english(field.title()),
                                    keywords,
                                ]))
                        {
                            result.display.push(field);
                        }
                    }
                    if result.display.len() == first {
                        continue;
                    }
                } else if !full_page && !show_group {
                    continue;
                }
                result.sections.push(group.id);
            }

            let matched = match page {
                0 if full_page && result.display.is_empty() => {
                    result
                        .display
                        .extend(DisplaySetting::ALL.map(|(field, _, _)| field));
                    result
                        .sections
                        .extend(APPEARANCE_SECTIONS.map(|group| group.id));
                    true
                }
                1 => {
                    let all = full_page
                        || matches(&[
                            "keymap shortcut binding hotkey record reset 快捷键 组合键 绑定 录制"
                        ]);
                    result
                        .shortcuts
                        .extend(SHORTCUTS.iter().enumerate().filter_map(|(index, entry)| {
                            (all || matches(&[english(entry.label), entry.label, entry.id]))
                                .then_some(index)
                        }));
                    !result.shortcuts.is_empty()
                }
                3 => {
                    result
                        .ai
                        .extend(ai_settings::Section::ALL.into_iter().filter(|&section| {
                            let (_, title) = section.destination();
                            full_page
                                || matches_query(
                                    &ai_query,
                                    &["AI", title, english(title), ai_section_keywords(section)],
                                )
                        }));
                    !result.ai.is_empty()
                }
                4 => {
                    full_page
                        || matches(&[
                            "plugin javascript extension manifest load reload 插件 扩展 权限",
                        ])
                }
                5 => {
                    full_page
                        || matches(
                            &[
                                "color palette data type text integer decimal boolean date json \
                                 bytes null 数据 颜色 配色 类型 文本 整数 小数 布尔 日期 空值",
                            ],
                        )
                }
                _ => result.sections.len() > start,
            };
            if matched {
                result.pages.push(page);
            }
        }
        result
    }

    pub(super) fn active_page(&self, current: usize) -> Option<usize> {
        if self.pages.contains(&current) {
            Some(current)
        } else {
            self.pages.first().copied()
        }
    }

    /// A filtered page with one visible section can highlight that exact destination.
    pub(super) fn sole_subsection(&self, page: usize) -> Option<&'static str> {
        let mut visible = page_subsections(page)
            .iter()
            .filter(|group| self.sections.contains(&group.id));
        let first = visible.next()?;
        visible.next().is_none().then_some(first.id)
    }
}

#[cfg(test)]
mod tests {
    use super::{DisplaySetting, SettingsSearch, ai_settings::Section, english};

    #[test]
    fn test_should_match_groups_and_individual_controls_in_both_languages() {
        for query in ["appearance", "外观"] {
            let matches = SettingsSearch::new(query);
            assert_eq!(matches.sections, ["appearance"]);
            assert_eq!(
                matches.display,
                [
                    DisplaySetting::Theme,
                    DisplaySetting::Motion,
                    DisplaySetting::Language,
                ]
            );
        }
        for query in ["  ROW height ", "表格行高", "editor compact"] {
            let matches = SettingsSearch::new(query);
            assert_eq!(matches.sections, ["editor"]);
            assert_eq!(matches.sole_subsection(0), Some("editor"));
            assert_eq!(matches.display, [DisplaySetting::RowHeight]);
        }
        for (field, _, _) in DisplaySetting::ALL {
            for query in [field.title(), english(field.title())] {
                assert!(
                    SettingsSearch::new(query).display.contains(&field),
                    "{query}"
                );
            }
        }
        for query in [
            "permission",
            "AI 权限",
            "工具与权限",
            "Tools and Permissions",
        ] {
            assert_eq!(SettingsSearch::new(query).ai, [Section::Tools]);
        }
        for (query, destination) in [
            ("agent.auto_compact.threshold", Section::Context),
            ("agent.thread_summary_model", Section::Context),
            ("标题模型", Section::Context),
            ("自动压缩", Section::Context),
            ("agent.message_editor_min_lines", Section::Panel),
            ("agent.threads_sidebar.position", Section::Panel),
            ("agent.threads_sidebar.default_width", Section::Panel),
            ("agent.default_height", Section::Panel),
            ("agent.play_sound_when_agent_done", Section::Panel),
            ("agent.dock", Section::General),
            ("agent.single_file_review", Section::Panel),
            ("AI 对话列表", Section::Panel),
            ("agent.inline_alternatives", Section::Inline),
            ("agent.inline_assistant_model", Section::Inline),
            ("AI 表结构", Section::Inline),
            ("agent.tool_permissions", Section::Tools),
            ("agent.instructions", Section::Instructions),
            ("agent.default_profile", Section::Profiles),
            ("agent.profiles", Section::Profiles),
            ("发送授权", Section::Sharing),
            ("agent.preview", Section::Sharing),
            ("agent.tool_permissions.query", Section::Tools),
            ("agent.tool_permissions.default", Section::Tools),
            ("agent.tool_permissions.skill", Section::Tools),
            ("agent.use_modifier_to_send", Section::General),
        ] {
            assert_eq!(SettingsSearch::new(query).ai, [destination], "{query}");
        }
        assert_eq!(SettingsSearch::new("no_such_item").active_page(0), None);
        assert_eq!(SettingsSearch::new("").active_page(3), Some(3));
        assert_eq!(SettingsSearch::new("").sole_subsection(0), None);
    }
}
