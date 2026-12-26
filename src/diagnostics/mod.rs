//! The local log, unified crash reports, out-of-process crash capture, and GitHub issue drafts.
//!
//! Everything stays on the user's computer until the user reviews a sanitized report and chooses
//! to open a GitHub issue. Reports hold no SQL, values, hosts, names, passwords, raw memory, or
//! local user paths: only events of this crate are logged, formatted panic messages are omitted,
//! and native `.dmp` files are deleted immediately after extracting ASLR-independent stack frames.
use std::{
    env,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
};

use anyhow::{Context as _, Result, ensure};
use parking_lot::Mutex;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use tracing::Level;
use tracing_subscriber::{
    Layer,
    filter::Targets,
    fmt::{MakeWriter, layer},
    layer::SubscriberExt,
    util::SubscriberInitExt,
};

use crate::{
    config::dirs::project_dirs,
    i18n::{Locale, tr},
    local_file::{ensure_folder, read_text, write_atomic},
    update::REPOSITORY,
};

mod breadcrumbs;
mod native;
mod panic;
mod report;
mod session;

pub use breadcrumbs::{BreadcrumbKind, EngineOp, EngineSlug, ViewArea, record_breadcrumb};
pub use native::{maybe_run_crash_handler, refresh_metadata, start_crash_handler};
pub use panic::{EnterRecoverable, RecoverableFuture, report_panics};
pub use session::SessionGuard;

/// The log moves to [`OLD_LOG`] when it reaches this size, so both take twice as much at most.
const LOG_LIMIT: u64 = 1024 * 1024;
const LOG: &str = "tabula.log";
const OLD_LOG: &str = "tabula.old.log";
const SEEN: &str = "crash-seen";
/// Safe cross-browser GitHub query-string limit; larger reports fall back to the clipboard.
pub const ISSUE_URL_BUDGET_BYTES: usize = 3500;

const MODE_GUI: u8 = 0;
const MODE_CLI: u8 = 1;
static RUN_MODE: AtomicU8 = AtomicU8::new(MODE_GUI);

/// Sets whether this process runs as the GUI app or a CLI subcommand.
pub fn set_mode(mode: &str) {
    let code = if mode == "cli" { MODE_CLI } else { MODE_GUI };
    RUN_MODE.store(code, Ordering::Relaxed);
}

pub(crate) fn current_mode() -> &'static str {
    match RUN_MODE.load(Ordering::Relaxed) {
        MODE_CLI => "cli",
        _ => "gui",
    }
}

pub(crate) fn current_locale_tag() -> &'static str {
    match crate::i18n::current() {
        Locale::ZhCn => "zh-CN",
        Locale::EnUs => "en-US",
    }
}

/// The version of this build, with the commit when the build named one.
pub fn version() -> String {
    let version = env!("CARGO_PKG_VERSION");
    match option_env!("TABULA_COMMIT").and_then(|commit| commit.get(..9)) {
        Some(commit) => format!("{version} ({commit})"),
        None => version.to_owned(),
    }
}

/// Canonical release target triple matching CI packaging and `scripts/symbolicate.py`.
pub fn target_triple() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "x86_64-apple-darwin"
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "x86_64-pc-windows-msvc"
    } else if cfg!(all(target_os = "windows", target_arch = "aarch64")) {
        "aarch64-pc-windows-msvc"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "x86_64-unknown-linux-gnu"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "aarch64-unknown-linux-gnu"
    } else {
        env::consts::OS
    }
}

/// Operating system label matching `.github/ISSUE_TEMPLATE/crash_report.yml` dropdown options.
pub fn platform_os_label() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "macOS (Apple Silicon)"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "macOS (Intel)"
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "Windows (x64)"
    } else if cfg!(all(target_os = "windows", target_arch = "aarch64")) {
        "Windows (ARM64)"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "Linux (x64)"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "Linux (ARM64)"
    } else {
        env::consts::OS
    }
}

/// What a bug report needs to know about the computer.
pub fn summary() -> String {
    format!(
        "Tabula {}\n{} {}\n{}",
        version(),
        env::consts::OS,
        env::consts::ARCH,
        if cfg!(debug_assertions) {
            "debug build"
        } else {
            "release build"
        }
    )
}

/// Where the log and the reports are.
pub fn folder() -> Result<PathBuf> {
    Ok(project_dirs()
        .context(tr("无法创建本地数据目录"))?
        .data_local_dir()
        .join("logs"))
}

/// Logs the events of this crate to stderr and to the log file.
pub fn start_logging() -> Result<()> {
    breadcrumbs::init_clock();
    // Database clients can log statement text and values. Only accept our own events.
    let filter = Targets::new().with_target(env!("CARGO_CRATE_NAME"), Level::INFO);
    let stderr = layer().with_writer(io::stderr).with_target(false);
    let stderr = if cfg!(debug_assertions) {
        stderr.without_time().boxed()
    } else {
        stderr.json().boxed()
    };
    // A full disk or a read-only home directory is no reason to refuse to start.
    let file = folder().and_then(|folder| LogFile::open(&folder, LOG_LIMIT));
    let problem = file.as_ref().err().map(|error| format!("{error:#}"));
    let file = file
        .ok()
        .map(|file| layer().with_ansi(false).with_writer(file));
    tracing_subscriber::registry()
        .with(filter)
        .with(stderr)
        .with(file)
        .try_init()?;
    if let Some(error) = problem {
        tracing::warn!(error, "the log file is not available");
    }
    Ok(())
}

/// A log file that starts again when it is full.
#[derive(Clone)]
struct LogFile(Arc<Mutex<OpenLog>>);

struct OpenLog {
    folder: PathBuf,
    #[expect(
        clippy::disallowed_types,
        reason = "events are written from any thread, also before the runtime starts"
    )]
    file: std::fs::File,
    size: u64,
    limit: u64,
}

impl LogFile {
    fn open(folder: &Path, limit: u64) -> Result<Self> {
        ensure_folder(folder)?;
        let (file, size) = append(&folder.join(LOG))?;
        Ok(Self(Arc::new(Mutex::new(OpenLog {
            folder: folder.to_owned(),
            file,
            size,
            limit,
        }))))
    }
}

#[expect(
    clippy::disallowed_types,
    reason = "events are written from any thread, also before the runtime starts"
)]
fn append(path: &Path) -> io::Result<(std::fs::File, u64)> {
    let file = std::fs::File::options()
        .create(true)
        .append(true)
        .open(path)?;
    let size = file.metadata()?.len();
    Ok((file, size))
}

impl Write for OpenLog {
    #[expect(
        clippy::disallowed_methods,
        reason = "events are written from any thread, also before the runtime starts"
    )]
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let added = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if self.size > 0 && self.size.saturating_add(added) > self.limit {
            let path = self.folder.join(LOG);
            std::fs::rename(&path, self.folder.join(OLD_LOG))?;
            (self.file, self.size) = append(&path)?;
        }
        self.file.write_all(bytes)?;
        self.size = self.size.saturating_add(added);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Write for LogFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.lock().flush()
    }
}

impl<'a> MakeWriter<'a> for LogFile {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Validates and reads a single crash report from the log folder (capped at 64 KiB).
pub fn read_crash_report(name: &str) -> Result<String> {
    read_crash_report_in(&folder()?, name)
}

fn read_crash_report_in(folder: &Path, name: &str) -> Result<String> {
    ensure!(is_valid_report_name(name), tr("崩溃报告文件名无效"));
    read_text(&folder.join(name), report::MAX_REPORT_BYTES)
}

fn is_valid_report_name(name: &str) -> bool {
    name.starts_with(report::CRASH_PREFIX)
        && name.ends_with(".txt")
        && name.len() <= report::MAX_NAME
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && !name.contains('\0')
}

/// Removes orphaned transient minidumps and synthesizes reports for stale unlocked session locks.
pub fn startup_sweep() -> Result<()> {
    startup_sweep_in(&folder()?)
}

fn startup_sweep_in(folder: &Path) -> Result<()> {
    native::sweep_pending_dumps(folder);
    let _ = session::check_stale_sessions(folder)?;
    Ok(())
}

/// The newest crash report that [`mark_crash_seen`] has not been told about. Deletes old reports.
pub fn unseen_crash() -> Result<Option<String>> {
    unseen_crash_in(&folder()?)
}

#[expect(
    clippy::disallowed_methods,
    reason = "runs on the blocking pool of the runtime"
)]
fn unseen_crash_in(folder: &Path) -> Result<Option<String>> {
    if !folder.try_exists()? {
        return Ok(None);
    }
    let mut reports = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        if let Ok(name) = entry?.file_name().into_string()
            && is_valid_report_name(&name)
        {
            reports.push(name);
        }
    }
    // The names start with the time.
    reports.sort_unstable();
    let old = reports.len().saturating_sub(report::MAX_REPORTS);
    for name in reports.drain(..old) {
        std::fs::remove_file(folder.join(name))?;
    }
    let seen = match std::fs::read_to_string(folder.join(SEEN)) {
        Ok(seen) => seen.trim().to_owned(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    Ok(reports.pop().filter(|name| *name > seen))
}

/// Stops [`unseen_crash`] from returning this report and those before it.
pub fn mark_crash_seen(name: &str) -> Result<()> {
    ensure!(is_valid_report_name(name), tr("崩溃报告文件名无效"));
    write_atomic(&folder()?.join(SEEN), name.as_bytes())
}

/// Pre-filled GitHub crash report URL plus optional clipboard payload when the URL exceeds budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueDraft {
    /// GitHub `issues/new` URL targeting `.github/ISSUE_TEMPLATE/crash_report.yml`.
    pub url: String,
    /// Full report text to copy to the clipboard before opening `url`, when over budget.
    pub clipboard_text: Option<String>,
}

/// Maps a canonical target triple to the matching `.github/ISSUE_TEMPLATE/crash_report.yml` label.
fn os_label_for_target(target: &str) -> &'static str {
    match target {
        "aarch64-apple-darwin" => "macOS (Apple Silicon)",
        "x86_64-apple-darwin" => "macOS (Intel)",
        "x86_64-pc-windows-msvc" => "Windows (x64)",
        "aarch64-pc-windows-msvc" => "Windows (ARM64)",
        "x86_64-unknown-linux-gnu" => "Linux (x64)",
        "aarch64-unknown-linux-gnu" => "Linux (ARM64)",
        _ => platform_os_label(),
    }
}

/// Builds a GitHub Issue draft URL for a sanitized `Format: 2` crash report.
pub fn issue_url_for_crash(report_text: &str) -> IssueDraft {
    let fingerprint = report::parse_header_field(report_text, "Fingerprint")
        .map(|v| report::sanitize_single_line(v, 16))
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "unknown".to_owned());
    let kind = report::parse_header_field(report_text, "Kind")
        .map(|v| report::sanitize_single_line(v, 24))
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "crash".to_owned());
    let ver = report::parse_header_field(report_text, "Version")
        .map(|v| report::sanitize_single_line(v, 48))
        .filter(|v| !v.is_empty())
        .unwrap_or_else(version);
    let target = report::parse_header_field(report_text, "Target")
        .map(|v| report::sanitize_single_line(v, 48))
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| target_triple().to_owned());
    let os = os_label_for_target(&target);
    let title = format!("[Crash][{fingerprint}] {kind} in {ver} ({target})");

    let build_url = |report_field: &str| {
        format!(
            "{REPOSITORY}/issues/new?template=crash_report.yml&title={}&os={}&version={}&\
             fingerprint={}&report={}",
            encode_query(&title),
            encode_query(os),
            encode_query(&ver),
            encode_query(&fingerprint),
            encode_query(report_field),
        )
    };

    let full_url = build_url(report_text);
    if full_url.len() <= ISSUE_URL_BUDGET_BYTES {
        IssueDraft {
            url: full_url,
            clipboard_text: None,
        }
    } else {
        let placeholder = tr("报告内容已复制到剪贴板，请直接粘贴到这里。");
        IssueDraft {
            url: build_url(placeholder),
            clipboard_text: Some(report_text.to_owned()),
        }
    }
}

fn encode_query(value: &str) -> String {
    utf8_percent_encode(value, NON_ALPHANUMERIC).to_string()
}

#[cfg(test)]
mod tests;
