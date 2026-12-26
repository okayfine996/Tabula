//! Rust panic hook with recoverable-panic opt-out and Zed-style sidecar routing.
//!
//! When the out-of-process crash handler sidecar is connected, unrecovered panics send a
//! sanitized `Panic` IPC message and then abort through the native crash path so both Rust panics
//! and OS signals share one minidump unwinding pipeline. When the sidecar is unavailable (early
//! startup, `windows-arm64`, or tests), the hook falls back to
//! `backtrace::Backtrace::new_unresolved()` with ASLR-independent module-relative offsets.
use std::{
    any::Any,
    cell::Cell,
    future::Future,
    io::{self, Write as _},
    panic,
    pin::Pin,
    sync::OnceLock,
    task::{Context, Poll},
    thread,
};

use chrono::Utc;

use super::{
    breadcrumbs, current_locale_tag, current_mode, folder, native,
    report::{
        CrashKind, CrashReport, FrameEntry, MAX_FRAMES, ModuleEntry, normalize_location,
        write_report,
    },
    target_triple, version,
};

thread_local! {
    static RECOVERABLE_PANIC: Cell<usize> = const { Cell::new(0) };
}

static OWN_MODULE_BASE: OnceLock<usize> = OnceLock::new();

/// Marks panics on the current thread as intentionally recoverable (for `catch_unwind` workers).
#[derive(Debug)]
pub struct EnterRecoverable {
    _private: (),
}

impl EnterRecoverable {
    /// Enters a recoverable-panic scope until dropped.
    pub fn new() -> Self {
        RECOVERABLE_PANIC.with(|depth| depth.set(depth.get().saturating_add(1)));
        Self { _private: () }
    }
}

impl Default for EnterRecoverable {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for EnterRecoverable {
    fn drop(&mut self) {
        RECOVERABLE_PANIC.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// Wraps an async future so each synchronous `poll()` runs inside [`EnterRecoverable`].
///
/// Holding [`EnterRecoverable`] across `.await` would leak the thread-local flag onto unrelated
/// tasks scheduled on the same worker thread.
#[derive(Debug)]
pub struct RecoverableFuture<F>(pub F);

impl<F: Future + Unpin> Future for RecoverableFuture<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let _guard = EnterRecoverable::new();
        let inner = self.get_mut();
        Pin::new(&mut inner.0).poll(cx)
    }
}

fn is_recoverable() -> bool {
    RECOVERABLE_PANIC.with(|depth| depth.get() > 0)
}

/// Extracts only static string literal panic messages so formatted user data is never persisted.
pub(crate) fn static_panic_payload(payload: &(dyn Any + Send)) -> &'static str {
    payload
        .downcast_ref::<&'static str>()
        .copied()
        .unwrap_or("(omitted: dynamic panic message)")
}

/// Records the main executable image base address once.
///
/// `backtrace`'s Windows backend populates `module_base_address()` directly; its Unix `libunwind`
/// backend always returns `None`, so Unix falls back to `libc::dladdr` on a function in this
/// binary.
fn own_module_base() -> Option<usize> {
    let base = *OWN_MODULE_BASE.get_or_init(|| {
        let mut base = 0usize;
        backtrace::trace(|frame| {
            if let Some(addr) = frame.module_base_address() {
                base = addr.addr();
                false
            } else {
                true
            }
        });
        if base == 0
            && let Some((resolved_base, _)) =
                native::resolve_address_module(own_module_base as *const () as usize)
        {
            base = resolved_base;
        }
        base
    });
    (base != 0).then_some(base)
}

pub(crate) fn capture_backtrace_fallback() -> (Vec<ModuleEntry>, Vec<FrameEntry>) {
    let own_base = own_module_base();
    let mut bt = backtrace::Backtrace::new_unresolved();
    if cfg!(debug_assertions) {
        bt.resolve();
    }
    let caller_backup: usize = if cfg!(target_arch = "aarch64") { 4 } else { 1 };
    let mut frames = Vec::with_capacity(bt.frames().len().min(MAX_FRAMES));
    let mut saw_tabula = false;
    for (idx, frame) in bt.frames().iter().take(MAX_FRAMES).enumerate() {
        let raw_ip = frame.ip().addr();
        // Match `minidump-unwind`'s `StackFrame::instruction` convention: frame #0 is exact PC,
        // caller return addresses are backed up into the calling instruction (-4 on arm64, -1 on
        // x86/x86_64) so offline symbolication does not subtract twice.
        let ip = if idx > 0 {
            raw_ip.saturating_sub(caller_backup)
        } else {
            raw_ip
        };
        let resolved = frame
            .module_base_address()
            .map(|ptr| (ptr.addr(), None))
            .or_else(|| native::resolve_address_module(ip).map(|(base, name)| (base, Some(name))));
        let (module, offset) = match (resolved, own_base) {
            (Some((base, _)), Some(own)) if base == own && ip >= base => {
                saw_tabula = true;
                ("tabula".to_owned(), (ip - base) as u64)
            }
            (Some((base, Some(name))), _) if ip >= base => (name, (ip - base) as u64),
            (Some((base, None)), _) if ip >= base => ("external".to_owned(), (ip - base) as u64),
            _ => ("unknown".to_owned(), ip as u64),
        };
        let symbol = if cfg!(debug_assertions) {
            frame
                .symbols()
                .first()
                .and_then(|sym| sym.name())
                .map(|name| format!("{name:#}"))
        } else {
            None
        };
        frames.push(FrameEntry {
            module,
            offset,
            trust: if cfg!(debug_assertions) {
                "resolved".to_owned()
            } else {
                "backtrace".to_owned()
            },
            symbol,
        });
    }
    let modules = if saw_tabula {
        vec![ModuleEntry {
            name: "tabula".to_owned(),
            debug_id: "none".to_owned(),
            code_id: "none".to_owned(),
        }]
    } else {
        Vec::new()
    };
    (modules, frames)
}

/// Builds a fallback `Format: 2` panic report without invoking the native sidecar.
pub(crate) fn build_fallback_report(
    place: &str,
    payload: &(dyn Any + Send),
    thread_name: &str,
    modules: Vec<ModuleEntry>,
    frames: Vec<FrameEntry>,
) -> CrashReport {
    CrashReport {
        kind: CrashKind::Panic,
        version: version(),
        target: target_triple().to_owned(),
        build: if cfg!(debug_assertions) {
            "debug".to_owned()
        } else {
            "release".to_owned()
        },
        locale: current_locale_tag().to_owned(),
        mode: current_mode().to_owned(),
        time: Utc::now().to_rfc3339(),
        uptime_secs: breadcrumbs::uptime_secs(),
        thread: thread_name.to_owned(),
        reason: static_panic_payload(payload).to_owned(),
        location: normalize_location(place),
        abort_message: None,
        breadcrumbs: breadcrumbs::snapshot_nonblocking(),
        modules,
        frames,
    }
}

/// Installs the global panic hook.
pub fn report_panics() {
    let _ = own_module_base();
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if is_recoverable() {
            previous(info);
            return;
        }
        let place = info
            .location()
            .map_or_else(|| "unknown".to_owned(), ToString::to_string);
        let location = normalize_location(&place);
        let message = static_panic_payload(info.payload());
        let current = thread::current();
        let thread_name = current.name().unwrap_or("unnamed");

        if native::notify_panic_and_abort(thread_name, &location, message) {
            return;
        }

        let (modules, frames) = capture_backtrace_fallback();
        let report = build_fallback_report(&location, info.payload(), thread_name, modules, frames);
        let saved = folder().and_then(|dir| write_report(&dir, &report));
        if saved.is_err() {
            // Logging takes a lock that the panicking thread might hold. Standard error does not.
            let _ = writeln!(io::stderr(), "cannot save the crash report");
        }
        previous(info);
    }));
}
