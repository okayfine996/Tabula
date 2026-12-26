//! Tabula is a native GPUI Kit desktop workspace for inspecting databases,
//! editing SQL and reviewing transactional changes before submission.
// Without this, Windows opens a console next to the window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::io;

use anyhow::Context as _;
use tracing::{error, info, warn};

use crate::i18n::tr;

mod ai;
#[cfg(target_os = "macos")]
mod app_menu;
mod config;
use gpui_kit::{
    App, AppContext, KeyBinding,
    component::input::{self, ShowCompletions},
};

mod db;
mod diagnostics;
#[cfg(target_os = "macos")]
mod dock_icon;
mod engine;
mod error_text;
mod export;
mod i18n;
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
mod update;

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

const HELP: &str = "\
Usage:
  tabula                                 Open the window
  tabula tabula://...                    Open a link to a database object
  tabula list-jobs                       List the saved jobs
  tabula run-job <name-or-id> [--allow-write]
                                         Run a job without a window
  tabula --version                       Print the version
  tabula --help                          Print this help";

fn run_cli(runtime: &runtime::AppRuntime, args: &[String]) -> Option<anyhow::Result<()>> {
    use std::io::Write;
    let first = args.first()?.as_str();
    let print = |text: &str| Some(writeln!(io::stdout(), "{text}").map_err(Into::into));
    if matches!(first, "list-jobs" | "run-job") {
        i18n::set_current(config::settings::load().locale);
    }
    match first {
        "--version" | "-V" => print(&format!("tabula {}", diagnostics::version())),
        "--help" | "-h" => print(HELP),
        "list-jobs" => Some((|| {
            let jobs = studio::jobs::library()?
                .load::<Vec<studio::jobs::Job>>()?
                .data;
            let mut out = io::stdout().lock();
            for job in &jobs {
                writeln!(out, "{}\t{}\t{}", job.id, job.name, job.schedule.label())?;
            }
            out.flush()?;
            Ok(())
        })()),
        "run-job" => Some((|| {
            diagnostics::record_breadcrumb(diagnostics::BreadcrumbKind::JobRunStarted);
            let key = args
                .iter()
                .skip(1)
                .find(|a| !a.starts_with("--"))
                .context(tr("用法: tabula run-job <name-or-id> [--allow-write]"))?;
            let allow_write = args.iter().any(|a| a == "--allow-write");
            let jobs = studio::jobs::library()?
                .load::<Vec<studio::jobs::Job>>()?
                .data;
            let job = studio::jobs::find_job(&jobs, key)?.clone();
            let all = config::connection::load_connections()?;
            let provider = std::sync::Arc::new(studio::jobs::HeadlessConnector {
                all,
                state: state::AppState::default(),
            });
            let hub = studio::jobs::Hub::default();
            let run = runtime.block_on(hub.run_once(job, provider, allow_write))?;
            let mut out = io::stdout().lock();
            writeln!(out, "{}", run.label())?;
            for event in &run.events {
                writeln!(
                    out,
                    "  [{}] #{} {} ({} ms) {}",
                    if event.ok { "OK" } else { "ERR" },
                    event.step,
                    event.title,
                    event.elapsed_ms,
                    event.note
                )?;
            }
            out.flush()?;
            anyhow::ensure!(run.ok, tr("任务执行未全部成功"));
            Ok(())
        })()),
        _ => None,
    }
}

/// Shortcuts that belong to one part of the window and cannot be changed by the user.
fn bind_workspace_keys(cx: &mut App) {
    ui::bind_agent_keys(cx);
    cx.bind_keys([
        KeyBinding::new("ctrl-space", ShowCompletions, None),
        KeyBinding::new(
            "f12",
            input::GoToDefinition,
            Some(shortcuts::WORKSPACE_CONTEXT),
        ),
        KeyBinding::new(
            "ctrl-tab",
            ui::NextDocument,
            Some(shortcuts::WORKSPACE_CONTEXT),
        ),
        KeyBinding::new(
            "ctrl-shift-tab",
            ui::PreviousDocument,
            Some(shortcuts::WORKSPACE_CONTEXT),
        ),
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
        KeyBinding::new("cmd-f", ui::FindInGrid, Some("TabulaResultGrid")),
        KeyBinding::new("ctrl-f", ui::FindInGrid, Some("TabulaResultGrid")),
    ]);
}

fn should_attach_crash_handler(cli_args: &[String]) -> bool {
    !matches!(
        cli_args.first().map(String::as_str),
        Some("--version" | "-V" | "--help" | "-h" | "list-jobs")
    )
}

fn main() -> anyhow::Result<()> {
    if let Some(code) = diagnostics::maybe_run_crash_handler() {
        std::process::exit(code);
    }
    startup_trace::begin();
    let cli_args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(
        cli_args.first().map(String::as_str),
        Some("list-jobs" | "run-job")
    ) {
        diagnostics::set_mode("cli");
    }
    diagnostics::start_logging().context(tr("初始化本地日志失败"))?;
    let _crash_guard = if should_attach_crash_handler(&cli_args) {
        diagnostics::folder()
            .ok()
            .and_then(|dir| diagnostics::start_crash_handler(&dir))
    } else {
        None
    };
    diagnostics::report_panics();
    let _session_guard = if should_attach_crash_handler(&cli_args) {
        diagnostics::folder().ok().and_then(|dir| {
            diagnostics::SessionGuard::acquire(
                &dir,
                std::process::id(),
                &chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            )
            .ok()
        })
    } else {
        None
    };
    diagnostics::record_breadcrumb(diagnostics::BreadcrumbKind::AppStart);
    let runtime = runtime::AppRuntime::new()?;
    if let Some(result) = run_cli(&runtime, &cli_args) {
        return result;
    }
    info!(version = diagnostics::version(), "starting");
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
        #[cfg(target_os = "macos")]
        dock_icon::install();
        gpui_kit::init(cx);
        cx.set_quit_mode(gpui_kit::QuitMode::LastWindowClosed);
        let mut settings = config::settings::load();
        i18n::set_current(settings.locale);
        ui::initialize_theme(cx.window_appearance(), &mut settings, cx);
        #[cfg(target_os = "macos")]
        app_menu::init(cx);
        ui::init_help(cx);
        bind_workspace_keys(cx);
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
        let opening = gpui_kit::open_window(window_options, cx, move |window, cx| {
            cx.new(|cx| {
                ui::Workspace::listen_links(links, cx);
                ui::Workspace::report_at_start(window, cx);
                ui::Workspace::from_settings(settings, runtime, window, cx)
            })
        });
        cx.spawn(async move |cx| {
            if opening.await.is_err() {
                error!("无法打开 Tabula 主窗口");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
    Ok(())
}
