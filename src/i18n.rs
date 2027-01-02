//! Bilingual interface (`zh-CN` / `en-US`).
//!
//! The sources are written in Chinese. [`tr`] looks a fixed text up in `i18n/en-US.json`, and
//! [`tf!`] takes both templates so that the compiler checks the placeholders of each. Text that
//! is stored, compared or sent to a server stays in Chinese and is translated when it is shown.
//! Native menus use title case in English, so they have their own keys in [`menu`].
use std::{
    collections::HashMap,
    fmt::Display,
    sync::{
        LazyLock,
        atomic::{AtomicU8, Ordering},
    },
};

use gpui_kit::component::set_locale;
use serde::{Deserialize, Serialize};

/// Supported interface languages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Locale {
    #[default]
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en-US")]
    EnUs,
}

impl Locale {
    pub const ALL: [Self; 2] = [Self::ZhCn, Self::EnUs];

    /// Native display name shown in the language selector.
    pub const fn label(self) -> &'static str {
        match self {
            Self::ZhCn => "简体中文",
            Self::EnUs => "English",
        }
    }

    /// The language of the system, for a user who has not chosen one.
    pub fn of_system() -> Self {
        Self::from_tag(sys_locale::get_locale().as_deref())
    }

    fn from_tag(tag: Option<&str>) -> Self {
        let language = tag.and_then(|tag| tag.split(['-', '_']).next());
        if language.is_some_and(|language| language.eq_ignore_ascii_case("zh")) {
            Self::ZhCn
        } else {
            Self::EnUs
        }
    }

    const fn as_u8(self) -> u8 {
        match self {
            Self::ZhCn => 0,
            Self::EnUs => 1,
        }
    }

    #[cfg(not(test))]
    const fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::EnUs,
            _ => Self::ZhCn,
        }
    }
}

static CURRENT_LOCALE: AtomicU8 = AtomicU8::new(0);

/// Chinese source text to English. A test guards that the embedded file parses.
static ENGLISH: LazyLock<HashMap<String, String>> =
    LazyLock::new(|| serde_json::from_str(include_str!("i18n/en-US.json")).unwrap_or_default());

/// Translates a text written in Chinese, and returns it unchanged when it has no entry.
pub fn tr(text: &str) -> &str {
    match current() {
        Locale::ZhCn => text,
        Locale::EnUs => english(text),
    }
}

/// Looks up a search term in English without changing the application's locale.
pub(crate) fn english(text: &str) -> &str {
    ENGLISH.get(text).map_or(text, String::as_str)
}

/// Picks a value by locale, for what is not a sentence: a width, a plural heading, a separator.
pub fn by_locale<T>(zh: T, en: T) -> T {
    match current() {
        Locale::ZhCn => zh,
        Locale::EnUs => en,
    }
}

/// Choose the noun for an English count.
pub(crate) fn english_unit(count: usize, one: &'static str, many: &'static str) -> &'static str {
    if count == 1 { one } else { many }
}

/// Short description shared by SQL hover cards and the structure inspector.
pub(crate) fn schema_counts(columns: usize, indexes: usize, keys: usize) -> String {
    let column_unit = english_unit(columns, "column", "columns");
    let index_unit = english_unit(indexes, "index", "indexes");
    let key_unit = english_unit(keys, "foreign key", "foreign keys");
    tf!(
        "{} 个字段 · {} 个索引 · {} 个外键",
        "{} {column_unit} · {} {index_unit} · {} {key_unit}",
        count_text(columns),
        count_text(indexes),
        count_text(keys),
    )
}

/// Writes a whole count with a comma between each three digits, which both languages use.
pub fn count_text(count: impl Display) -> String {
    let digits = count.to_string();
    let mut text = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// A number of rows, as the choices of a row limit show it.
pub fn rows_text(count: impl Display) -> String {
    tf!("{} 行", "{} rows", count_text(count))
}

/// The text between the items of a list inside a sentence.
pub fn list_separator() -> &'static str {
    by_locale("、", ", ")
}

/// Whether a status message reports a problem, in either language. It only selects a color or a
/// heading, so a wrong answer does not hide the message.
pub fn reads_as_failure(message: &str) -> bool {
    const CHINESE: [&str; 6] = ["失败", "无效", "未粘贴", "中止", "无法", "错误"];
    const ENGLISH: [&str; 9] = [
        "fail",
        "could not",
        "cannot",
        "invalid",
        "not valid",
        "aborted",
        "error",
        "wrong",
        "not pasted",
    ];
    let lower = message.to_lowercase();
    CHINESE
        .iter()
        .chain(&ENGLISH)
        .any(|term| lower.contains(term))
}

/// Formats the first template in Chinese and the second in English, with the same arguments.
macro_rules! tf {
    ($zh:literal, $en:literal $(, $($args:tt)*)?) => {
        match $crate::i18n::current() {
            $crate::i18n::Locale::ZhCn => format!($zh $(, $($args)*)?),
            $crate::i18n::Locale::EnUs => format!($en $(, $($args)*)?),
        }
    };
}
pub(crate) use tf;

#[cfg(test)]
thread_local! {
    static TEST_LOCALE: std::cell::Cell<Locale> = const { std::cell::Cell::new(Locale::ZhCn) };
}

/// Returns the locale of this thread, so that tests in parallel do not affect each other.
#[cfg(test)]
pub fn current() -> Locale {
    TEST_LOCALE.get()
}

/// Returns the active interface locale.
#[cfg(not(test))]
pub fn current() -> Locale {
    Locale::from_u8(CURRENT_LOCALE.load(Ordering::Relaxed))
}

/// Updates the active interface locale, including the texts of the component library.
pub fn set_current(locale: Locale) {
    #[cfg(test)]
    TEST_LOCALE.set(locale);
    CURRENT_LOCALE.store(locale.as_u8(), Ordering::Relaxed);
    set_locale(match locale {
        Locale::ZhCn => "zh-CN",
        Locale::EnUs => "en",
    });
    crate::diagnostics::refresh_metadata();
}

/// Looks up a native menu title for `key`, falling back to `key` when unknown.
#[cfg(any(test, target_os = "macos"))]
pub fn menu(locale: Locale, key: &'static str) -> &'static str {
    match locale {
        Locale::ZhCn => match key {
            "menu.file" => "文件",
            "menu.edit" => "编辑",
            "menu.connection" => "连接",
            "menu.query" => "查询",
            "menu.tools" => "工具",
            "menu.view" => "显示",
            "menu.window" => "窗口",
            "menu.settings" => "设置…",
            "menu.services" => "服务",
            "menu.hide" => "隐藏 Tabula",
            "menu.hide_others" => "隐藏其他",
            "menu.show_all" => "全部显示",
            "menu.quit" => "退出 Tabula",
            "menu.about" => "关于 Tabula",
            "menu.check_updates" => "检查更新…",
            "menu.help" => "帮助",
            "menu.guide" => "使用指南",
            "menu.report_issue" => "反馈问题…",
            "menu.open_logs" => "打开日志文件夹",
            "menu.new_connection" => "新建连接…",
            "menu.new_query" => "新建查询",
            "menu.new_agent" => "新建 Agent 对话",
            "menu.open_script" => "打开 SQL 脚本…",
            "menu.save_or_commit" => "保存脚本或预览修改…",
            "menu.close_tab" => "关闭标签",
            "menu.reopen_query" => "重新打开已关闭的查询",
            "menu.undo" => "撤销",
            "menu.redo" => "重做",
            "menu.cut" => "剪切",
            "menu.copy" => "复制",
            "menu.paste" => "粘贴",
            "menu.select_all" => "全选",
            "menu.find" => "查找",
            "menu.run_current" => "执行当前语句或选区",
            "menu.run_all" => "执行全部语句",
            "menu.stop" => "停止执行",
            "menu.refresh" => "刷新",
            "menu.command_palette" => "命令面板",
            "menu.search_objects" => "搜索数据库对象",
            "menu.focus_mode" => "专注模式",
            "menu.toggle_sidebar" => "切换侧栏",
            "menu.toggle_inspector" => "切换单元格检查器",
            "menu.toggle_query_log" => "切换查询日志",
            "menu.fullscreen" => "切换全屏幕",
            "menu.minimize" => "最小化",
            "menu.zoom" => "缩放",
            _ => key,
        },
        Locale::EnUs => match key {
            "menu.file" => "File",
            "menu.edit" => "Edit",
            "menu.connection" => "Connection",
            "menu.query" => "Query",
            "menu.tools" => "Tools",
            "menu.view" => "View",
            "menu.window" => "Window",
            "menu.settings" => "Settings…",
            "menu.services" => "Services",
            "menu.hide" => "Hide Tabula",
            "menu.hide_others" => "Hide Others",
            "menu.show_all" => "Show All",
            "menu.quit" => "Quit Tabula",
            "menu.about" => "About Tabula",
            "menu.check_updates" => "Check for Updates…",
            "menu.help" => "Help",
            "menu.guide" => "User Guide",
            "menu.report_issue" => "Report an Issue…",
            "menu.open_logs" => "Open Log Folder",
            "menu.new_connection" => "New Connection…",
            "menu.new_query" => "New Query",
            "menu.new_agent" => "New Agent Conversation",
            "menu.open_script" => "Open SQL Script…",
            "menu.save_or_commit" => "Save Script or Preview Changes…",
            "menu.close_tab" => "Close Tab",
            "menu.reopen_query" => "Reopen Closed Query",
            "menu.undo" => "Undo",
            "menu.redo" => "Redo",
            "menu.cut" => "Cut",
            "menu.copy" => "Copy",
            "menu.paste" => "Paste",
            "menu.select_all" => "Select All",
            "menu.find" => "Find",
            "menu.run_current" => "Run Statement or Selection",
            "menu.run_all" => "Run All Statements",
            "menu.stop" => "Stop Execution",
            "menu.refresh" => "Refresh",
            "menu.command_palette" => "Command Palette",
            "menu.search_objects" => "Search Database Objects",
            "menu.focus_mode" => "Focus Mode",
            "menu.toggle_sidebar" => "Toggle Sidebar",
            "menu.toggle_inspector" => "Toggle Cell Inspector",
            "menu.toggle_query_log" => "Toggle Query Log",
            "menu.fullscreen" => "Toggle Full Screen",
            "menu.minimize" => "Minimize",
            "menu.zoom" => "Zoom",
            _ => key,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::{fs::File, io::Read as _, path::Path};

    use regex::Regex;

    use super::*;

    #[test]
    fn test_should_roundtrip_locale_and_translate_keys() -> anyhow::Result<()> {
        let zh = serde_json::to_string(&Locale::ZhCn)?;
        let en = serde_json::to_string(&Locale::EnUs)?;
        assert_eq!(zh, "\"zh-CN\"");
        assert_eq!(en, "\"en-US\"");
        assert_eq!(serde_json::from_str::<Locale>(&zh)?, Locale::ZhCn);
        assert_eq!(serde_json::from_str::<Locale>(&en)?, Locale::EnUs);

        assert_eq!(menu(Locale::ZhCn, "menu.connection"), "连接");
        assert_eq!(menu(Locale::EnUs, "menu.connection"), "Connection");
        assert_eq!(menu(Locale::EnUs, "unknown.key"), "unknown.key");

        let previous = current();
        set_current(Locale::EnUs);
        assert_eq!(current(), Locale::EnUs);
        set_current(previous);
        Ok(())
    }

    /// Sources with interface text. The synthesis module also generates sample names and addresses.
    #[expect(
        clippy::disallowed_types,
        reason = "the test reads its own sources synchronously"
    )]
    fn sources(folder: &Path, found: &mut Vec<String>) -> anyhow::Result<()> {
        for entry in folder.read_dir()? {
            let path = entry?.path();
            if path.is_dir() {
                if !path.ends_with("tests") {
                    sources(&path, found)?;
                }
            } else if path.extension().is_some_and(|e| e == "rs")
                && ![
                    "src/i18n.rs",
                    "regression.rs",
                    "synthesis.rs",
                    "checks.rs",
                    "tests.rs",
                ]
                .iter()
                .any(|skipped| path.ends_with(skipped))
            {
                let mut text = String::new();
                File::open(&path)?.read_to_string(&mut text)?;
                found.push(text);
            }
        }
        Ok(())
    }

    /// Text as the compiler reads it: line continuations and simple escapes resolved.
    fn literal(source: &str) -> anyhow::Result<String> {
        let joined = Regex::new(r"\\\n\s*")?.replace_all(source, "").into_owned();
        Ok(joined
            .replace("\\n", "\n")
            .replace("\\\"", "\"")
            .replace("\\\\", "\\"))
    }

    #[test]
    fn test_should_have_english_for_every_translated_text() -> anyhow::Result<()> {
        assert!(ENGLISH.len() > 4000, "the English table did not load");
        let han = Regex::new(r"\p{Han}")?;
        for (source, english) in ENGLISH.iter() {
            assert!(!english.is_empty(), "no English for {source}");
            let own_name = source == "语言 / Language";
            assert!(own_name || !han.is_match(english), "{english}");
        }
        let mut files = Vec::new();
        sources(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        )?;
        let text = Regex::new(r#"\btr\(\s*"((?:[^"\\]|\\[\s\S])*)",?\s*\)"#)?;
        // These macros take a Chinese text only through `tr` or `tf!`.
        let bare = Regex::new(
            r#"\b(?:format|bail|anyhow)!\(\s*"(?:[^"\\]|\\[\s\S])*\p{Han}|\.context\(\s*"[^"]*\p{Han}"#,
        )?;
        let mut missing = Vec::new();
        for file in &files {
            let code = file.split("#[cfg(test)]\nmod tests").next().unwrap_or(file);
            for found in text.captures_iter(code) {
                let key = literal(&found[1])?;
                if han.is_match(&key) && !ENGLISH.contains_key(&key) {
                    missing.push(key);
                }
            }
            missing.extend(
                bare.find_iter(code)
                    .map(|m| m.as_str().to_owned())
                    .filter(|m| !m.contains("SELECT")),
            );
        }
        assert!(missing.is_empty(), "{missing:#?}");
        Ok(())
    }

    #[test]
    fn test_should_group_the_digits_of_a_count() {
        for (count, text) in [
            (0_u64, "0"),
            (999, "999"),
            (1_000, "1,000"),
            (10_050, "10,050"),
            (100_000, "100,000"),
            (1_234_567, "1,234,567"),
        ] {
            assert_eq!(count_text(count), text);
        }
    }

    #[test]
    fn test_should_follow_the_language_of_the_system() {
        for tag in ["zh-Hans-CN", "zh_TW.UTF-8", "ZH"] {
            assert_eq!(Locale::from_tag(Some(tag)), Locale::ZhCn, "{tag}");
        }
        for tag in [Some("en-GB"), Some("de"), Some("C"), Some(""), None] {
            assert_eq!(Locale::from_tag(tag), Locale::EnUs, "{tag:?}");
        }
    }

    #[test]
    fn test_should_switch_text_and_templates_with_the_locale() {
        let count = 3;
        assert_eq!(
            (tr("取消"), tf!("{count} 行", "{count} rows")),
            ("取消", "3 行".into())
        );
        set_current(Locale::EnUs);
        assert_eq!(
            (tr("取消"), tf!("{count} 行", "{count} rows")),
            ("Cancel", "3 rows".into())
        );
        assert_eq!(tr("orders"), "orders");
        set_current(Locale::ZhCn);
        assert!(reads_as_failure("连接失败 · x") && reads_as_failure("Could not connect"));
        assert!(!reads_as_failure("已导出") && !reads_as_failure("Exported"));
    }
}
