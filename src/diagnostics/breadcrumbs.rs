//! Fixed-size, whitelist-only breadcrumb ring buffer.
//!
//! Every breadcrumb formats to a static ASCII token (or a sanitized static engine name from
//! `EngineInfo::name`) so no SQL, data values, hostnames, paths, or credentials can enter a crash
//! report through this channel.
use std::{
    collections::VecDeque,
    fmt,
    sync::{LazyLock, OnceLock},
    time::Instant,
};

use parking_lot::Mutex;

/// Maximum number of breadcrumbs kept in memory (and relayed to the sidecar process).
pub(crate) const MAX_BREADCRUMBS: usize = 32;
const MAX_SLUG_BYTES: usize = 24;

static START_TIME: OnceLock<Instant> = OnceLock::new();
static RING: LazyLock<Mutex<VecDeque<Breadcrumb>>> =
    LazyLock::new(|| Mutex::new(VecDeque::with_capacity(MAX_BREADCRUMBS)));

/// High-level workspace view recorded in breadcrumbs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewArea {
    /// Preferences dialog (non-About page).
    Settings,
    /// Preferences → About page.
    About,
}

impl ViewArea {
    /// Static ASCII token for reports.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Settings => "settings",
            Self::About => "about",
        }
    }
}

/// High-level engine operation recorded in breadcrumbs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineOp {
    /// Opening a connection.
    Connect,
    /// Executing a query or statement script.
    Query,
    /// Closing a connection.
    Disconnect,
}

impl EngineOp {
    /// Static ASCII token for reports.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Connect => "connect",
            Self::Query => "query",
            Self::Disconnect => "disconnect",
        }
    }
}

/// Fixed-capacity lowercase ASCII slug derived from `EngineInfo::name`.
///
/// Storing bytes inline keeps [`BreadcrumbKind`] `Copy` and guarantees arbitrary text cannot
/// smuggle whitespace, newlines, or user data into the breadcrumb log.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct EngineSlug {
    bytes: [u8; MAX_SLUG_BYTES],
    len: u8,
}

impl EngineSlug {
    /// Converts a static engine display name (such as `kind.info().name`) into a safe ASCII slug.
    pub fn from_engine_name(name: &str) -> Self {
        let mut bytes = [0u8; MAX_SLUG_BYTES];
        let mut len = 0usize;
        let mut last_was_sep = false;
        for ch in name.bytes() {
            if len >= MAX_SLUG_BYTES {
                break;
            }
            let mapped = if ch.is_ascii_alphanumeric() {
                last_was_sep = false;
                Some(ch.to_ascii_lowercase())
            } else if !last_was_sep && len > 0 {
                last_was_sep = true;
                Some(b'_')
            } else {
                None
            };
            if let Some(byte) = mapped
                && let Some(slot) = bytes.get_mut(len)
            {
                *slot = byte;
                len += 1;
            }
        }
        while len > 0 && bytes.get(len - 1) == Some(&b'_') {
            len -= 1;
        }
        if len == 0 {
            let fallback = b"unknown";
            for (dst, src) in bytes.iter_mut().zip(fallback.iter().copied()) {
                *dst = src;
            }
            len = fallback.len();
        }
        Self {
            bytes,
            len: u8::try_from(len).unwrap_or(0),
        }
    }

    /// Returns the validated ASCII slug string.
    pub fn as_str(&self) -> &str {
        let end = usize::from(self.len);
        let slice = self.bytes.get(..end).unwrap_or(&[]);
        std::str::from_utf8(slice).unwrap_or("unknown")
    }
}

impl fmt::Debug for EngineSlug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("EngineSlug").field(&self.as_str()).finish()
    }
}

/// Closed set of privacy-safe milestones recorded during a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreadcrumbKind {
    /// Application startup milestone.
    AppStart,
    /// User navigated to a workspace view.
    ViewChanged(ViewArea),
    /// User initiated a high-level engine operation.
    EngineAction(EngineSlug, EngineOp),
    /// A manual CLI job started.
    JobRunStarted,
    /// User updated a preference.
    SettingsChanged,
}

impl BreadcrumbKind {
    /// Formats the breadcrumb as a single ASCII token.
    pub fn format_token(self) -> String {
        match self {
            Self::AppStart => "app:start".to_owned(),
            Self::ViewChanged(area) => format!("view:{}", area.as_str()),
            Self::EngineAction(engine, op) => format!("engine:{}:{}", engine.as_str(), op.as_str()),
            Self::JobRunStarted => "job:start".to_owned(),
            Self::SettingsChanged => "settings:changed".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Breadcrumb {
    elapsed_ms: u64,
    kind: BreadcrumbKind,
}

impl Breadcrumb {
    fn format_line(self) -> String {
        let secs = self.elapsed_ms / 1000;
        let tenths = (self.elapsed_ms % 1000) / 100;
        format!("+{secs:04}.{tenths}s {}", self.kind.format_token())
    }
}

/// Initializes the monotonic session start instant if not already set.
pub(crate) fn init_clock() {
    let _ = START_TIME.get_or_init(Instant::now);
}

/// Returns monotonic process uptime in whole seconds.
pub(crate) fn uptime_secs() -> u64 {
    START_TIME
        .get()
        .map_or(0, |start| start.elapsed().as_secs())
}

fn elapsed_ms() -> u64 {
    let start = START_TIME.get_or_init(Instant::now);
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Records a privacy-safe milestone in the local ring buffer and relays it to the crash handler.
pub fn record_breadcrumb(kind: BreadcrumbKind) {
    let entry = Breadcrumb {
        elapsed_ms: elapsed_ms(),
        kind,
    };
    let line = entry.format_line();
    {
        let mut ring = RING.lock();
        if ring.len() >= MAX_BREADCRUMBS {
            let _ = ring.pop_front();
        }
        ring.push_back(entry);
    }
    super::native::send_breadcrumb(&line);
}

/// Non-blocking snapshot used from panic hooks so a lock held during panic never deadlocks.
pub(crate) fn snapshot_nonblocking() -> Vec<String> {
    RING.try_lock()
        .map(|ring| ring.iter().copied().map(Breadcrumb::format_line).collect())
        .unwrap_or_default()
}

/// Clears the ring buffer in tests.
#[cfg(test)]
pub(crate) fn clear_for_test() {
    RING.lock().clear();
}
