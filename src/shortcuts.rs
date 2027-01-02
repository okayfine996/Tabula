//! Settings, displayed shortcut hints, and GPUI bindings share this registry.
use std::{
    any::TypeId,
    collections::{BTreeMap, HashSet},
    rc::Rc,
};

use gpui_kit::{
    Action, App, Context, FocusHandle, Global, KeyBinding, KeyBindingContextPredicate, Keystroke,
    OperatingSystem, Subscription, Window,
};

use crate::{
    i18n::{by_locale, tf, tr},
    ui,
};

/// The key context around everything in the main window.
pub const WORKSPACE_CONTEXT: &str = "TabulaWorkspace";
/// The key context around a tool, beside the queries or in its own window.
pub const TOOL_CONTEXT: &str = "TabulaStudio";
const ESCAPE: &str = "escape";

pub type Overrides = BTreeMap<String, String>;

/// A binding stores a name only. Resolve it against the current local library on use.
#[derive(Clone, Debug, PartialEq, gpui_kit::Action)]
#[action(no_json)]
pub(crate) struct PrefillPrompt(pub(crate) String);

#[derive(Default)]
struct Installed {
    global: Overrides,
    prompts: Overrides,
}
impl Global for Installed {}

/// The interceptor must stop as soon as this control loses focus.
#[derive(Debug)]
pub(crate) struct Recording {
    _keys: Subscription,
    _blur: Subscription,
}

pub(crate) fn record<T: 'static>(
    focus: &FocusHandle,
    w: &mut Window,
    cx: &mut Context<T>,
    accept: impl Fn(&mut T, String, &mut Context<T>) + 'static,
    cancel: fn(&mut T),
) -> Recording {
    w.focus(focus, cx);
    let window = w.window_handle();
    let owner = cx.weak_entity();
    let active = focus.clone();
    let keys = cx.intercept_keystrokes(move |event, w, cx| {
        if w.window_handle() != window || !active.is_focused(w) {
            return;
        }
        let _ = owner.update(cx, |s, cx| {
            cx.stop_propagation();
            w.prevent_default();
            let key = &event.keystroke;
            if key.is_modifier_key() {
                return;
            }
            if key.key == "escape" {
                cancel(s);
            } else {
                accept(s, key.unparse(OperatingSystem::Mac), cx);
            }
            cx.notify();
        });
    });
    let blur = cx.on_blur(focus, w, move |s, _, cx| {
        cancel(s);
        cx.notify();
    });
    Recording {
        _keys: keys,
        _blur: blur,
    }
}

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
        "focus_agent_threads",
        "聚焦 Agent 对话列表",
        FocusAgentThreads,
        "cmd-alt-;",
        "ctrl-alt-;"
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
        display_key(key, os)
    }
}

pub(crate) fn display_key(key: &str, os: OperatingSystem) -> String {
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

fn parse(key: &str) -> Result<Keystroke, String> {
    // Settings always spell the platform modifier as 'cmd', even if recorded
    // on Windows or Linux. No multi-stroke or unmodified text bindings.
    let unsupported = || tr("请使用组合键或 F1 到 F24 功能键").to_owned();
    if key.len() > 64 || key.split_whitespace().count() != 1 || key.trim() != key {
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
    validate_all(overrides, &Overrides::new())
}

fn validate_all(overrides: &Overrides, prompts: &Overrides) -> Result<(), String> {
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
    if prompts.len() > 64 {
        return Err(by_locale(
            "最多为 64 个助手操作设置快捷键",
            "Assign shortcuts to at most 64 assistant actions.",
        )
        .into());
    }
    for (name, key) in prompts {
        let normalized = parse(key)?.unparse(OperatingSystem::Mac);
        if let Some(previous) = used.insert(normalized, name.as_str()) {
            return Err(tf!(
                "「{name}」与「{previous}」的快捷键冲突",
                "“{name}” and “{previous}” have the same shortcut."
            ));
        }
    }
    Ok(())
}

pub(crate) fn validate_global(overrides: &Overrides, cx: &App) -> Result<(), String> {
    match cx.try_global::<Installed>() {
        Some(installed) => validate_all(overrides, &installed.prompts),
        None => validate(overrides),
    }
}

pub(crate) fn validate_prompts(prompts: &Overrides, cx: &App) -> Result<(), String> {
    match cx.try_global::<Installed>() {
        Some(installed) => validate_all(&installed.global, prompts),
        None => validate_all(&Overrides::new(), prompts),
    }
}

/// Install SQL-only bindings without replacing unrelated editor or plugin commands.
pub(crate) fn install_prompts(prompts: &Overrides, cx: &mut App) -> anyhow::Result<()> {
    validate_prompts(prompts, cx).map_err(anyhow::Error::msg)?;
    if cx.default_global::<Installed>().prompts == *prompts {
        return Ok(());
    }
    let editor: Rc<KeyBindingContextPredicate> =
        KeyBindingContextPredicate::parse("TabulaSqlEditor")?.into();
    let mut bindings = Vec::with_capacity(prompts.len());
    for (name, key) in prompts {
        bindings.push(KeyBinding::load(
            key,
            Box::new(PrefillPrompt(name.clone())),
            Some(editor.clone()),
            false,
            None,
            cx,
        )?);
    }
    replace(
        &HashSet::from([TypeId::of::<PrefillPrompt>()]),
        bindings,
        cx,
    );
    cx.default_global::<Installed>().prompts.clone_from(prompts);
    Ok(())
}

/// Replace only the global Tabula shortcuts. Keep GPUI Kit editor bindings,
/// component contexts and any plugin keymaps registered since startup.
pub fn install(overrides: &Overrides, cx: &mut App) -> anyhow::Result<()> {
    validate_global(overrides, cx).map_err(anyhow::Error::msg)?;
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
            // On macOS the SQL editor uses Ctrl-Enter for inline assistance. A global
            // execution fallback would win over the editor's scoped key binding.
            if cx.platform_info().os == OperatingSystem::Mac
                && entry.id == "execute_query"
                && key == "ctrl-enter"
                && !overrides.contains_key(entry.id)
            {
                continue;
            }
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
    replace(&ours, bindings, cx);
    cx.default_global::<Installed>()
        .global
        .clone_from(overrides);
    #[cfg(target_os = "macos")]
    crate::app_menu::refresh(cx);
    Ok(())
}

fn replace(ours: &HashSet<TypeId>, bindings: Vec<KeyBinding>, cx: &mut App) {
    let inherited = cx
        .key_bindings()
        .borrow()
        .bindings()
        .filter(|b| !ours.contains(&b.action().as_any().type_id()))
        .cloned()
        .collect::<Vec<_>>();
    cx.clear_key_bindings();
    cx.bind_keys(inherited.into_iter().chain(bindings));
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
            "cmd-alt-;",
            "ctrl-alt-;",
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
        assert_eq!(SHORTCUTS.len(), 29);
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
