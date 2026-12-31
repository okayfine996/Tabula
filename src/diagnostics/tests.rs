use std::path::Path;

use anyhow::Result;
use chrono::{Duration, Utc};

use super::*;
use crate::diagnostics::{
    breadcrumbs::{self, BreadcrumbKind, EngineOp, EngineSlug, MAX_BREADCRUMBS, ViewArea},
    report::{
        CrashKind, CrashReport, FrameEntry, MAX_ABORT_MSG_BYTES, MAX_REPORT_BYTES, ModuleEntry,
        basename_only, compute_fingerprint, format_report, normalize_location, parse_header_field,
        sanitize_abort_message,
    },
    session::{SessionGuard, check_stale_sessions},
};

#[expect(clippy::disallowed_methods, reason = "a test reads its own files")]
fn read(path: &Path) -> Result<String> {
    Ok(std::fs::read_to_string(path)?)
}

fn sample_report(
    kind: CrashKind,
    reason: &str,
    location: &str,
    frames: Vec<FrameEntry>,
) -> CrashReport {
    CrashReport {
        kind,
        version: version(),
        target: target_triple().to_owned(),
        build: "debug".to_owned(),
        locale: "en-US".to_owned(),
        mode: "gui".to_owned(),
        time: Utc::now().to_rfc3339(),
        uptime_secs: 42,
        thread: "main".to_owned(),
        reason: reason.to_owned(),
        location: location.to_owned(),
        abort_message: None,
        breadcrumbs: vec!["+0001.2s app:start".to_owned()],
        modules: vec![ModuleEntry {
            name: "tabula".to_owned(),
            debug_id: "0123456789ABCDEF0123456789ABCDEF0".to_owned(),
            code_id: "0123456789abcdef0123456789abcdef".to_owned(),
        }],
        frames,
    }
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
    drop(log);
    LogFile::open(folder.path(), 20)?.write_all(b"fourth\n")?;
    assert_eq!(read(&folder.path().join(LOG))?, "third line\nfourth\n");
    Ok(())
}

#[test]
fn test_should_keep_values_out_of_a_crash_report() {
    let secret = String::from("no entry for 'alice@example.com'");
    let frames = vec![FrameEntry {
        module: "/Users/alice/Tabula/target/debug/tabula".to_owned(),
        offset: 0x1234,
        trust: "context".to_owned(),
        symbol: None,
    }];
    let report = sample_report(
        CrashKind::Panic,
        panic::static_panic_payload(&secret),
        "/Users/alice/work/Tabula/src/a.rs:1:2",
        frames.clone(),
    );
    let text = format_report(&report);
    assert!(!text.contains("alice"), "{text}");
    assert!(text.contains("Format: 2"));
    assert!(text.contains("Kind: panic"));
    assert!(text.contains("Location: src/a.rs:1:2"));
    assert!(text.contains("tabula+0x00001234"));
    assert!(text.contains(env!("CARGO_PKG_VERSION")));

    let static_msg: &'static str = "index out of range";
    let report = sample_report(
        CrashKind::Panic,
        panic::static_panic_payload(&static_msg),
        "src/a.rs:1:2",
        frames,
    );
    let text = format_report(&report);
    assert!(text.contains("Reason: index out of range"));
}

#[test]
fn test_should_strip_paths_and_sanitize_abort_messages() {
    assert_eq!(basename_only("/usr/lib/x86_64/libc.so.6"), "libc.so.6");
    assert_eq!(
        basename_only(r"C:\Users\alice\Tabula\tabula.exe"),
        "tabula.exe"
    );
    assert_eq!(
        normalize_location("/home/alice/repo/src/engine/mod.rs:42:9"),
        "src/engine/mod.rs:42:9"
    );
    assert_eq!(
        normalize_location(r"C:\Users\alice\repo\src\main.rs:10:5"),
        "src/main.rs:10:5"
    );
    let raw = b"free(): double free\n\tat /home/alice/secret/app\x00ignored trailing secret";
    let cleaned = sanitize_abort_message(raw);
    assert_eq!(cleaned.as_deref(), Some("free(): double free at app"));

    let wrapped = b"open '/Users/alice/prod.sqlite' failed (/home/alice/foo.c:42) \
                    file=C:\\Users\\bob\\x.db db='/Users/carol/app.db' cfg=\"/home/dave/a.toml\"";
    let cleaned_wrapped = sanitize_abort_message(wrapped).unwrap_or_default();
    assert!(!cleaned_wrapped.contains("alice"), "{cleaned_wrapped}");
    assert!(!cleaned_wrapped.contains("bob"), "{cleaned_wrapped}");
    assert!(!cleaned_wrapped.contains("carol"), "{cleaned_wrapped}");
    assert!(!cleaned_wrapped.contains("dave"), "{cleaned_wrapped}");
    assert!(cleaned_wrapped.contains("prod.sqlite"), "{cleaned_wrapped}");
    assert!(cleaned_wrapped.contains("foo.c:42"), "{cleaned_wrapped}");
    assert!(cleaned_wrapped.contains("x.db"), "{cleaned_wrapped}");
    assert!(cleaned_wrapped.contains("db='app.db'"), "{cleaned_wrapped}");
    assert!(
        cleaned_wrapped.contains("cfg=\"a.toml\""),
        "{cleaned_wrapped}"
    );

    let oversized = vec![b'a'; MAX_ABORT_MSG_BYTES + 128];
    let capped = sanitize_abort_message(&oversized);
    assert_eq!(capped.as_ref().map(String::len), Some(MAX_ABORT_MSG_BYTES));
    assert_eq!(sanitize_abort_message(b"\x00only-after-nul"), None);
}

#[cfg(unix)]
#[test]
fn test_should_resolve_unix_fallback_backtrace_module_offsets() {
    let (modules, frames) = panic::capture_backtrace_fallback();
    assert!(
        modules.iter().any(|m| m.name == "tabula"),
        "expected tabula module via dladdr: {modules:?}"
    );
    assert!(
        frames
            .iter()
            .any(|f| f.module == "tabula" && f.offset < 0x1000_0000),
        "expected relative tabula frame offset via dladdr: {frames:?}"
    );
}

#[test]
fn test_should_compute_stable_distinct_fingerprints() {
    let f1 = vec![FrameEntry {
        module: "tabula".to_owned(),
        offset: 0x100,
        trust: "context".to_owned(),
        symbol: None,
    }];
    let f1_full_path = vec![FrameEntry {
        module: "/Users/alice/Tabula/target/release/tabula".to_owned(),
        offset: 0x100,
        trust: "context".to_owned(),
        symbol: None,
    }];
    let f2 = vec![FrameEntry {
        module: "tabula".to_owned(),
        offset: 0x200,
        trust: "context".to_owned(),
        symbol: None,
    }];
    let a = compute_fingerprint(CrashKind::Native, "SIGSEGV", "unknown", &f1);
    let b = compute_fingerprint(CrashKind::Native, "SIGSEGV", "unknown", &f1_full_path);
    let c = compute_fingerprint(CrashKind::Native, "SIGSEGV", "unknown", &f2);
    assert_eq!(a.len(), 8);
    assert_eq!(a, b);
    assert_ne!(a, c);
}

#[test]
fn test_should_cap_breadcrumbs_and_sanitize_engine_slug() {
    breadcrumbs::clear_for_test();
    assert_eq!(
        EngineSlug::from_engine_name("SQL Server (TDS) / Prod!").as_str(),
        "sql_server_tds_prod"
    );
    assert_eq!(EngineSlug::from_engine_name("!!!").as_str(), "unknown");

    for idx in 0..(MAX_BREADCRUMBS + 10) {
        let area = if idx % 2 == 0 {
            ViewArea::Settings
        } else {
            ViewArea::About
        };
        record_breadcrumb(BreadcrumbKind::ViewChanged(area));
    }
    record_breadcrumb(BreadcrumbKind::EngineAction(
        EngineSlug::from_engine_name("SQLite"),
        EngineOp::Connect,
    ));
    let snap = breadcrumbs::snapshot_nonblocking();
    assert_eq!(snap.len(), MAX_BREADCRUMBS);
    assert!(
        snap.last()
            .is_some_and(|s| s.ends_with("engine:sqlite:connect"))
    );
    breadcrumbs::clear_for_test();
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

#[test]
fn test_should_not_overwrite_reports_written_in_rapid_succession() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let r1 = sample_report(CrashKind::Panic, "first", "src/a.rs:1:1", vec![]);
    let r2 = sample_report(CrashKind::Panic, "second", "src/b.rs:2:2", vec![]);
    let n1 = report::write_report(dir.path(), &r1)?;
    let n2 = report::write_report(dir.path(), &r2)?;
    assert_ne!(n1, n2);
    assert!(read_crash_report_in(dir.path(), &n1)?.contains("Reason: first"));
    assert!(read_crash_report_in(dir.path(), &n2)?.contains("Reason: second"));
    Ok(())
}

#[test]
fn test_should_enforce_report_name_and_size_bounds() -> Result<()> {
    let dir = tempfile::tempdir()?;
    assert!(read_crash_report_in(dir.path(), "../secret.txt").is_err());
    assert!(read_crash_report_in(dir.path(), "crash-a/b.txt").is_err());
    assert!(read_crash_report_in(dir.path(), "not-a-crash.txt").is_err());

    let ok_name = "crash-20260101-000000000.txt";
    write_atomic(
        &dir.path().join(ok_name),
        b"Tabula Crash Report\nFormat: 2\n",
    )?;
    assert!(read_crash_report_in(dir.path(), ok_name)?.contains("Format: 2"));

    let big_name = "crash-20260101-000000001.txt";
    let huge = vec![b'x'; usize::try_from(MAX_REPORT_BYTES)? + 1];
    write_atomic(&dir.path().join(big_name), &huge)?;
    assert!(read_crash_report_in(dir.path(), big_name).is_err());
    Ok(())
}

#[test]
fn test_should_build_issue_url_and_fallback_to_clipboard_when_over_budget() {
    let allowed_os = [
        "macOS (Apple Silicon)",
        "macOS (Intel)",
        "Windows (x64)",
        "Windows (ARM64)",
        "Linux (x64)",
        "Linux (ARM64)",
    ];
    let os_label = platform_os_label();
    assert!(
        allowed_os.contains(&os_label),
        "unexpected OS dropdown label: {os_label}"
    );

    let short_report = format_report(&sample_report(
        CrashKind::Native,
        "SIGSEGV",
        "unknown",
        vec![],
    ));
    let short_draft = issue_url_for_crash(&short_report);
    assert!(short_draft.clipboard_text.is_none());
    assert!(short_draft.url.contains("template=crash_report.yml"));
    assert!(short_draft.url.len() <= ISSUE_URL_BUDGET_BYTES);
    let encoded_os =
        percent_encoding::utf8_percent_encode(os_label, percent_encoding::NON_ALPHANUMERIC)
            .to_string();
    assert!(
        short_draft.url.contains(&format!("os={encoded_os}")),
        "{}",
        short_draft.url
    );
    let fp = parse_header_field(&short_report, "Fingerprint").unwrap_or_default();
    assert!(short_draft.url.contains(fp));

    let mac_report = "Tabula Crash Report\nFormat: 2\nKind: native\nFingerprint: \
                      12345678\nVersion: 0.1.0\nTarget: aarch64-apple-darwin\n\nBacktrace:\n";
    let mac_draft = issue_url_for_crash(mac_report);
    let encoded_mac = percent_encoding::utf8_percent_encode(
        "macOS (Apple Silicon)",
        percent_encoding::NON_ALPHANUMERIC,
    )
    .to_string();
    assert!(
        mac_draft.url.contains(&format!("os={encoded_mac}")),
        "{}",
        mac_draft.url
    );

    let frames = (0..60)
        .map(|i| FrameEntry {
            module: "tabula".to_owned(),
            offset: 0x1000 + i * 16,
            trust: "frame_pointer".to_owned(),
            symbol: None,
        })
        .collect();
    let long_report = format_report(&sample_report(
        CrashKind::Native,
        "SIGSEGV / SEGV_MAPERR",
        "unknown",
        frames,
    ));
    let long_draft = issue_url_for_crash(&long_report);
    assert_eq!(
        long_draft.clipboard_text.as_deref(),
        Some(long_report.as_str())
    );
    assert!(long_draft.url.len() <= ISSUE_URL_BUDGET_BYTES);
}

#[cfg(unix)]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test creates a symlink target to verify session lock symlink rejection"
)]
fn test_should_reject_symlink_session_locks() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let target = dir.path().join("victim.txt");
    std::fs::write(&target, b"keep intact")?;
    let link = dir.path().join("session-999995.lock");
    std::os::unix::fs::symlink(&target, &link)?;

    assert!(SessionGuard::acquire(dir.path(), 999_995, &Utc::now().to_rfc3339()).is_err());
    assert_eq!(check_stale_sessions(dir.path())?, 0);
    assert_eq!(read(&target)?, "keep intact");
    Ok(())
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test writes synthetic stale and corrupt session lock files"
)]
fn test_should_detect_stale_sessions_and_ignore_live_or_covered_ones() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let logs = dir.path();

    // 1. Live lock belonging to a different PID value must be left alone.
    let live = SessionGuard::acquire(logs, 999_991, &Utc::now().to_rfc3339())?;
    // Acquire with current PID would skip self; test directly against another held lock file:
    let _ = check_stale_sessions(logs)?;
    assert!(logs.join("session-999991.lock").exists());
    drop(live);
    assert!(!logs.join("session-999991.lock").exists());

    // 2. Corrupt lock file is removed without synthesizing a report.
    std::fs::write(logs.join("session-999992.lock"), b"not valid metadata")?;
    assert_eq!(check_stale_sessions(logs)?, 0);
    assert!(!logs.join("session-999992.lock").exists());

    // 3. Stale unlocked lock covered by a newer crash report is removed without duplicate.
    let earlier = (Utc::now() - Duration::minutes(10)).to_rfc3339();
    std::fs::write(
        logs.join("session-999993.lock"),
        format!("pid=999993\nstarted={earlier}\nversion=0.1.0\n"),
    )?;
    let covered_name = format!("crash-{}.txt", Utc::now().format("%Y%m%d-%H%M%S%3f"));
    write_atomic(&logs.join(&covered_name), b"Format: 2\n")?;
    assert_eq!(check_stale_sessions(logs)?, 0);
    assert!(!logs.join("session-999993.lock").exists());

    // 4. Stale unlocked lock with NO newer crash report synthesizes Kind: unclean-exit.
    let future_uncovered = (Utc::now() + Duration::minutes(5)).to_rfc3339();
    std::fs::write(
        logs.join("session-999994.lock"),
        format!("pid=999994\nstarted={future_uncovered}\nversion=0.1.0\n"),
    )?;
    assert_eq!(check_stale_sessions(logs)?, 1);
    assert!(!logs.join("session-999994.lock").exists());
    let unseen = unseen_crash_in(logs)?.context("expected synthesized unclean-exit report")?;
    let body = read_crash_report_in(logs, &unseen)?;
    assert!(body.contains("Kind: unclean-exit"), "{body}");
    Ok(())
}

#[test]
fn test_should_balance_recoverable_panic_guards() {
    let outer = EnterRecoverable::new();
    let inner = EnterRecoverable::new();
    drop(inner);
    let caught = std::panic::catch_unwind(|| {
        let _nested = EnterRecoverable::new();
        std::panic::panic_any("recovered");
    });
    assert!(caught.is_err());
    drop(outer);
}

#[cfg(not(all(target_os = "windows", target_arch = "aarch64")))]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test writes and inspects transient dump files"
)]
fn test_should_handle_corrupt_minidump_and_always_delete_dumps() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let pending = dir.path().join("pending-dumps");
    ensure_folder(&pending)?;
    let dmp = pending.join("corrupt.dmp");
    std::fs::write(&dmp, b"not a valid minidump")?;
    let guard = native::DeleteOnDrop(dmp.clone());
    let report = native::parse_dump_for_test(b"not a valid minidump");
    let text = format_report(&report);
    assert!(text.contains("Format: 2"));
    assert!(text.contains("minidump parse failed"));
    drop(guard);
    assert!(!dmp.exists());

    let orphan = pending.join("leftover.dmp");
    std::fs::write(&orphan, b"orphan")?;
    startup_sweep_in(dir.path())?;
    assert!(!orphan.exists());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
#[allow(unsafe_code)]
fn test_should_read_linux_abort_message_and_reject_prot_none() -> Result<()> {
    let page_size = 4096usize;
    let pid = i32::try_from(std::process::id())?;

    // SAFETY: Anonymous private mmap of one page initialized with a valid abort_msg_s header.
    let page = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            page_size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    anyhow::ensure!(page != libc::MAP_FAILED, "mmap failed");
    let msg = b"Assertion 'x != 0' failed.\x00";
    // SAFETY: `page` is a valid writable 4096-byte mapping.
    unsafe {
        let size_u32 = u32::try_from(page_size)?;
        std::ptr::copy_nonoverlapping(
            std::ptr::addr_of!(size_u32).cast::<u8>(),
            page.cast::<u8>(),
            std::mem::size_of::<u32>(),
        );
        std::ptr::copy_nonoverlapping(
            msg.as_ptr(),
            page.cast::<u8>().add(std::mem::size_of::<u32>()),
            msg.len(),
        );
        let mut slot: usize = page.addr();
        let read_back =
            native::read_abort_message_from_pid(pid, std::ptr::addr_of_mut!(slot).addr());
        assert_eq!(read_back.as_deref(), Some("Assertion 'x != 0' failed."));
        let _ = libc::munmap(page, page_size);
    }

    // SAFETY: PROT_NONE page must cause process_vm_readv to fail safely and return None.
    let bad = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            page_size,
            libc::PROT_NONE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    anyhow::ensure!(bad != libc::MAP_FAILED, "PROT_NONE mmap failed");
    unsafe {
        let mut bad_slot: usize = bad.addr();
        assert_eq!(
            native::read_abort_message_from_pid(pid, std::ptr::addr_of_mut!(bad_slot).addr()),
            None
        );
        let _ = libc::munmap(bad, page_size);
    }
    Ok(())
}

#[cfg(not(all(target_os = "windows", target_arch = "aarch64")))]
#[test]
#[ignore = "invoked as a sidecar subprocess by test_should_capture_native_crash_in_sidecar"]
#[expect(
    clippy::disallowed_methods,
    reason = "test server cleans up its socket file before exiting"
)]
fn native_crash_server() -> Result<()> {
    let (Ok(sock), Ok(logs)) = (
        std::env::var("TABULA_TEST_CRASH_SOCKET"),
        std::env::var("TABULA_TEST_LOGS_DIR"),
    ) else {
        return Ok(());
    };
    let sock_path = Path::new(&sock);
    let res = native::run_server(sock_path, Path::new(&logs));
    let _ = std::fs::remove_file(sock_path);
    res.map_err(|e| anyhow::anyhow!("crash server failed: {e}"))
}

#[cfg(not(all(target_os = "windows", target_arch = "aarch64")))]
#[test]
#[ignore = "invoked as a crashing subprocess by test_should_capture_native_crash_in_sidecar"]
fn native_crash_victim() {
    let Ok(sock) = std::env::var("TABULA_TEST_CRASH_SOCKET") else {
        std::process::exit(90);
    };
    let server_pid = std::env::var("TABULA_TEST_SERVER_PID")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(0);
    native::run_victim_for_test(Path::new(&sock), server_pid);
}

#[cfg(not(all(target_os = "windows", target_arch = "aarch64")))]
fn wait_with_timeout(
    child: &mut std::process::Child,
    limit: std::time::Duration,
) -> Result<std::process::ExitStatus> {
    let deadline = std::time::Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("child process timed out after {limit:?}");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[cfg(not(all(target_os = "windows", target_arch = "aarch64")))]
#[test]
#[expect(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    reason = "integration test spawns separate sidecar and victim subprocesses matching production"
)]
fn test_should_capture_native_crash_in_sidecar() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let logs = dir.path().to_path_buf();
    let short_dir = tempfile::Builder::new().prefix("tb-ch-").tempdir()?;
    let sock = short_dir.path().join("crash.sock");
    let exe = std::env::current_exe()?;

    let mut server_child = std::process::Command::new(&exe)
        .args([
            "--exact",
            "diagnostics::tests::native_crash_server",
            "--ignored",
        ])
        .env("TABULA_TEST_CRASH_SOCKET", &sock)
        .env("TABULA_TEST_LOGS_DIR", &logs)
        .spawn()?;

    // Do not poll `sock.exists()` here: on Windows `AF_UNIX`, `Path::exists()` can return `false`
    // even when bound. `run_victim_for_test` already retries `Client::with_name` for 3 seconds.
    let mut victim_child = match std::process::Command::new(&exe)
        .args([
            "--exact",
            "diagnostics::tests::native_crash_victim",
            "--ignored",
        ])
        .env("TABULA_TEST_CRASH_SOCKET", &sock)
        .env("TABULA_TEST_SERVER_PID", server_child.id().to_string())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            let _ = server_child.kill();
            let _ = server_child.wait();
            return Err(err.into());
        }
    };

    let timeout = std::time::Duration::from_secs(15);
    let victim_status = match wait_with_timeout(&mut victim_child, timeout) {
        Ok(status) => status,
        Err(err) => {
            let _ = server_child.kill();
            let _ = server_child.wait();
            return Err(err);
        }
    };
    let server_status = wait_with_timeout(&mut server_child, timeout)?;

    assert!(
        !victim_status.success(),
        "victim process should exit abnormally"
    );
    assert!(
        server_status.success(),
        "server process should exit cleanly: {server_status}"
    );
    assert!(
        sock.symlink_metadata().is_err(),
        "server socket should be removed after exit"
    );

    let report_name = unseen_crash_in(&logs)?.context("expected crash report from sidecar")?;
    let body = read_crash_report_in(&logs, &report_name)?;
    assert!(body.contains("Format: 2"), "{body}");
    assert!(body.contains("app:start"), "{body}");
    assert!(
        !body.contains("minidump capture failed"),
        "sidecar failed to capture minidump:\n{body}"
    );
    assert!(
        body.contains("Modules:"),
        "expected non-empty Modules section:\n{body}"
    );
    assert!(
        body.contains("Backtrace:"),
        "expected non-empty Backtrace section:\n{body}"
    );
    assert!(
        body.contains("  #0  "),
        "expected at least one unwound frame (#0):\n{body}"
    );
    let pending = logs.join("pending-dumps");
    if pending.exists() {
        let dumps: Vec<_> = std::fs::read_dir(pending)?.collect();
        assert!(dumps.is_empty(), "transient .dmp files must be deleted");
    }
    Ok(())
}
