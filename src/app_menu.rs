//! The application menu uses the same GPUI actions as the toolbar and keymap.
use gpui_kit::{
    App, Global, KeyBinding, Menu, MenuItem as Item, OsAction, SystemMenuType, component::input,
};

use crate::{
    i18n::tr,
    ui::{self, ToolPage, ToolScope},
};

#[derive(Clone, Debug, PartialEq, gpui_kit::Action)]
#[action(no_json)]
pub(crate) struct OpenTool(pub(crate) ToolPage);

struct MenuConnection(ToolScope);
impl Global for MenuConnection {}

pub(crate) fn sync_connection(scope: ToolScope, cx: &mut App) {
    if cx.try_global::<MenuConnection>().map(|state| &state.0) != Some(&scope) {
        cx.set_global(MenuConnection(scope));
        refresh(cx);
    }
}

fn tool_item(page: ToolPage) -> Item {
    Item::action(page.info().0, OpenTool(page))
}

fn tools(scope: &ToolScope) -> Vec<Item> {
    let mut items = Vec::new();
    for section in scope.utilities() {
        if !items.is_empty() {
            items.push(Item::separator());
        }
        items.extend(section.into_iter().map(tool_item));
    }
    items.push(Item::separator());
    items.push(Item::action(tr("查询日志"), ui::ToggleQueryLog));
    items
}

gpui_kit::actions!([HideTabula, HideOthers, ShowAll, Minimize, Zoom, Fullscreen]);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-q", ui::QuitWorkspace, None),
        KeyBinding::new("cmd-h", HideTabula, None),
        KeyBinding::new("cmd-alt-h", HideOthers, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("cmd-ctrl-f", Fullscreen, None),
    ]);
    cx.on_action(|_: &HideTabula, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
}

/// Rebuild after a keymap or locale change so AppKit menus stay in sync.
pub fn refresh(cx: &App) {
    let locale = crate::i18n::current();
    let label = |key| crate::i18n::menu(locale, key);
    let scope = cx.try_global::<MenuConnection>().map(|state| &state.0);
    let mut query = vec![
        Item::action(label("menu.run_current"), ui::ExecuteQuery),
        Item::action(label("menu.run_all"), ui::ExecuteAllQuery),
        Item::action(label("menu.stop"), ui::StopQuery),
    ];
    let mut connection = vec![
        Item::action(label("menu.new_connection"), ui::NewConnection),
        Item::action(label("menu.refresh"), ui::RefreshObjects),
    ];
    let mut file = vec![
        Item::action(label("menu.new_connection"), ui::NewConnection),
        Item::action(label("menu.new_query"), ui::NewQuery),
        Item::action(tr("向右新建查询"), ui::SplitQuery),
        Item::action(label("menu.new_agent"), ui::NewAgent),
    ];
    if let Some(scope) = scope {
        file.push(Item::separator());
        file.extend(
            ToolPage::PRIMARY
                .into_iter()
                .map(|page| tool_item(page).disabled(!scope.allows(page))),
        );
        for page in scope.contextual() {
            let (items, base) = if matches!(
                page,
                ToolPage::Query | ToolPage::Refactor | ToolPage::Debugger | ToolPage::Mongo
            ) {
                (&mut query, 3)
            } else {
                (&mut connection, 2)
            };
            if items.len() == base {
                items.push(Item::separator());
            }
            items.push(tool_item(page));
        }
    }
    query.extend([
        Item::separator(),
        Item::action(tr("在 Agent 中引用 SQL"), ui::AddSqlToAgent)
            .disabled(!scope.is_some_and(ToolScope::has_connected_sql_editor)),
    ]);
    file.extend([
        Item::separator(),
        Item::action(label("menu.open_script"), ui::OpenScript),
        Item::action(label("menu.save_or_commit"), ui::CommitGridChanges),
        Item::separator(),
        Item::action(label("menu.close_tab"), ui::CloseQueryTab),
        Item::action(label("menu.reopen_query"), ui::ReopenQuery),
    ]);
    cx.set_menus([
        Menu::new("Tabula").items([
            Item::action(label("menu.about"), ui::ShowAbout),
            Item::action(label("menu.check_updates"), ui::CheckForUpdates),
            Item::separator(),
            Item::action(label("menu.settings"), ui::OpenPreferences),
            Item::separator(),
            Item::os_submenu(label("menu.services"), SystemMenuType::Services),
            Item::separator(),
            Item::action(label("menu.hide"), HideTabula),
            Item::action(label("menu.hide_others"), HideOthers),
            Item::action(label("menu.show_all"), ShowAll),
            Item::separator(),
            Item::action(label("menu.quit"), ui::QuitWorkspace),
        ]),
        Menu::new(label("menu.file")).items(file),
        Menu::new(label("menu.edit")).items([
            Item::os_action(label("menu.undo"), input::Undo, OsAction::Undo),
            Item::os_action(label("menu.redo"), input::Redo, OsAction::Redo),
            Item::separator(),
            Item::os_action(label("menu.cut"), input::Cut, OsAction::Cut),
            Item::os_action(label("menu.copy"), input::Copy, OsAction::Copy),
            Item::os_action(label("menu.paste"), input::Paste, OsAction::Paste),
            Item::os_action(
                label("menu.select_all"),
                input::SelectAll,
                OsAction::SelectAll,
            ),
            Item::separator(),
            Item::action(label("menu.find"), input::Search),
            Item::action(tr("在打开的查询中查找"), ui::SearchQueries),
        ]),
        Menu::new(label("menu.connection")).items(connection),
        Menu::new(label("menu.query")).items(query),
        Menu::new(label("menu.tools")).items(scope.map(tools).unwrap_or_default()),
        Menu::new(label("menu.view")).items([
            Item::action(label("menu.command_palette"), ui::ToggleCommandPalette),
            Item::action(label("menu.search_objects"), ui::SearchObjects),
            Item::separator(),
            Item::action(tr("后退"), ui::NavigateBack),
            Item::action(tr("前进"), ui::NavigateForward),
            Item::separator(),
            Item::action(label("menu.focus_mode"), ui::ToggleFocus),
            Item::action(label("menu.toggle_sidebar"), ui::ToggleSidebar),
            Item::action(tr("切换查询历史"), ui::ToggleHistory),
            Item::action(label("menu.toggle_inspector"), ui::ToggleInspector),
            Item::action(tr("在工作区和 Agent 之间切换"), ui::ToggleAgentFocus),
            Item::action(tr("聚焦 Agent 对话列表"), ui::FocusAgentThreads),
            Item::action(tr("查看 SQL 大纲"), ui::ShowOutline),
            Item::action(tr("查看诊断"), ui::ShowProblems),
            Item::action(label("menu.toggle_query_log"), ui::ToggleQueryLog),
            Item::separator(),
            Item::action(label("menu.fullscreen"), Fullscreen),
        ]),
        Menu::new(label("menu.window")).items([
            Item::action(label("menu.minimize"), Minimize),
            Item::action(label("menu.zoom"), Zoom),
        ]),
        Menu::new(label("menu.help")).items([
            Item::action(label("menu.guide"), ui::OpenGuide),
            Item::action(label("menu.report_issue"), ui::ReportIssue),
            Item::separator(),
            Item::action(label("menu.open_logs"), ui::OpenLogs),
        ]),
    ]);
}
