//! Settings, displayed shortcut hints, and GPUI bindings share this registry.
use std::{
    collections::{BTreeMap, HashSet},
    rc::Rc,
};

use gpui_kit::{Action, App, KeyBinding, KeyBindingContextPredicate, Keystroke, OperatingSystem};

use crate::{
    i18n::{tf, tr},
    ui,
};

/// The key context around everything in the main window.
pub const WORKSPACE_CONTEXT: &str = "TabulaWorkspace";
/// The key context around a tool, beside the queries or in its own window.
pub const TOOL_CONTEXT: &str = "TabulaStudio";
const ESCAPE: &str = "escape";

pub type Overrides = BTreeMap<String, String>;

pub struct Shortcut {
    pub id: &'static str,
    pub label: &'static str,
    defaults: &'static [&'static str],
    action: fn() -> Box<dyn Action>,
}

macro_rules! binding {
    ($id:literal, $label:literal, $action:ident, $($key:literal),+) => {
        Shortcut { id: $id, label: $label, defaults: &[$($key),+], action: || Box::new(ui::$action) }
    };
}

pub const SHORTCUTS: &[Shortcut] = &[
    binding!(
        "command_palette",
        "命令面板",
        ToggleCommandPalette,
        "cmd-k",
        "ctrl-k",
        "cmd-shift-p",
        "ctrl-shift-p"
    ),
    binding!(
        "preferences",
        "打开设置",
        OpenPreferences,
        "cmd-,",
        "ctrl-,"
    ),
    binding!(
        "new_connection",
        "新建连接",
        NewConnection,
        "cmd-shift-n",
        "ctrl-shift-n"
    ),
    binding!(
        "show_outline",
        "查看 SQL 大纲",
        ShowOutline,
        "cmd-alt-o",
        "ctrl-alt-o"
    ),
    binding!(
        "show_problems",
        "查看诊断",
        ShowProblems,
        "cmd-shift-m",
        "ctrl-shift-m"
    ),
    binding!(
        "search_queries",
        "在打开的查询中查找",
        SearchQueries,
        "cmd-alt-f",
        "ctrl-alt-f"
    ),
    binding!(
        "toggle_log",
        "显示或隐藏查询日志",
        ToggleQueryLog,
        "cmd-shift-j",
        "ctrl-shift-j"
    ),
    binding!(
        "open_script",
        "打开 SQL 脚本",
        OpenScript,
        "cmd-o",
        "ctrl-o"
    ),
    binding!("new_query", "新建查询", NewQuery, "cmd-n", "ctrl-n"),
    binding!(
        "split_query",
        "向右新建查询",
        SplitQuery,
        "cmd-\\",
        "ctrl-\\"
    ),
    binding!("go_back", "后退", NavigateBack, "ctrl--", "ctrl-alt-left"),
    binding!(
        "go_forward",
        "前进",
        NavigateForward,
        "ctrl-shift--",
        "ctrl-alt-right"
    ),
    binding!(
        "toggle_history",
        "切换查询历史",
        ToggleHistory,
        "cmd-shift-y",
        "ctrl-shift-y"
    ),
    binding!("close_tab", "关闭标签", CloseQueryTab, "cmd-w", "ctrl-w"),
    binding!(
        "reopen_query",
        "重新打开已关闭的查询",
        ReopenQuery,
        "cmd-shift-t",
        "ctrl-shift-t"
    ),
    binding!(
        "search_objects",
        "搜索数据库对象",
        SearchObjects,
        "cmd-p",
        "ctrl-p"
    ),
    binding!(
        "focus_mode",
        "切换专注模式",
        ToggleFocus,
        "cmd-shift-1",
        "ctrl-shift-1"
    ),
    binding!(
        "toggle_sidebar",
        "显示或隐藏侧栏",
        ToggleSidebar,
        "cmd-b",
        "ctrl-b"
    ),
    binding!(
        "toggle_inspector",
        "显示或隐藏检查器",
        ToggleInspector,
        "cmd-shift-i",
        "ctrl-shift-i"
    ),
    binding!(
        "execute_query",
        "执行当前语句或选区",
        ExecuteQuery,
        "cmd-enter",
        "ctrl-enter"
    ),
    binding!(
        "execute_all",
        "执行全部语句",
        ExecuteAllQuery,
        "cmd-shift-enter",
        "ctrl-shift-enter"
    ),
    binding!(
        "edit_with_ai",
        "用 AI 编写或修改 SQL",
        EditWithAi,
        "cmd-i",
        "ctrl-i"
    ),
    binding!(
        "quote_sql_in_agent",
        "在 Agent 中引用 SQL",
        AddSqlToAgent,
        "cmd->",
        "ctrl->"
    ),
    binding!(
        "focus_agent",
        "在工作区和 Agent 之间切换",
        ToggleAgentFocus,
        "cmd-?",
        "ctrl-?"
    ),
    binding!(
        "new_agent",
        "新建 Agent 对话",
        NewAgent,
        "cmd-shift-a",
        "ctrl-shift-a"
    ),
    binding!(
        "commit_grid",
        "保存脚本或预览修改",
        CommitGridChanges,
        "cmd-s",
        "ctrl-s"
    ),
    binding!(
        "refresh_objects",
        "刷新数据库对象",
        RefreshObjects,
        "cmd-r",
        "ctrl-r",
        "f5"
    ),
    binding!(
        "stop_query",
        "停止查询",
        StopQuery,
        "cmd-.",
        "ctrl-.",
        "escape"
    ),
];

impl Shortcut {
    fn keys<'a>(&'a self, overrides: &'a Overrides) -> impl Iterator<Item = &'a str> {
        let custom = overrides.get(self.id);
        custom.map(String::as_str).into_iter().chain(
            self.defaults
                .iter()
                .copied()
                .filter(move |_| custom.is_none()),
        )
    }

    pub fn hint(&self, overrides: &Overrides, os: OperatingSystem) -> String {
        let primary = if os == OperatingSystem::Mac { 0 } else { 1 };
        let key = overrides
            .get(self.id)
            .map_or(self.defaults[primary], String::as_str);
        let label = Keystroke::parse_with_os(key, os)
            .map(|stroke| stroke.display(os).to_string())
            .unwrap_or_default();
        if os == OperatingSystem::Mac {
            label
                .replace("enter", "↵")
                .replace("space", tr("空格"))
                .replace("backspace", "⌫")
        } else {
            label.replace("enter", "Enter")
        }
    }
}

fn parse(key: &str) -> Result<Keystroke, String> {
    // Settings always spell the platform modifier as 'cmd', even if recorded
    // on Windows or Linux. No multi-stroke or unmodified text bindings.
    let unsupported = || tr("请使用组合键或 F1 到 F24 功能键").to_owned();
    if key.split_whitespace().count() != 1 || key.trim() != key {
        return Err(unsupported());
    }
    let stroke = Keystroke::parse_with_os(key, OperatingSystem::Mac).map_err(|_| unsupported())?;
    let name = stroke.key.as_str();
    let function_key = name
        .strip_prefix('f')
        .and_then(|n| n.parse::<u8>().ok())
        .is_some_and(|n| (1..=24).contains(&n));
    let m = stroke.modifiers;
    let valid_key = name.len() == 1 && name.is_ascii()
        || matches!(
            name,
            "space"
                | "enter"
                | "tab"
                | "backspace"
                | "delete"
                | "up"
                | "down"
                | "left"
                | "right"
                | "home"
                | "end"
                | "pageup"
                | "pagedown"
        );
    if !function_key && (!(m.platform || m.alt || m.control) || !valid_key) {
        return Err(unsupported());
    }
    Ok(stroke)
}

pub fn validate(overrides: &Overrides) -> Result<(), String> {
    if overrides
        .keys()
        .any(|key| !SHORTCUTS.iter().any(|entry| entry.id == key))
    {
        return Err(tr("快捷键配置包含未知操作").into());
    }
    let mut used = BTreeMap::new();
    for key in [
        "cmd-c",
        "ctrl-c",
        "cmd-v",
        "ctrl-v",
        "cmd-a",
        "ctrl-a",
        "cmd-x",
        "ctrl-x",
        "cmd-z",
        "ctrl-z",
        "ctrl-y",
        "cmd-shift-z",
        "ctrl-shift-z",
        "cmd-q",
        "cmd-h",
        "cmd-alt-h",
        "cmd-m",
        "cmd-ctrl-f",
        "ctrl-space",
        "cmd-f",
        "ctrl-f",
    ] {
        used.insert(key.to_owned(), tr("系统与编辑器"));
    }
    for entry in SHORTCUTS {
        for key in entry.keys(overrides) {
            if key == ESCAPE && entry.id == "stop_query" {
                continue;
            }
            let normalized = parse(key)?.unparse(OperatingSystem::Mac);
            if let Some(previous) = used.insert(normalized, tr(entry.label)) {
                return Err(tf!(
                    "「{}」与「{}」的快捷键冲突",
                    "\"{}\" and \"{}\" have the same shortcut",
                    tr(entry.label),
                    previous
                ));
            }
        }
    }
    Ok(())
}

/// Replace only the global Tabula shortcuts. Keep GPUI Kit editor bindings,
/// component contexts and any plugin keymaps registered since startup.
pub fn install(overrides: &Overrides, cx: &mut App) -> anyhow::Result<()> {
    validate(overrides).map_err(anyhow::Error::msg)?;
    // A binding without a context goes before the bindings of every component. That is right for a
    // key combination, but Escape has to close an open menu or picker first.
    let outermost: Rc<KeyBindingContextPredicate> =
        KeyBindingContextPredicate::parse(&format!("{WORKSPACE_CONTEXT} || {TOOL_CONTEXT}"))?
            .into();
    let mut ours = HashSet::new();
    let mut bindings = Vec::new();
    for entry in SHORTCUTS {
        ours.insert((entry.action)().as_any().type_id());
        for key in entry.keys(overrides) {
            bindings.push(KeyBinding::load(
                key,
                (entry.action)(),
                (key == ESCAPE).then(|| outermost.clone()),
                false,
                None,
                cx,
            )?);
        }
    }
    let inherited = cx
        .key_bindings()
        .borrow()
        .bindings()
        .filter(|b| !ours.contains(&b.action().as_any().type_id()))
        .cloned()
        .collect::<Vec<_>>();
    cx.clear_key_bindings();
    cx.bind_keys(inherited.into_iter().chain(bindings));
    #[cfg(target_os = "macos")]
    crate::app_menu::refresh(cx);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Overrides, SHORTCUTS, validate};
    #[test]
    fn actions_use_unique_keys_including_fallbacks() {
        assert!(validate(&Overrides::new()).is_ok());
        for candidate in [
            "cmd-k",
            "cmd-p",
            "ctrl-alt-f",
            "cmd-shift-m",
            "cmd-alt-o",
            "ctrl-s",
            "f5",
            "ctrl-space",
            "cmd-shift-enter",
            "cmd-?",
            "ctrl-?",
            "cmd->",
            "ctrl->",
            "cmd-shift-1",
            "ctrl-shift-1",
            "shift-ctrl-i",
            "cmd-c",
            "ctrl-shift-z",
        ] {
            let map = Overrides::from([("new_query".into(), candidate.into())]);
            assert!(validate(&map).is_err(), "{candidate}");
        }
        assert_eq!(SHORTCUTS.len(), 28);
    }
    #[test]
    fn never_capture_plain_typing_or_invalid_bindings() {
        for candidate in [
            "n",
            "shift-x",
            "cmd-n ctrl-x",
            "unknown-1",
            "escape",
            "cmd-malformed",
            "f90",
        ] {
            assert!(
                validate(&Overrides::from([("open_script".into(), candidate.into())])).is_err(),
                "{candidate}"
            );
        }
        for candidate in ["cmd-shift-o", "ctrl-alt-4", "f12"] {
            assert!(validate(&Overrides::from([("open_script".into(), candidate.into())])).is_ok());
        }
    }
}
