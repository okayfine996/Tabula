//! Unified `Format: 2` crash report model, privacy sanitizers, fingerprinting, and disk writer.
use std::{fmt::Write as _, path::Path};

use anyhow::Result;
use chrono::Utc;
use sha2::{Digest, Sha256};

use super::breadcrumbs::MAX_BREADCRUMBS;
use crate::local_file::write_atomic;

/// Maximum number of crash report files kept in the log folder.
pub(crate) const MAX_REPORTS: usize = 10;
/// Hard cap on formatted crash report size and UI preview reads (64 KiB).
pub(crate) const MAX_REPORT_BYTES: u64 = 64 * 1024;
/// Hard cap on stack frames emitted into a single report.
pub(crate) const MAX_FRAMES: usize = 64;
/// Hard cap on modules listed in the `Modules:` section.
pub(crate) const MAX_MODULES: usize = 32;
/// Hard cap on transient `.dmp` file size before unwinding (32 MiB).
#[cfg(not(all(target_os = "windows", target_arch = "aarch64")))]
pub(crate) const MAX_DMP_BYTES: u64 = 32 * 1024 * 1024;
/// Hard cap on sanitized abort message length.
pub(crate) const MAX_ABORT_MSG_BYTES: usize = 512;
/// Filename prefix shared by all crash reports.
pub(crate) const CRASH_PREFIX: &str = "crash-";
/// Filename maximum length guard (`crash-<timestamp>.txt`).
pub(crate) const MAX_NAME: usize = 64;
const MAX_BASENAME_BYTES: usize = 64;
const MAX_LOCATION_BYTES: usize = 160;
const MAX_REASON_BYTES: usize = 256;
const MAX_SYMBOL_BYTES: usize = 160;

/// Source of a crash report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CrashKind {
    /// Rust panic captured via the panic hook (or relayed through the sidecar).
    Panic,
    /// Native OS signal / Mach exception / Windows structured exception.
    Native,
    /// Previous session lock file became unlocked without a corresponding crash report.
    UncleanExit,
}

impl CrashKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Panic => "panic",
            Self::Native => "native",
            Self::UncleanExit => "unclean-exit",
        }
    }
}

/// Binary module entry referenced by at least one frame (or the main `tabula` executable).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModuleEntry {
    pub(crate) name: String,
    pub(crate) debug_id: String,
    pub(crate) code_id: String,
}

/// Single stack frame relative to its containing module base address (ASLR-independent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FrameEntry {
    pub(crate) module: String,
    pub(crate) offset: u64,
    pub(crate) trust: String,
    pub(crate) symbol: Option<String>,
}

/// Structured representation of a `Format: 2` crash report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CrashReport {
    pub(crate) kind: CrashKind,
    pub(crate) version: String,
    pub(crate) target: String,
    pub(crate) build: String,
    pub(crate) locale: String,
    pub(crate) mode: String,
    pub(crate) time: String,
    pub(crate) uptime_secs: u64,
    pub(crate) thread: String,
    pub(crate) reason: String,
    pub(crate) location: String,
    pub(crate) abort_message: Option<String>,
    pub(crate) breadcrumbs: Vec<String>,
    pub(crate) modules: Vec<ModuleEntry>,
    pub(crate) frames: Vec<FrameEntry>,
}

/// Strips directory prefixes (both `/` and `\`) and control characters, keeping only the basename.
pub(crate) fn basename_only(raw: &str) -> String {
    let stripped = raw
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or("unknown");
    let cleaned = sanitize_single_line(stripped, MAX_BASENAME_BYTES);
    if cleaned.is_empty() {
        "unknown".to_owned()
    } else {
        cleaned
    }
}

/// Normalizes a panic source location to a repository-relative path without user home directories.
pub(crate) fn normalize_location(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "unknown" {
        return "unknown".to_owned();
    }
    let normalized = trimmed.replace('\\', "/");
    let candidate = if let Some(manifest) = option_env!("CARGO_MANIFEST_DIR") {
        let prefix = manifest.replace('\\', "/");
        let prefix = prefix.trim_end_matches('/');
        if let Some(rest) = normalized
            .strip_prefix(prefix)
            .and_then(|s| s.strip_prefix('/'))
        {
            rest
        } else {
            strip_to_repo_marker(&normalized)
        }
    } else {
        strip_to_repo_marker(&normalized)
    };
    let cleaned = sanitize_single_line(candidate, MAX_LOCATION_BYTES);
    if cleaned.is_empty() {
        "unknown".to_owned()
    } else {
        cleaned
    }
}

fn strip_to_repo_marker(normalized: &str) -> &str {
    for marker in ["/src/", "/vendor/", "/tests/", "/crates/"] {
        if let Some(pos) = normalized.find(marker)
            && let Some(rest) = normalized.get(pos + 1..)
        {
            return rest;
        }
    }
    if normalized.contains('/') {
        normalized.rsplit('/').next().unwrap_or("unknown")
    } else {
        normalized
    }
}

/// Sanitizes an OS/libc abort message to bounded single-line printable ASCII with paths stripped.
pub(crate) fn sanitize_abort_message(raw: &[u8]) -> Option<String> {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let slice = raw.get(..end.min(MAX_ABORT_MSG_BYTES))?;
    if slice.is_empty() {
        return None;
    }
    let mut text = String::with_capacity(slice.len());
    let mut prev_space = true;
    for &b in slice {
        if matches!(b, b'\r' | b'\n' | b'\t' | b' ') {
            if !prev_space {
                text.push(' ');
                prev_space = true;
            }
        } else if (0x21..=0x7e).contains(&b) {
            text.push(char::from(b));
            prev_space = false;
        }
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Redact absolute path prefixes inside abort assertions (including quoted/parenthesized forms
    // such as `'/Users/alice/foo.rs'` or `(/home/alice/bar.c:42)`).
    let mut redacted = Vec::new();
    for token in trimmed.split(' ') {
        redacted.push(redact_path_token(token));
    }
    let mut joined = redacted.join(" ");
    truncate_utf8(&mut joined, MAX_ABORT_MSG_BYTES);
    (!joined.is_empty()).then_some(joined)
}

fn redact_path_token(token: &str) -> String {
    let (prefix, core, suffix) = peel_delimiters(token);
    if let Some((lhs, rhs)) = core.split_once('=')
        && !lhs.is_empty()
    {
        let (rhs_prefix, rhs_core, rhs_suffix) = peel_delimiters(rhs);
        if let Some(redacted_rhs) = redact_abs_path(rhs_core) {
            return format!("{prefix}{lhs}={rhs_prefix}{redacted_rhs}{rhs_suffix}{suffix}");
        }
    }
    if let Some(redacted) = redact_abs_path(core) {
        return format!("{prefix}{redacted}{suffix}");
    }
    token.to_owned()
}

fn peel_delimiters(token: &str) -> (&str, &str, &str) {
    let lead_trim = |c: char| matches!(c, '\'' | '"' | '(' | '[' | '{' | '<' | '`');
    let trail_trim = |c: char| matches!(c, '\'' | '"' | ')' | ']' | '}' | '>' | '`' | ',' | ';');
    let lead_len = token
        .bytes()
        .take_while(|&b| lead_trim(char::from(b)))
        .count();
    let rest = token.get(lead_len..).unwrap_or("");
    let trail_len = rest
        .bytes()
        .rev()
        .take_while(|&b| trail_trim(char::from(b)))
        .count();
    let core_end = rest.len().saturating_sub(trail_len);
    let prefix = token.get(..lead_len).unwrap_or("");
    let core = rest.get(..core_end).unwrap_or("");
    let suffix = rest.get(core_end..).unwrap_or("");
    (prefix, core, suffix)
}

fn redact_abs_path(path_part: &str) -> Option<&str> {
    if !looks_like_abs_path(path_part) {
        return None;
    }
    let sep = if path_part.contains('\\') { '\\' } else { '/' };
    let tail = path_part.rsplit(sep).next().unwrap_or("path");
    Some(if tail.is_empty() { "path" } else { tail })
}

fn looks_like_abs_path(s: &str) -> bool {
    (s.starts_with('/') && s.len() > 1)
        || (s.len() > 3
            && s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && s.as_bytes().get(1) == Some(&b':')
            && (s.contains('\\') || s.contains('/')))
}

/// Cleans arbitrary text into a single printable line bounded in bytes.
pub(crate) fn sanitize_single_line(raw: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_bytes));
    let mut prev_space = true;
    for ch in raw.chars() {
        let ch = if ch.is_control() || matches!(ch, '\r' | '\n' | '\t') {
            ' '
        } else {
            ch
        };
        if ch == ' ' {
            if !prev_space && out.len() < max_bytes {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }
        if out.len().saturating_add(ch.len_utf8()) > max_bytes {
            break;
        }
        out.push(ch);
        prev_space = false;
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

fn truncate_utf8(s: &mut String, max_bytes: usize) {
    if s.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
}

pub(crate) fn is_tabula_module(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "tabula" || lower == "tabula.exe"
}

/// Computes an 8-hex-char SHA-256 fingerprint for deduplicating GitHub crash reports.
pub(crate) fn compute_fingerprint(
    kind: CrashKind,
    reason: &str,
    location: &str,
    frames: &[FrameEntry],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(kind.as_str().as_bytes());
    hasher.update(b"\n");
    hasher.update(reason.as_bytes());
    hasher.update(b"\n");
    if kind == CrashKind::Panic {
        hasher.update(location.as_bytes());
        hasher.update(b"\n");
    }
    for frame in frames
        .iter()
        .filter(|f| is_tabula_module(&basename_only(&f.module)))
        .take(5)
    {
        if let Some(sym) = frame.symbol.as_deref()
            && !sym.is_empty()
        {
            hasher.update(sym.as_bytes());
        } else {
            hasher.update(format!("0x{:x}", frame.offset).as_bytes());
        }
        hasher.update(b"\n");
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(8);
    for byte in digest.iter().take(4) {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Formats a [`CrashReport`] into canonical `Format: 2` text bounded by [`MAX_REPORT_BYTES`].
pub(crate) fn format_report(report: &CrashReport) -> String {
    let reason = sanitize_single_line(&report.reason, MAX_REASON_BYTES);
    let reason = if reason.is_empty() {
        "unknown".to_owned()
    } else {
        reason
    };
    let location = normalize_location(&report.location);
    let thread = sanitize_single_line(&report.thread, 64);
    let thread = if thread.is_empty() {
        "unnamed".to_owned()
    } else {
        thread
    };
    let fingerprint = compute_fingerprint(report.kind, &reason, &location, &report.frames);

    let mut out = String::with_capacity(2048);
    let _ = writeln!(out, "Tabula Crash Report");
    let _ = writeln!(out, "Format: 2");
    let _ = writeln!(out, "Kind: {}", report.kind.as_str());
    let _ = writeln!(out, "Fingerprint: {fingerprint}");
    let _ = writeln!(
        out,
        "Version: {}",
        sanitize_single_line(&report.version, 64)
    );
    let _ = writeln!(out, "Target: {}", sanitize_single_line(&report.target, 64));
    let _ = writeln!(out, "Build: {}", sanitize_single_line(&report.build, 16));
    let _ = writeln!(out, "Locale: {}", sanitize_single_line(&report.locale, 16));
    let _ = writeln!(out, "Mode: {}", sanitize_single_line(&report.mode, 16));
    let _ = writeln!(out, "Time: {}", sanitize_single_line(&report.time, 48));
    let _ = writeln!(out, "Uptime: {}s", report.uptime_secs);
    let _ = writeln!(out, "Thread: {thread}");
    let _ = writeln!(out, "Reason: {reason}");
    let _ = writeln!(out, "Location: {location}");
    if let Some(abort_msg) = report.abort_message.as_deref()
        && let Some(clean) = sanitize_abort_message(abort_msg.as_bytes())
    {
        let _ = writeln!(out, "Abort Message: {clean}");
    }

    let _ = writeln!(out);
    let _ = writeln!(out, "Breadcrumbs:");
    if report.breadcrumbs.is_empty() {
        let _ = writeln!(out, "  none");
    } else {
        for crumb in report.breadcrumbs.iter().take(MAX_BREADCRUMBS) {
            let line = sanitize_single_line(crumb, 96);
            if !line.is_empty() {
                let _ = writeln!(out, "  {line}");
            }
        }
    }

    if !report.modules.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "Modules:");
        for module in report.modules.iter().take(MAX_MODULES) {
            let name = basename_only(&module.name);
            let debug_id = sanitize_id_token(&module.debug_id);
            let code_id = sanitize_id_token(&module.code_id);
            let _ = writeln!(out, "  {name}  debug-id={debug_id}  code-id={code_id}");
        }
    }

    if !report.frames.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "Backtrace:");
        for (idx, frame) in report.frames.iter().take(MAX_FRAMES).enumerate() {
            let module = basename_only(&frame.module);
            let trust = sanitize_single_line(&frame.trust, 24);
            let trust = if trust.is_empty() { "unknown" } else { &trust };
            let _ = write!(out, "  #{idx}  {module}+0x{:08x}  [{trust}]", frame.offset);
            if let Some(sym) = frame.symbol.as_deref() {
                let clean = sanitize_single_line(sym, MAX_SYMBOL_BYTES);
                if !clean.is_empty() {
                    let _ = write!(out, "  {clean}");
                }
            }
            let _ = writeln!(out);
        }
    }

    let limit = usize::try_from(MAX_REPORT_BYTES).unwrap_or(65_536);
    if out.len() > limit {
        truncate_utf8(&mut out, limit.saturating_sub(1));
        out.push('\n');
    }
    out
}

fn sanitize_id_token(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(64));
    for ch in raw.bytes() {
        if out.len() >= 64 {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == b'-' || ch == b'_' {
            out.push(char::from(ch));
        }
    }
    if out.is_empty() {
        "none".to_owned()
    } else {
        out
    }
}

/// Reads a single header field value before the first blank line in a `Format: 2` report.
pub(crate) fn parse_header_field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    for line in text.lines() {
        if line.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim() == key
        {
            return Some(v.trim());
        }
    }
    None
}

/// Atomically writes a formatted report to `<folder>/crash-<timestamp>.txt`.
pub(crate) fn write_report(folder: &Path, report: &CrashReport) -> Result<String> {
    let mut ts = Utc::now();
    let mut name = format!("{CRASH_PREFIX}{}.txt", ts.format("%Y%m%d-%H%M%S%3f"));
    for _ in 0..100 {
        if !folder.join(&name).try_exists().unwrap_or(false) {
            break;
        }
        ts += chrono::Duration::milliseconds(1);
        name = format!("{CRASH_PREFIX}{}.txt", ts.format("%Y%m%d-%H%M%S%3f"));
    }
    let text = format_report(report);
    write_atomic(&folder.join(&name), text.as_bytes())?;
    Ok(name)
}
