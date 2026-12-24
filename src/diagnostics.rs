//! The local log and the reports of crashes.
//!
//! Both stay on the computer of the user. They hold no SQL, values, hosts, names or passwords:
//! only events of this crate are logged, and a report leaves out panic messages that were
//! formatted, because those can quote data.
use std::{
    any::Any,
    backtrace::Backtrace,
    env, fmt,
    io::{self, Write},
    panic,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
};

use anyhow::{Context as _, Result};
use chrono::Utc;
use parking_lot::Mutex;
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
    i18n::tr,
    local_file::{ensure_folder, write_atomic},
};

/// The log moves to [`OLD_LOG`] when it reaches this size, so both take twice as much at most.
const LOG_LIMIT: u64 = 1024 * 1024;
const LOG: &str = "tabula.log";
const OLD_LOG: &str = "tabula.old.log";
const CRASH_PREFIX: &str = "crash-";
const SEEN: &str = "crash-seen";
const MAX_REPORTS: usize = 10;
/// A name of a report is `crash-<time>.txt`.
const MAX_NAME: usize = 64;

/// The version of this build, with the commit when the build named one.
pub fn version() -> String {
    let version = env!("CARGO_PKG_VERSION");
    match option_env!("TABULA_COMMIT").and_then(|commit| commit.get(..9)) {
        Some(commit) => format!("{version} ({commit})"),
        None => version.to_owned(),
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

/// Writes a report when the program panics, and then does what it did before.
pub fn report_panics() {
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let place = info.location().map(ToString::to_string);
        let report = report(
            place.as_deref().unwrap_or("unknown"),
            info.payload(),
            &Backtrace::force_capture(),
        );
        let name = format!(
            "{CRASH_PREFIX}{}.txt",
            Utc::now().format("%Y%m%d-%H%M%S%3f")
        );
        let saved = folder().and_then(|folder| write_atomic(&folder.join(name), report.as_bytes()));
        if saved.is_err() {
            // Logging takes a lock that the thread could hold. Standard error does not.
            let _ = writeln!(io::stderr(), "cannot save the crash report");
        }
        previous(info);
    }));
}

fn report(place: &str, payload: &dyn Any, backtrace: &dyn fmt::Display) -> String {
    // A literal message is part of the source code. Any other was formatted from values.
    let message = payload
        .downcast_ref::<&'static str>()
        .copied()
        .unwrap_or("(left out, because it can contain data)");
    let thread = thread::current();
    format!(
        "{}\nTime: {}\nThread: {}\nPlace: {place}\nMessage: {message}\n\n{backtrace}\n",
        summary(),
        Utc::now().to_rfc3339(),
        thread.name().unwrap_or("unnamed"),
    )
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
            && name.starts_with(CRASH_PREFIX)
            && name.ends_with(".txt")
            && name.len() <= MAX_NAME
        {
            reports.push(name);
        }
    }
    // The names start with the time.
    reports.sort_unstable();
    let old = reports.len().saturating_sub(MAX_REPORTS);
    for name in reports.drain(..old) {
        std::fs::remove_file(folder.join(name))?;
    }
    let seen = match std::fs::read_to_string(folder.join(SEEN)) {
        Ok(seen) => seen,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    Ok(reports.pop().filter(|name| *name > seen))
}

/// Stops [`unseen_crash`] from returning this report and those before it.
pub fn mark_crash_seen(name: &str) -> Result<()> {
    write_atomic(&folder()?.join(SEEN), name.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[expect(clippy::disallowed_methods, reason = "a test reads its own files")]
    fn read(path: &Path) -> Result<String> {
        Ok(std::fs::read_to_string(path)?)
    }

    #[test]
    fn test_should_start_a_new_log_when_the_old_one_is_full() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let mut log = LogFile::open(folder.path(), 20)?;
        for line in ["first line\n", "second\n", "third line\n"] {
            log.write_all(line.as_bytes())?;
        }
        assert_eq!(read(&folder.path().join(LOG))?, "third line\n");
        assert_eq!(read(&folder.path().join(OLD_LOG))?, "first line\nsecond\n");
        // The next start continues the file.
        drop(log);
        LogFile::open(folder.path(), 20)?.write_all(b"fourth\n")?;
        assert_eq!(read(&folder.path().join(LOG))?, "third line\nfourth\n");
        Ok(())
    }

    #[test]
    fn test_should_keep_values_out_of_a_crash_report() {
        let secret = String::from("no entry for 'alice@example.com'");
        let text = report("src/a.rs:1:2", &secret, &"frames");
        assert!(!text.contains("alice"), "{text}");
        assert!(text.contains("src/a.rs:1:2") && text.contains("frames"));
        assert!(text.contains(env!("CARGO_PKG_VERSION")));
        let text = report("src/a.rs:1:2", &"index out of range", &"");
        assert!(text.contains("index out of range"));
    }

    #[test]
    fn test_should_name_a_new_crash_once_and_delete_old_reports() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let folder = folder.path();
        assert_eq!(unseen_crash_in(&folder.join("missing"))?, None);
        for index in 10..30 {
            write_atomic(&folder.join(format!("crash-{index}.txt")), b"")?;
        }
        write_atomic(&folder.join(LOG), b"")?;
        assert_eq!(unseen_crash_in(folder)?.as_deref(), Some("crash-29.txt"));
        assert!(!folder.join("crash-19.txt").exists());
        assert!(folder.join("crash-20.txt").exists() && folder.join(LOG).exists());
        write_atomic(&folder.join(SEEN), b"crash-29.txt")?;
        assert_eq!(unseen_crash_in(folder)?, None);
        write_atomic(&folder.join("crash-30.txt"), b"")?;
        assert_eq!(unseen_crash_in(folder)?.as_deref(), Some("crash-30.txt"));
        Ok(())
    }
}
