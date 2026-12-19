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

/// Rebuild after a keymap change so AppKit's key equivalents stay in sync.
pub fn refresh(cx: &App) {
    cx.set_menus([
        Menu::new("Tabula").items([
            Item::action("设置…", ui::OpenPreferences),
            Item::separator(),
            Item::os_submenu("服务", SystemMenuType::Services),
            Item::separator(),
            Item::action("隐藏 Tabula", HideTabula),
            Item::action("隐藏其他", HideOthers),
            Item::action("全部显示", ShowAll),
            Item::separator(),
            Item::action("退出 Tabula", ui::QuitWorkspace),
        ]),
        Menu::new("文件").items([
            Item::action("新建连接…", ui::NewConnection),
            Item::action("新建查询", ui::NewQuery),
            Item::action("打开 SQL 脚本…", ui::OpenScript),
            Item::action("保存脚本或预览修改…", ui::CommitGridChanges),
            Item::separator(),
            Item::action("关闭标签", ui::CloseQueryTab),
            Item::action("重新打开已关闭的查询", ui::ReopenQuery),
        ]),
        Menu::new("编辑").items([
            Item::os_action("撤销", input::Undo, OsAction::Undo),
            Item::os_action("重做", input::Redo, OsAction::Redo),
            Item::separator(),
            Item::os_action("剪切", input::Cut, OsAction::Cut),
            Item::os_action("复制", input::Copy, OsAction::Copy),
            Item::os_action("粘贴", input::Paste, OsAction::Paste),
            Item::os_action("全选", input::SelectAll, OsAction::SelectAll),
            Item::separator(),
            Item::action("查找", input::Search),
        ]),
        Menu::new("查询").items([
            Item::action("执行当前语句或选区", ui::ExecuteQuery),
            Item::action("执行全部语句", ui::ExecuteAllQuery),
            Item::action("停止执行", ui::StopQuery),
            Item::separator(),
            Item::action("刷新", ui::RefreshObjects),
        ]),
        Menu::new("显示").items([
            Item::action("命令面板", ui::ToggleCommandPalette),
            Item::action("搜索数据库对象", ui::SearchObjects),
            Item::separator(),
            Item::action("专注模式", ui::ToggleFocus),
            Item::action("切换侧栏", ui::ToggleSidebar),
            Item::action("切换单元格检查器", ui::ToggleInspector),
            Item::action("切换查询日志", ui::ToggleQueryLog),
            Item::separator(),
            Item::action("切换全屏幕", Fullscreen),
        ]),
        Menu::new("窗口").items([Item::action("最小化", Minimize), Item::action("缩放", Zoom)]),
    ]);
}
