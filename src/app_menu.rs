//! The application menu uses the same GPUI actions as the toolbar and keymap.
use gpui_kit::{
    App, KeyBinding, Menu, MenuItem as Item, OsAction, SystemMenuType, component::input,
};

use crate::ui;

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
        Menu::new(label("menu.file")).items([
            Item::action(label("menu.new_connection"), ui::NewConnection),
            Item::action(label("menu.new_query"), ui::NewQuery),
            Item::action(label("menu.new_agent"), ui::NewAgent),
            Item::action(label("menu.open_script"), ui::OpenScript),
            Item::action(label("menu.save_or_commit"), ui::CommitGridChanges),
            Item::separator(),
            Item::action(label("menu.close_tab"), ui::CloseQueryTab),
            Item::action(label("menu.reopen_query"), ui::ReopenQuery),
        ]),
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
        ]),
        Menu::new(label("menu.connection")).items([
            Item::action(label("menu.new_connection"), ui::NewConnection),
            Item::action(label("menu.refresh"), ui::RefreshObjects),
        ]),
        Menu::new(label("menu.query")).items([
            Item::action(label("menu.run_current"), ui::ExecuteQuery),
            Item::action(label("menu.run_all"), ui::ExecuteAllQuery),
            Item::action(label("menu.stop"), ui::StopQuery),
            Item::separator(),
            Item::action(label("menu.refresh"), ui::RefreshObjects),
        ]),
        Menu::new(label("menu.tools")).items([
            Item::action(label("menu.command_palette"), ui::ToggleCommandPalette),
            Item::action(label("menu.search_objects"), ui::SearchObjects),
            Item::separator(),
            Item::action(label("menu.settings"), ui::OpenPreferences),
        ]),
        Menu::new(label("menu.view")).items([
            Item::action(label("menu.command_palette"), ui::ToggleCommandPalette),
            Item::action(label("menu.search_objects"), ui::SearchObjects),
            Item::separator(),
            Item::action(label("menu.focus_mode"), ui::ToggleFocus),
            Item::action(label("menu.toggle_sidebar"), ui::ToggleSidebar),
            Item::action(label("menu.toggle_inspector"), ui::ToggleInspector),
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
