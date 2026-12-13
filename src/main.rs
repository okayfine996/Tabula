mod ai;
mod config;
use gpui_kit::{AppContext, KeyBinding, component::input::ShowCompletions};

mod db;
mod export;
mod import;
mod memory;
mod perf_harness;
mod plugin_api;
mod restore;
mod runtime;
mod sql_completion;
mod sql_highlighting;
mod startup_trace;
mod state;
mod ui;

fn main() {
    startup_trace::begin();
    gpui_kit::application().run(|cx| {
        gpui_kit::init(cx);
        let settings = config::settings::load();
        ui::initialize_theme(cx.window_appearance(), &settings);
        let loaded_overrides = settings.shortcut_overrides.clone();
        let overrides = if config::settings::valid_shortcut_overrides(&loaded_overrides) {
            loaded_overrides
        } else {
            std::collections::BTreeMap::new()
        };
        let mut used_shortcuts = std::collections::BTreeSet::new();
        let mut bindings = Vec::new();
        macro_rules! bind_shortcut {
            ($name:literal, $action:path, $($default:literal),+ $(,)?) => {
                if let Some(key) = overrides.get($name).filter(|key| {
                    config::settings::valid_shortcut_syntax(key)
                        && used_shortcuts.insert((*key).clone())
                }) {
                    bindings.push(KeyBinding::new(Box::leak(key.clone().into_boxed_str()), $action, None));
                } else {
                    $(bindings.push(KeyBinding::new($default, $action, None));)+
                }
            };
        }
        bind_shortcut!(
            "command_palette",
            ui::ToggleCommandPalette,
            "cmd-k",
            "ctrl-k"
        );
        bind_shortcut!("new_query", ui::NewQuery, "cmd-n", "ctrl-n");
        bind_shortcut!("close_tab", ui::CloseQueryTab, "cmd-w", "ctrl-w");
        bind_shortcut!("toggle_sidebar", ui::ToggleSidebar, "cmd-b", "ctrl-b");
        bind_shortcut!(
            "toggle_inspector",
            ui::ToggleInspector,
            "cmd-shift-i",
            "ctrl-shift-i"
        );
        bind_shortcut!("execute_query", ui::ExecuteQuery, "cmd-enter", "ctrl-enter");
        bind_shortcut!(
            "execute_all",
            ui::ExecuteAllQuery,
            "cmd-shift-enter",
            "ctrl-shift-enter"
        );
        bind_shortcut!("commit_grid", ui::CommitGridChanges, "cmd-s", "ctrl-s");
        bind_shortcut!(
            "refresh_objects",
            ui::RefreshObjects,
            "cmd-r",
            "ctrl-r",
            "f5"
        );
        bind_shortcut!("stop_query", ui::StopQuery, "cmd-.", "ctrl-.", "escape");
        bindings.push(KeyBinding::new("ctrl-space", ShowCompletions, None));
        cx.bind_keys(bindings);
        let window_options = gpui_kit::WindowOptions {
            window_bounds: Some(gpui_kit::WindowBounds::Windowed(
                gpui_kit::Bounds::centered(
                    None,
                    gpui_kit::size(gpui_kit::px(1200.), gpui_kit::px(800.)),
                    cx,
                ),
            )),
            window_min_size: Some(gpui_kit::size(gpui_kit::px(900.), gpui_kit::px(600.))),
            ..Default::default()
        };
        gpui_kit::open_window(window_options, cx, move |_, cx| {
            cx.new(|_| ui::Workspace::from_settings(settings))
        })
        .expect("failed to open Tabula window");
    });
}
