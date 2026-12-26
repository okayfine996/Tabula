//! Unclean-exit session sentinel built on OS advisory file locks (`File::try_lock`).
//!
//! Each running Tabula instance locks `<logs>/session-<pid>.lock`. On clean shutdown,
//! [`SessionGuard`] unlocks and deletes its file. On the next launch, any unlocked `session-*.lock`
//! file belonging to another PID proves a process disappeared without running `Drop` (e.g., OOM
//! kill, `SIGKILL`, or an unhandled native crash). If no newer `crash-*.txt` exists, a
//! `Kind: unclean-exit` report is synthesized.
use std::{
    fs,
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
};

use anyhow::{Result, ensure};
use chrono::{DateTime, NaiveDateTime, Utc};

use super::{
    current_locale_tag, current_mode,
    report::{CRASH_PREFIX, CrashKind, CrashReport, MAX_NAME, write_report},
    target_triple, version,
};
use crate::local_file::ensure_folder;

const SESSION_PREFIX: &str = "session-";
const SESSION_SUFFIX: &str = ".lock";
const MAX_LOCK_BYTES: u64 = 4096;

/// Holds the current process's advisory lock on `<logs>/session-<pid>.lock`.
#[derive(Debug)]
pub struct SessionGuard {
    #[expect(
        clippy::disallowed_types,
        reason = "advisory OS file lock must stay alive for the process lifetime"
    )]
    file: Option<std::fs::File>,
    path: PathBuf,
}

impl SessionGuard {
    /// Acquires `session-<pid>.lock` in `folder` and records safe session metadata.
    #[expect(
        clippy::disallowed_types,
        reason = "advisory OS file lock uses std::fs::File::try_lock synchronously"
    )]
    pub fn acquire(folder: &Path, pid: u32, started_rfc3339: &str) -> Result<Self> {
        ensure_folder(folder)?;
        let path = folder.join(format!("{SESSION_PREFIX}{pid}{SESSION_SUFFIX}"));
        if path.try_exists()? {
            ensure!(
                path.symlink_metadata()?.is_file(),
                "session lock path is not a regular file"
            );
        }
        let mut file = std::fs::File::options()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)?;
        file.try_lock()?;
        file.set_len(0)?;
        let payload = format!(
            "pid={pid}\nstarted={started_rfc3339}\nversion={}\ntarget={}\nlocale={}\nmode={}\n",
            version(),
            target_triple(),
            current_locale_tag(),
            current_mode(),
        );
        file.write_all(payload.as_bytes())?;
        file.flush()?;
        Ok(Self {
            file: Some(file),
            path,
        })
    }
}

impl Drop for SessionGuard {
    #[expect(
        clippy::disallowed_methods,
        reason = "clean shutdown releases and deletes the process lock file synchronously"
    )]
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            let _ = file.unlock();
            drop(file);
        }
        let _ = fs::remove_file(&self.path);
    }
}

/// Scans `folder` for stale unlocked session files and synthesizes `unclean-exit` reports.
#[expect(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    reason = "runs on the blocking pool during startup sweep"
)]
pub(crate) fn check_stale_sessions(folder: &Path) -> Result<usize> {
    if !folder.try_exists()? {
        return Ok(0);
    }
    let current_pid = std::process::id();
    let mut newest_report_time: Option<DateTime<Utc>> = None;
    let mut stale_locks = Vec::new();

    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if let Some(ts) = parse_crash_filename_time(&name) {
            newest_report_time = Some(newest_report_time.map_or(ts, |cur| cur.max(ts)));
            continue;
        }
        if let Some(pid) = parse_session_pid(&name)
            && pid != current_pid
        {
            stale_locks.push(entry.path());
        }
    }

    let mut synthesized = 0usize;
    for lock_path in stale_locks {
        let is_regular = lock_path
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_file());
        if !is_regular {
            continue;
        }
        let mut file = match std::fs::File::options()
            .read(true)
            .write(true)
            .open(&lock_path)
        {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => continue,
        };
        match file.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => continue,
            Err(fs::TryLockError::Error(_)) => continue,
        }
        let mut raw = String::new();
        let read_ok = (&mut file)
            .take(MAX_LOCK_BYTES)
            .read_to_string(&mut raw)
            .is_ok();
        let _ = file.unlock();
        drop(file);
        let _ = fs::remove_file(&lock_path);

        if !read_ok {
            continue;
        }
        let Some(meta) = parse_session_meta(&raw) else {
            continue;
        };
        let has_newer_report = match (meta.started, newest_report_time) {
            (Some(started), Some(report_ts)) => report_ts >= started,
            _ => false,
        };
        if has_newer_report {
            continue;
        }
        let report = CrashReport {
            kind: CrashKind::UncleanExit,
            version: meta.version.unwrap_or_else(version),
            target: meta.target.unwrap_or_else(|| target_triple().to_owned()),
            build: if cfg!(debug_assertions) {
                "debug".to_owned()
            } else {
                "release".to_owned()
            },
            locale: meta
                .locale
                .unwrap_or_else(|| current_locale_tag().to_owned()),
            mode: meta.mode.unwrap_or_else(|| current_mode().to_owned()),
            time: Utc::now().to_rfc3339(),
            uptime_secs: 0,
            thread: "unknown".to_owned(),
            reason: "process terminated without a panic or minidump \
                     (possible OOM kill, OS termination, or unhandled native crash)"
                .to_owned(),
            location: "unknown".to_owned(),
            abort_message: None,
            breadcrumbs: meta
                .started_raw
                .into_iter()
                .map(|s| format!("+0000.0s session:started={s}"))
                .collect(),
            modules: Vec::new(),
            frames: Vec::new(),
        };
        if write_report(folder, &report).is_ok() {
            synthesized += 1;
        }
    }
    Ok(synthesized)
}

#[derive(Debug, Default)]
struct SessionMeta {
    started_raw: Option<String>,
    started: Option<DateTime<Utc>>,
    version: Option<String>,
    target: Option<String>,
    locale: Option<String>,
    mode: Option<String>,
}

fn parse_session_meta(text: &str) -> Option<SessionMeta> {
    let mut meta = SessionMeta::default();
    let mut saw_any = false;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match key.trim() {
            "started" => {
                saw_any = true;
                meta.started = DateTime::parse_from_rfc3339(value)
                    .ok()
                    .map(|dt| dt.with_timezone(&Utc));
                meta.started_raw = Some(value.chars().take(40).collect());
            }
            "version" => {
                saw_any = true;
                meta.version = Some(value.to_owned());
            }
            "target" => meta.target = Some(value.to_owned()),
            "locale" => meta.locale = Some(value.to_owned()),
            "mode" => meta.mode = Some(value.to_owned()),
            _ => {}
        }
    }
    saw_any.then_some(meta)
}

fn parse_session_pid(name: &str) -> Option<u32> {
    name.strip_prefix(SESSION_PREFIX)?
        .strip_suffix(SESSION_SUFFIX)?
        .parse::<u32>()
        .ok()
}

fn parse_crash_filename_time(name: &str) -> Option<DateTime<Utc>> {
    if name.len() > MAX_NAME {
        return None;
    }
    let stem = name.strip_prefix(CRASH_PREFIX)?.strip_suffix(".txt")?;
    NaiveDateTime::parse_from_str(stem, "%Y%m%d-%H%M%S%3f")
        .ok()
        .map(|naive| naive.and_utc())
}
