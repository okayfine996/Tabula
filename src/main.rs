//! Tabula is a native GPUI Kit desktop workspace for inspecting databases,
//! editing SQL and reviewing transactional changes before submission.
#![forbid(unsafe_code)]

use std::io;

use anyhow::Context as _;
use tracing::{Level, error, warn};
use tracing_subscriber::{filter::Targets, fmt, layer::SubscriberExt, util::SubscriberInitExt};

mod ai;
#[cfg(target_os = "macos")]
mod app_menu;
mod config;
use gpui_kit::{
    AppContext, KeyBinding,
    component::input::{self, ShowCompletions},
};

mod db;
mod export;
mod import;
mod local_file;
mod perf_harness;
mod plugin_api;
mod restore;
mod runtime;
mod shortcuts;
mod sql_completion;
mod sql_highlighting;
mod startup_trace;
mod state;
mod studio;
mod ui;

struct TabulaAssets;

impl gpui_kit::AssetSource for TabulaAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        if path == "tabula-mark.svg" {
            return Ok(Some(std::borrow::Cow::Borrowed(include_bytes!(
                "../icons/mark.svg"
            ))));
        }
        gpui_kit::assets::AllAssets.load(path)
    }
    fn list(&self, path: &str) -> gpui_kit::Result<Vec<gpui_kit::SharedString>> {
        let mut assets = gpui_kit::assets::AllAssets.list(path)?;
        if "tabula-mark.svg".starts_with(path) {
            assets.push("tabula-mark.svg".into());
        }
        Ok(assets)
    }
}

fn setup_logging() -> anyhow::Result<()> {
    // Database clients can log statement text and values. Only accept our own events.
    let filter = Targets::new().with_target(env!("CARGO_CRATE_NAME"), Level::INFO);
    let layer = fmt::layer().with_writer(io::stderr).with_target(false);
    if cfg!(debug_assertions) {
        tracing_subscriber::registry()
            .with(filter)
            .with(layer.without_time())
            .try_init()?;
    } else {
        tracing_subscriber::registry()
            .with(filter)
            .with(layer.json())
            .try_init()?;
    }
    Ok(())
}

fn main() -> anyhow::Result<()> {
    startup_trace::begin();
    setup_logging().context("初始化本地日志失败")?;
    let runtime = runtime::AppRuntime::new()?;
    let app = gpui_kit::application().with_assets(TabulaAssets);
    let (sender, links) = async_channel::bounded(4);
    for arg in std::env::args_os().skip(1) {
        if let Some(link) = arg
            .to_str()
            .and_then(studio::collections::ObjectLink::parse)
        {
            let _ = sender.try_send(link);
        }
    }
    app.on_open_urls(move |urls| {
        if let Some(link) = urls
            .iter()
            .find_map(|s| studio::collections::ObjectLink::parse(s))
        {
            let _ = sender.try_send(link);
        }
    });
    app.run(move |cx| {
        gpui_kit::init(cx);
        cx.set_quit_mode(gpui_kit::QuitMode::LastWindowClosed);
        let mut settings = config::settings::load();
        ui::initialize_theme(cx.window_appearance(), &mut settings, cx);
        #[cfg(target_os = "macos")]
        app_menu::init(cx);
        cx.bind_keys([
            KeyBinding::new("ctrl-space", ShowCompletions, None),
            KeyBinding::new("tab", ui::EditNextCell, Some("TabulaCellInput")),
            KeyBinding::new("shift-tab", ui::EditPreviousCell, Some("TabulaCellInput")),
            KeyBinding::new("escape", ui::CancelGridEdit, Some("TabulaCellInput")),
            KeyBinding::new("cmd-a", input::SelectAll, Some("TabulaResultGrid")),
            KeyBinding::new("ctrl-a", input::SelectAll, Some("TabulaResultGrid")),
            KeyBinding::new("cmd-z", input::Undo, Some("TabulaResultGrid")),
            KeyBinding::new("ctrl-z", input::Undo, Some("TabulaResultGrid")),
            KeyBinding::new("cmd-shift-z", input::Redo, Some("TabulaResultGrid")),
            KeyBinding::new("ctrl-shift-z", input::Redo, Some("TabulaResultGrid")),
            KeyBinding::new("ctrl-y", input::Redo, Some("TabulaResultGrid")),
            KeyBinding::new("cmd-v", input::Paste, Some("TabulaResultGrid")),
            KeyBinding::new("ctrl-v", input::Paste, Some("TabulaResultGrid")),
            KeyBinding::new("cmd-c", input::Copy, Some("TabulaResultGrid")),
            KeyBinding::new("ctrl-c", input::Copy, Some("TabulaResultGrid")),
        ]);
        if shortcuts::install(&settings.shortcut_overrides, cx).is_err() {
            warn!("快捷键设置无法加载，正在恢复默认值");
            settings.shortcut_overrides.clear();
            if shortcuts::install(&settings.shortcut_overrides, cx).is_err() {
                error!("无法注册默认快捷键");
            }
        }
        let window_options = gpui_kit::WindowOptions {
            window_bounds: Some(gpui_kit::WindowBounds::Windowed(
                gpui_kit::Bounds::centered(
                    None,
                    gpui_kit::size(gpui_kit::px(1280.), gpui_kit::px(820.)),
                    cx,
                ),
            )),
            window_min_size: Some(gpui_kit::size(gpui_kit::px(900.), gpui_kit::px(600.))),
            titlebar: Some(gpui_kit::TitlebarOptions {
                title: Some("Tabula".into()),
                traffic_light_position: Some(gpui_kit::point(gpui_kit::px(14.), gpui_kit::px(16.))),
                ..gpui_kit::component::TitleBar::title_bar_options()
            }),
            ..gpui_kit::component::TitleBar::window_options()
        };
        if gpui_kit::open_window(window_options, cx, move |window, cx| {
            cx.new(|cx| {
                ui::Workspace::listen_links(links, cx);
                ui::Workspace::from_settings(settings, runtime, window, cx)
            })
        })
        .is_err()
        {
            error!("无法打开 Tabula 主窗口");
            cx.quit();
        }
    });
    Ok(())
}
