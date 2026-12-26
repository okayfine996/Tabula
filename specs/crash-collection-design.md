# Local-First Crash Collection & Offline Symbolication Design

Status: draft v1 · Last updated: 2026-12-25 · Related: [Product Release PRD](product-release-prd.md)

## 1. Problem, Goals & Non-Goals

### 1.1 Problem

Tabula already writes local panic reports in `src/diagnostics.rs` and surfaces an unread crash banner on the next launch in `src/ui/preferences/about.rs`. Four concrete failure modes prevent this mechanism from turning real user crashes into actionable fixes:

1. **Native crashes are invisible.** `std::panic::set_hook` does not run on OS-level faults (`SIGSEGV`, `SIGBUS`, `SIGABRT`, Windows SEH access violations, stack overflows, double panics). Tabula links native/C/JIT code across GPUI (Metal / Vulkan / DirectX / windowing), `odbc-api` (third-party system ODBC drivers), `rusqlite`, and `quickjs-jit-sys`.
2. **Release backtraces lack line numbers and cannot be symbolicated offline.** Release builds currently run `cargo build --locked --release` without debuginfo or symbol archiving. Stripped binaries emit `<unknown>` or ASLR-shifted virtual addresses without module base offsets or build IDs.
3. **Reporting friction is high and issues cannot be deduplicated.** Users must manually open the log folder, locate the right `crash-*.txt`, navigate to GitHub, fill out the full `bug_report.yml` form (including required reproduction steps), and upload the file. Issue titles carry no crash fingerprint.
4. **Reports lack pre-crash context.** Without a sanitized trail of recent UI/engine actions, a stack trace alone often fails to show which database engine, view, or workflow preceded the crash.

### 1.2 Goals

| # | Goal | Measurable Acceptance Criterion |
| --- | --- | --- |
| G1 | Preserve 100% local-first privacy | Zero automatic network requests on crash or launch; zero SQL, row values, host names, user paths, credentials, CPU registers, or raw stack memory in any persisted crash report |
| G2 | Capture native OS crashes without leaking memory dumps | Out-of-process watcher captures `SIGSEGV`/`SIGABRT`/SEH/Mach crashes on macOS (`arm64`/`x64`), Linux (`x64`/`arm64`), and Windows (`x64`), unwinds locally to `module+0xoffset` frames, and deletes the raw `.dmp` before returning (plus unconditional startup sweep) |
| G3 | Detect silent unclean exits everywhere | Multi-instance-safe file-lock sentinel detects OOM kills, `SIGKILL`, and native crashes on unsupported targets (`windows-arm64`) and records an `unclean-exit` report |
| G4 | Keep release packages small while making every frame symbolicatable | Release packages ship stripped binaries with zero embedded DWARF/PDB; CI archives separated symbols per release and target; `make symbolicate` resolves both panic and native release reports back to demangled Rust symbols and `file:line` |
| G5 | One-click reviewable GitHub reporting | Settings → About displays the full sanitized report text inline; one click copies the report (when needed) and opens a pre-filled `crash_report.yml` GitHub Issue URL with `title` (including fingerprint), `os`, `version`, and `report` |
| G6 | Strictly isolated `unsafe` | `unsafe_code = "deny"` at crate level (`Cargo.toml`); `#[allow(unsafe_code)]` is permitted only inside documented FFI wrappers in `src/diagnostics/native.rs` |

### 1.3 Non-Goals

- Hosted crash-ingestion backends (Sentry, GlitchTip, BugSplat, custom HTTP endpoints) or automatic upload toggles — deferred until a later phase if needed.
- Attaching raw `.dmp` files, heap snapshots, or full `tabula.log` files to GitHub Issues.
- Shipping debug symbols inside end-user installers or `.app`/`.deb`/`.msi` packages.
- Hang/freeze watchdog sampling (may be layered onto the sentinel later without changing the report format).

---

## 2. Architecture

### 2.1 Component Overview

```text
┌──────────────────────────────────────────────────────────────────────────────┐
│  User Machine (100% Local-First; Zero Background Network Traffic)            │
│                                                                              │
│  ┌────────────────────────────────────┐   IPC (minidumper + crash-handler)   │
│  │  Tabula App Process                │────────────────────────────────────┐ │
│  │                                    │  1. Init / Breadcrumb / Panic IPC  │ │
│  │  ┌──────────────────────────────┐  │  2. Linux __abort_msg addr         │ │
│  │  │ diagnostics::breadcrumbs     │  │  3. CrashContext on native fault   │ │
│  │  │ - 32-entry static ring buf   │  │                                    │ │
│  │  │ - try_lock() safe in panic   │  │   ┌──────────────────────────────▼─┐ │
│  │  └──────────────┬───────────────┘  │   │ Tabula Crash Handler Sidecar   │ │
│  │                 │                  │   │ (--crash-handler <sock>,       │ │
│  │  ┌──────────────▼───────────────┐  │   │  exits before GPUI/Tokio/log)  │ │
│  │  │ diagnostics::panic           │  │   │                                │ │
│  │  │ - static-str payload only    │  │   │  - Mirrors 32-entry ring buf   │ │
│  │  │ - EnterRecoverable guard for │  │   │  - Writes temp .dmp to         │ │
│  │  │   catch_unwind workers       │  │   │    logs/pending-dumps/         │ │
│  │  │ - IPC Panic + abort() (Zed)  │  │   │  - Linux: reads __abort_msg    │ │
│  │  │   or backtrace fallback      │  │   │    via process_vm_readv        │ │
│  │  └──────────────┬───────────────┘  │   │  - Unwinds locally via         │ │
│  │                 │                  │   │    minidump-unwind             │ │
│  │  ┌──────────────▼───────────────┐  │   │    (NoSymbolication)           │ │
│  │  │ diagnostics::session         │  │   │  - Strips full paths, drops    │ │
│  │  │ - File::try_lock() sentinel  │  │   │    registers & stack bytes     │ │
│  │  │ - detects dead sessions      │  │   │  - RAII Drop deletes .dmp      │ │
│  │  └──────────────┬───────────────┘  │   └───────────────┬────────────────┘ │
│  └─────────────────┼──────────────────┘                   │                  │
│                    │ atomic write                         │ atomic write     │
│                    ▼                                      ▼                  │
│  ┌─────────────────────────────────────────────────────────────────────────┐ │
│  │  <data_local_dir>/logs/                                                 │ │
│  │  - crash-<UTC-timestamp>.txt   (unified schema, max 10 retained)        │ │
│  │  - crash-seen                  (newest dismissed report filename)       │ │
│  │  - session-<pid>.lock          (live session advisory lock + metadata)  │ │
│  │  - pending-dumps/              (transient .dmp dir; swept on launch)    │ │
│  └───────────────────────────────────┬─────────────────────────────────────┘ │
│                                      │ Next launch                           │
│  ┌───────────────────────────────────▼─────────────────────────────────────┐ │
│  │  UI: Settings → About (src/ui/preferences/about.rs)                     │ │
│  │  - Non-blocking warning notification → jumps to About crash panel       │ │
│  │  - Inline read-only preview of sanitized crash report                   │ │
│  │  - Actions: [Report on GitHub…] [Copy report] [Open log folder] [Dismiss]│
│  └───────────────────────────────────┬─────────────────────────────────────┘ │
└──────────────────────────────────────┼───────────────────────────────────────┘
                                       │ Explicit user click (opens browser)
                                       ▼
┌──────────────────────────────────────────────────────────────────────────────┐
│  GitHub & Maintainer Workflow (Zero Hosted Services)                         │
│                                                                              │
│  ┌──────────────────────────────────┐    ┌────────────────────────────────┐  │
│  │ GitHub Release Assets (from CI)  │    │ GitHub Issue (crash_report.yml)│  │
│  │ - tabula-symbols-<ver>-<target>  │    │ - Pre-filled title/os/version/ │  │
│  │   (.dSYM / .pdb / .debug)        │    │   fingerprint/report           │  │
│  └────────────────┬─────────────────┘    └───────────────┬────────────────┘  │
│                   │ gh release download (cached)         │ paste/save .txt   │
│                   └──────────────────┬───────────────────┘                   │
│                                      ▼                                       │
│                   ┌─────────────────────────────────────┐                    │
│                   │ Local: make symbolicate REPORT=...  │                    │
│                   │ scripts/symbolicate.py              │                    │
│                   │ -> llvm-symbolizer (ELF/Mach-O/PDB) │                    │
│                   │ -> demangled Rust frames + file:line│                    │
│                   └─────────────────────────────────────┘                    │
└──────────────────────────────────────────────────────────────────────────────┘
```

### 2.2 Native Crash Lifecycle Sequence

```text
Tabula App Process             Crash Watcher Child            Local Disk (<logs>)
 │                                    │                                │
 │ 1. main() entry                    │                                │
 │    is_crash_reporter_process()?    │                                │
 │    -> false (GUI mode)             │                                │
 │                                    │                                │
 │ 2. Spawn self with env marker ────▶│ 2a. main() sees env marker     │
 │    (before GPUI/Tokio/logging)     │     enters server loop directly│
 │                                    │     (no window, no Dock icon)  │
 │                                    │                                │
 │ 3. Normal run: UI/engine events    │                                │
 │    push static breadcrumb IPC ────▶│ 3a. Update 32-entry ring buf   │
 │    (non-blocking bounded channel)  │                                │
 │                                    │                                │
 │ 4. Native fault (e.g. SIGSEGV)     │                                │
 │    on_crash(): signal-safe notify ▶│ 4a. Capture minidump via       │
 │    (no alloc, no lock, no log)     │     minidump-writer to ───────▶│ pending-dumps/<id>.dmp
 │                                    │                                │
 │    [App terminates]                │ 4b. Parse bytes with minidump  │
 │                                    │     + minidump-unwind          │
 │                                    │     (NoSymbolication)          │
 │                                    │                                │
 │                                    │ 4c. Extract ONLY reason,       │
 │                                    │     module basename + debug_id,│
 │                                    │     module+0xoffset frames,    │
 │                                    │     breadcrumbs, fingerprint     │
 │                                    │                                │
 │                                    │ 4d. Atomic write sanitized ───▶│ crash-<ts>.txt
 │                                    │                                │
 │                                    │ 4e. RAII Drop unlinks .dmp ───▶│ [DELETE .dmp]
 │                                    │     (runs even on unwind error)│
 │                                    │                                │
 │                                    │ 4f. Watcher exits cleanly (0)  │
 │                                                                     │
 │ 5. Next Tabula launch                                               │
 │    - Unconditionally delete any leftover files in pending-dumps/ ──▶│ [SWEEP]
 │    - Scan session-*.lock via File::try_lock() for dead sessions     │
 │    - unseen_crash() returns newest crash-<ts>.txt                   │
 │    - Show CrashNotice notification -> About panel inline preview    │
```

---

## 3. Unified Crash Report Format & Privacy Contract

Every crash source (`panic`, `native`, `unclean-exit`) writes the same plain-text, human-auditable report schema (`Format: 2`) to `<data_local_dir>/logs/crash-<YYYYMMDD-HHMMSSmmm>.txt`. A single format ensures the UI preview, GitHub Issue prefill, fingerprint deduplication, and `make symbolicate` work identically across all crash kinds.

### 3.1 Canonical Report Layout

```text
Tabula Crash Report
Format: 2
Kind: native
Fingerprint: a1b2c3d4
Version: 0.1.0 (8f2a91c3e)
Target: aarch64-apple-darwin
Build: release
Locale: zh-CN
Mode: gui
Time: 2026-12-25T05:18:29.123Z
Uptime: 142s
Thread: main
Reason: SIGSEGV / SEGV_MAPERR
Location: unknown

Breadcrumbs:
  +0001.2s app:start
  +0004.8s view:connections
  +0012.3s engine:odbc:connect
  +0141.9s action:query:run

Modules:
  tabula  debug-id=7F4A2B1C9E8D4F30A1B2C3D4E5F607180  code-id=7f4a2b1c9e8d4f30a1b2c3d4e5f60718
  libodbc.2.dylib  debug-id=000000000000000000000000000000000  code-id=none

Backtrace:
  #0  libodbc.2.dylib+0x00018a40  [context]
  #1  tabula+0x0041c2a0  [fp]
  #2  tabula+0x0041b914  [fp]
  #3  tabula+0x001920e8  [fp]
```

For `Kind: panic`:
- `Reason` holds the `&'static str` panic payload, or `(omitted: dynamic panic message)` when the payload is not `&'static str` (preserving the existing invariant in `src/diagnostics.rs`).
- `Location` holds `file:line:col` normalized to a repository-relative path (via CI `--remap-path-prefix` plus runtime prefix stripping).
- `Modules` lists at least `tabula` with its build-embedded/runtime identifier when available, and `Backtrace` lists `#N tabula+0x<relative_offset>` (plus `<other>+0x<relative_offset>` for non-Tabula frames, and resolved symbol names when present in non-stripped debug builds).

For `Kind: unclean-exit`:
- `Reason` is `process terminated without a panic or minidump (possible OOM kill, OS termination, or unhandled native crash)`.
- `Backtrace` is omitted; `Breadcrumbs` holds the last persisted milestone (or `none`), and the report notes the session start timestamp and last-seen time.

### 3.2 Fingerprint Algorithm

To help maintainers group duplicate GitHub Issues without a backend:
- Compute `SHA-256` over:
  - `Kind` (`panic` / `native` / `unclean-exit`)
  - `Reason` (for `native`: signal/exception token; for `panic`: normalized `Location` + static message)
  - Up to the first 5 frames belonging to `tabula` (relative offset `0x...` for `native`/`panic`, or normalized symbol name in debug builds)
- Encode the first 4 bytes as 8 lowercase hex characters (`Fingerprint: a1b2c3d4`).
- Include `[Crash][a1b2c3d4]` in the pre-filled GitHub Issue title so GitHub search immediately surfaces duplicates for the same release.

### 3.3 Whitelist-Only Breadcrumbs

Breadcrumbs MUST use a closed, compile-time-checked Rust enum — never arbitrary `String` payloads:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreadcrumbKind {
    AppStart,
    ViewChanged(ViewArea),
    EngineAction(EngineSlug, EngineOp),
    JobRunStarted,
    SettingsChanged,
}
```

- Every variant formats exclusively to a static ASCII token (e.g., `engine:sqlite:query`, `view:settings`, `view:about`, `job:start`, `settings:changed`).
- `EngineSlug` stores a fixed 24-byte lowercase ASCII slug derived from `EngineInfo::name` (using the engine contract's static identifier, not ad-hoc `DatabaseKind` matches outside allowed locations per `specs/database-engine-design.md`).
- Capacity is strictly bounded: `MAX_BREADCRUMBS = 32` (FIFO ring buffer).
- In-process storage uses `parking_lot::Mutex<VecDeque<Breadcrumb>>` accessed via `try_lock()` in the panic hook so a panic while holding the mutex never deadlocks.

### 3.4 Hard Limits & Budgets

| Constant | Value | Rationale |
| --- | --- | --- |
| `MAX_REPORTS` | `10` | Matches existing rotation policy in `src/diagnostics.rs` |
| `MAX_REPORT_BYTES` | `64 KiB` | Bound both disk writes and UI preview reads via `local_file::read_text` |
| `MAX_FRAMES` | `64` | Bound stack walk time and report size |
| `MAX_MODULES` | `32` | Include only modules referenced by `Backtrace` frames (plus `tabula`) |
| `MAX_BREADCRUMBS` | `32` | Fixed ring buffer in app and watcher child |
| `MAX_DMP_BYTES` | `32 MiB` | Hard cap when reading a transient `.dmp` for unwinding (defense against corrupt/hostile files) |
| `ISSUE_URL_BUDGET_BYTES` | `3,500` | Safe cross-browser GitHub query-string limit; triggers automatic clipboard fallback when exceeded |

---

## 4. Capture Subsystems

### 4.1 Rust Panic Capture (`src/diagnostics/panic.rs`)

- Replaces `std::backtrace::Backtrace::force_capture()` with `backtrace::Backtrace::new_unresolved()` (from the `backtrace` crate, `MIT OR Apache-2.0`).
- Determines `tabula`'s runtime load base address once using `frame.module_base_address()` on Windows and `libc::dladdr` (via `native::resolve_address_module`) on Unix (where `backtrace`'s `libunwind` backend returns `None`).
- For each captured frame (up to `MAX_FRAMES`), computes `relative_offset = ip.addr().checked_sub(base.addr())`:
  - Frames whose base matches `tabula`'s base are emitted as `tabula+0x{offset:08x}`.
  - Frames belonging to other modules are emitted as `<basename>+0x{offset:08x}` (via `dladdr` on Unix) or `<external>+0x{offset:08x}` on Windows, never exposing user filesystem paths.
  - Call-site instruction semantics: frame `#0` is recorded as exact PC; caller frames `#1..` subtract 4 bytes on `aarch64` or 1 byte on `x86_64` in `diagnostics::panic` so both panic fallback reports and `minidump-unwind` reports uniformly record call-site instruction offsets for `make symbolicate`.
- In debug builds (`cfg!(debug_assertions)`), frames also resolve inline symbol names for local developer ergonomics while preserving the `tabula+0x...` offset column so offline symbolication can be tested locally.
- Chains to the previous panic hook after saving the report atomically via `local_file::write_atomic`.

### 4.2 Native Crash Capture (`src/diagnostics/native.rs`)

#### Crate Selection & Platform Matrix

Verified against upstream repositories (December 2026):

| Crate | Version | License | Role |
| --- | --- | --- | --- |
| `crash-handler` | `0.8.1` | `MIT OR Apache-2.0` | Low-level signal / SEH / Mach exception handler (includes built-in `ScopedSuspend` for macOS sibling threads) |
| `minidumper` | `0.11` | `MIT OR Apache-2.0` | Out-of-process IPC client & server driving `minidump-writer` |
| `minidump` | `0.28` | `MIT` | Pure-Rust minidump binary parser |
| `minidump-unwind` | `0.28` | `MIT` | Pure-Rust stack walker with `NoSymbolication` support (added in `0.28.0`), minimal dependency footprint compared to `minidump-processor` |
| `backtrace` | `0.3` | `MIT OR Apache-2.0` | Unresolved stack capture for fallback panic reporting |
| `libc` / `windows-sys` | `0.2` / `0.61` | `MIT OR Apache-2.0` | Unix `dladdr` fallback base resolution, Linux `dlvsym` + `process_vm_readv` for glibc `__abort_msg`, Windows `CreateProcessW` (`STARTF_FORCEOFFFEEDBACK | CREATE_NO_WINDOW`) |

All licenses are permitted in `deny.toml`.

**Target Support Matrix (Tabula's 6 Release Targets):**

| Release Target | Rust Triple | `crash-handler` / `minidumper` | Behavior |
| --- | --- | --- | --- |
| `macos-arm64` | `aarch64-apple-darwin` | Supported | Full native crash capture + local unwind (`crash-handler` `ScopedSuspend`) |
| `macos-x64` | `x86_64-apple-darwin` | Supported | Full native crash capture + local unwind (`crash-handler` `ScopedSuspend`) |
| `windows-x64` | `x86_64-pc-windows-msvc` | Supported | Full native crash capture + local unwind + `STARTF_FORCEOFFFEEDBACK` |
| `linux-x64` | `x86_64-unknown-linux-gnu` | Supported | Full native crash capture + local unwind + glibc `__abort_msg` |
| `linux-arm64` | `aarch64-unknown-linux-gnu` | Supported | Full native crash capture + local unwind + glibc `__abort_msg` |
| `windows-arm64` | `aarch64-pc-windows-msvc` | Unsupported upstream (`minidump-writer` / `crash-handling`) | Compiled out via `#[cfg(not(all(target_os = "windows", target_arch = "aarch64")))]`; falls back cleanly to panic hook + unclean-exit sentinel |

#### Startup Ordering Invariant

`diagnostics::maybe_run_crash_handler()` MUST execute at the very top of `main()`, **before**:
- `diagnostics::start_logging()` (sidecar must never open or rotate `tabula.log`)
- `runtime::AppRuntime::new()` (sidecar needs no Tokio multi-thread pool)
- `gpui_kit::application()` and `dock_icon::install()` (sidecar must never initialize AppKit/Win32/Wayland or spawn a second macOS Dock icon)

In the parent process:
- Skip spawning the sidecar for short-lived CLI commands (`--version`, `-V`, `--help`, `-h`, `list-jobs`).
- Spawn the sidecar for GUI launches (and `run-job`) as `<exe> --crash-handler <socket_path> <logs_dir>` with a per-PID socket `<logs>/crash-handler-<pid>.sock` (avoids Zed #41471 multi-window collision; on `sun_path` overflow, falls back to `env::temp_dir()` while still passing explicit `<logs_dir>`).
- If sidecar spawning or IPC connection fails (e.g., restricted sandbox, permission error), clean up the socket, log a single `tracing::warn!`, and continue starting Tabula normally — crash collection MUST NEVER block app startup.
- Hold the returned guard for the lifetime of `main()`; drop it on clean shutdown so the sidecar exits on client disconnect and is reaped cleanly.

#### Zed Unified Panic + Native Crash Flow & Signal-Safety

- Recoverable `catch_unwind` workers (`src/engine/sqlite/driver/worker.rs` via `EnterRecoverable`, `src/db/ssh_tunnel.rs` via `RecoverableFuture` per poll) mark expected worker panics so they unwind cleanly instead of aborting Tabula.
- For fatal Rust panics, when the sidecar is connected, the panic hook serializes `PANIC_IN_PROGRESS` (preventing concurrent panics from racing on `socket.recv()`), sends `PanicMsg { thread, location, message }` (using strict `&'static str` payload allowlisting) under `send_lock`, verifies reachability with `client.ping().is_ok()` (which also acts as a macOS Unix-stream barrier before Mach dump), and triggers a native dump (Windows `simulate_exception(Some(234))`, macOS `simulate_exception(None)`, Linux `simulate_signal(SIGABRT)`, then `abort()`).
- A bounded `std::sync::mpsc::sync_channel::<IpcCmd>(64)` + single background thread (`tabula-crash-ipc`) forwards breadcrumbs and metadata refreshes under `send_lock` (never calling `recv()`), preventing stream write interleaving or `recv()` races. `server.run` passes `None` for `stale_timeout` and relies on an initial 10 s connect watchdog plus `on_client_disconnected(0) -> LoopAction::Exit`.
- `CrashHandler::attach` callback does NO heap allocation, NO locking, and NO logging (strictly async-signal-safe), uses `REQUESTED_MINIDUMP` `swap(true)` to avoid duplicate dumps, relies on `crash-handler`'s built-in macOS `ScopedSuspend`, and returns `CrashEventResult::Handled(client.request_dump(context).is_ok())`.

#### Local Unwind & Unconditional `.dmp` Erasure

Inside the healthy sidecar's `on_minidump_created(result)` callback:
1. Record the created `.dmp` path in `ServerState.pending_dump_path` during `create_minidump_file()`, and immediately guard it with `DeleteOnDrop` at the top of `on_minidump_created` so partial `.dmp` files are deleted even when capture returns `Err`. On `Ok(binary)`, close `binary.file` before reading and deleting so Windows never encounters a file-sharing lock.
2. On Linux while the parent is parked waiting for the dump ack, read glibc's `__abort_msg` via `process_vm_readv` with page-multiple bounds checks (`size > 0 && size % 4096 == 0`, capped at `4096 - 4` bytes and `MAX_ABORT_MSG_BYTES`) and `sanitize_abort_message`.
3. Enforce `metadata.len() <= MAX_DMP_BYTES`.
4. Parse with `minidump::Minidump::read(buffer)` and run `minidump_unwind::walk_stack` with a no-op `NoSymbols` `SymbolProvider` on the crashing thread only.
5. Extract ONLY:
   - `CrashReason` (`SIGSEGV`, `EXCEPTION_ACCESS_VIOLATION`, etc.)
   - Up to `MAX_FRAMES` frames formatted as `<module_basename>+0x<relative_offset> [<trust>]`
   - For referenced modules only: `basename` (strip all directory components via both `/` and `\` splitting so Windows/Unix paths never leak usernames), `debug_id`, and `code_id`
6. Combine with the sidecar's mirrored 32-entry breadcrumb ring buffer, `panic_info` (if panic-triggered), `abort_message` (Linux), and `MetaMsg` passed at startup (and refreshed after locale settings load).
7. Write the unified `Format: 2` report atomically to `<logs_dir>/crash-<ts>.txt`.
8. If minidump creation or unwinding fails (e.g., Flatpak blocking `ptrace` on Linux without `--allow=devel`), still write a minimal `Format: 2` report containing the error/reason, `panic_info`/`abort_message`, and breadcrumbs.
9. `DeleteOnDrop` deletes `<logs_dir>/pending-dumps/<id>.dmp`.

#### Platform Caveats

- **macOS Hardened Runtime**: `minidumper` passes `mach_task_self()` over Mach IPC rather than calling `task_for_pid`, so `com.apple.security.get-task-allow` is NOT required. Verify on a signed & notarized `Tabula.app` build.
- **macOS Mach exception message coverage**: `crash-handler 0.8.1` handles `Exception` (2405) and `ExceptionStateIdentity` (2407) and still panics on unrecognized Mach message IDs; track upstream `crash-handler` releases for future macOS versions.
- **Windows startup busy cursor & console flash**: Spawn sidecar via `CreateProcessW` with `STARTF_FORCEOFFFEEDBACK` and `CREATE_NO_WINDOW`.
- **Linux `ptrace` / Yama `ptrace_scope`**: Call `handler.set_ptracer(Some(child_pid))` so default Ubuntu `ptrace_scope=1` works. In Flatpak/container sandboxes that block `ptrace`, step 8 guarantees degraded-but-useful reporting without crashing the sidecar.

### 4.3 Unclean Exit Sentinel (`src/diagnostics/session.rs`)

- On GUI startup (and `run-job`), create `<data_local_dir>/logs/session-<pid>.lock` (rejecting symlinks via `symlink_metadata().is_file()`), acquire an exclusive non-blocking OS lock via `std::fs::File::try_lock()` (stable since Rust 1.89, zero `unsafe`, kernel-released automatically on process exit or `SIGKILL`), and write bounded `key=value` metadata (`pid`, `started`, `version`, `target`, `locale`, `mode`).
- Scan existing `session-*.lock` files (excluding current PID and non-regular files/symlinks):
  - If `File::try_lock()` returns `Err(TryLockError::WouldBlock)`: another live Tabula instance owns it — leave untouched.
  - If `File::try_lock()` succeeds: that previous instance terminated abnormally without removing its lock file.
    - Check whether a `crash-*.txt` exists with timestamp >= `started`.
    - If **no** matching crash report exists, synthesize a `Kind: unclean-exit` report (`crash-<ts>.txt`).
    - Delete the stale `session-<pid>.lock` file.
- On clean exit from `main()`, release the lock and delete `session-<pid>.lock`.

---

## 5. Separate Symbols Pipeline & Offline Symbolication

### 5.1 Release Build Configuration

In `Cargo.toml`:
```toml
[profile.release]
debug = "line-tables-only"
```

Why `debug = "line-tables-only"` (not `debug = "full"` or `strip` in `Cargo.toml`):
- Produces exact file names, line numbers, and inline frames at a fraction of `debug = "full"` disk/link cost.
- Leaves stripping to the packaging pipeline so Linux CI can extract `.debug` before stripping `target/release/tabula`.

In CI release builds (`RUSTFLAGS`):
- `-C force-frame-pointers=yes`: Essential on `x86_64` so local symbol-less `minidump-unwind::NoSymbolication` walks clean frame-pointer chains instead of noisy stack scanning (negligible runtime overhead; `aarch64` preserves frame pointers by default).
- `--remap-path-prefix=<workspace>=tabula --remap-path-prefix=<cargo_home>=cargo`: Prevents CI runner paths from leaking into panic `Location` or symbol files.

### 5.2 Per-Platform Symbol Split & Strip Rules

| Platform | Cargo `split-debuginfo` | Symbol Artifact Extracted | Shipped Binary Stripping | Matching Key |
| --- | --- | --- | --- | --- |
| macOS (`arm64`, `x64`) | `CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO=packed` | `target/release/tabula.dSYM` → `tabula-symbols-<ver>-macos-<arch>.tar.gz` | `strip -x target/release/tabula` (before `cargo packager` and code signing) | Mach-O UUID (`debug-id`) |
| Windows (`x64`, `arm64`) | default (`packed`) | `target/release/tabula.exe` + `target/release/tabula.pdb` → `tabula-symbols-<ver>-windows-<arch>.zip` (required by `llvm-symbolizer --obj=tabula.exe --pdb=tabula.pdb`) | `rm -f target/release/tabula.pdb` after zipping; `cargo packager` bundles only `tabula.exe` | PE/PDB GUID + Age (`debug-id`) |
| Linux (`x64`, `arm64`) | default (`off`; avoid `.dwp`) | `objcopy --only-keep-debug --compress-debug-sections=zlib target/release/tabula target/release/tabula.debug` → `tabula-symbols-<ver>-linux-<arch>.tar.gz` | `objcopy --strip-all target/release/tabula` (preserves `.note.gnu.build-id`) | ELF `.note.gnu.build-id` (`code-id` / `debug-id`) |

**CI Packaging Verification Gate (`.github/workflows/package.yml`):**
1. Extract and archive symbol bundle for every target in the 6-target matrix.
2. Assert the symbol archive exists, is non-empty, and carries a valid UUID / Build ID matching the stripped binary.
3. Assert the binary packaged into `dist/` contains **no** `.debug_info` / `.debug_line` sections (macOS/Linux) and **no** `.pdb` file (Windows).
4. Upload symbol archives as `tabula-symbols-<ver>-<artifact>.{tar.gz,zip}` alongside the GitHub Release assets (listed in `SYMBOLS-SHA256SUMS.txt`) so symbols never expire after GitHub Actions' 90-day artifact retention window.

### 5.3 Offline Symbolication (`make symbolicate`)

Add a Makefile target (`Makefile`) backed by `scripts/symbolicate.py` (stdlib Python 3, zero extra Cargo dependencies in Tabula's `Cargo.lock`):

```bash
# Auto-locate or fetch symbols for the report's Version + Target via `gh release download`
make symbolicate REPORT=/path/to/crash.txt

# Or pass a local symbol file / directory directly
make symbolicate REPORT=/path/to/crash.txt SYMBOLS=/path/to/tabula.dSYM
```

How `scripts/symbolicate.py` works:
1. Parses `Format: 2` headers (`Version`, `Target`, `Modules`, `Backtrace`).
2. Locates `llvm-symbolizer`: checks `$LLVM_SYMBOLIZER`, then `$(rustc --print sysroot)/lib/rustlib/<host>/bin/llvm-symbolizer` (from `rustup component add llvm-tools`), then `PATH`.
3. Resolves the matching debug file (`.dSYM`, `.pdb`, or `.debug`) from `SYMBOLS` or local cache `.cache/symbols/<version>/<target>/` (downloading via `gh release download v<version> -p "tabula-symbols-*"` when absent).
4. Verifies `debug-id` / `build-id` match between the report's `Modules` entry and the symbol file (refusing mismatched symbols with a clear error instead of printing bogus frames).
5. Passes the call-site instruction offsets recorded in Format 2 directly to `llvm-symbolizer --demangle --inlines --relative-address` (which natively supports ELF `.debug`, Mach-O `.dSYM`, and Windows `.pdb` on macOS/Linux/Windows without Windows DIA SDK), and prints the fully resolved stack trace with source paths and line numbers.

---

## 6. UI & GitHub Issue Workflow

Designed in accordance with `gpui-kit-design-guides` (*Design thesis*, *Start from the task*, *Button vs Link*, *Tokens before values*, *Interface language*):

### 6.1 Task & Surface Hierarchy

- **Entry notification (unchanged pattern, clarified scope)**: On launch, `Workspace::report_at_start` checks `unseen_crash()` on the blocking pool. If an unseen report exists, push one warning `Notification` (`id::<CrashNotice>`) with action button `查看详情` / `View details` that navigates directly to Settings → About (`PAGE`).
- **About page crash panel (`src/ui/preferences/about.rs`)**:
  - **Primary task**: Let the user inspect the sanitized report, verify no private data is present, and optionally file a GitHub Issue or copy the report.
  - **Report preview region**: A bounded, scrollable read-only container styled exclusively with `cx.theme()` semantic tokens (`bg(cx.theme().secondary)`, `border_color(cx.theme().border)`, `rounded(theme.radius)`, `p_3`, monospace `text_xs`, `max_h(rems(15.0))`) showing the exact content of `crash-<ts>.txt` (loaded asynchronously on the blocking pool via `local_file::read_text(..., MAX_REPORT_BYTES)`).
  - **Action bar** (using `Button` for all commands, never `Link` styled as a command):
    1. `Button("crash-report-github")` (default emphasis, label `在 GitHub 上反馈…` / `Report on GitHub…` with single ellipsis `…` because it opens an external browser form): disabled/loading while preview loads; opens pre-filled `crash_report.yml` URL; if the report exceeds `ISSUE_URL_BUDGET_BYTES`, copies the full report to clipboard first and shows a `Notification::info` telling the user to paste (`Cmd+V` / `Ctrl+V`).
    2. `Button("crash-copy")` (outline/ghost, label `复制报告` / `Copy report`): copies full sanitized report text to clipboard and shows `Notification::success`.
    3. `Button("crash-folder")` (outline/ghost, label `打开日志文件夹` / `Open log folder`): opens `diagnostics::folder()`.
    4. `Button("crash-dismiss")` (ghost, label `不再提示` / `Dismiss`): calls `mark_crash_seen(&name)` and hides the crash section.
  - **Disclosure copy**: Keeps the calm, factual statement: *"报告 {name} 保存在本机，不包含 SQL、数据、主机名、密码或本机路径。发送前可直接审阅下方内容，并一键预填到 GitHub 问题表单。"*
  - **Layout & tokens**: All new elements in the crash preview panel use `cx.theme()` tokens and `rem`-based scale helpers (`gap_2`, `p_3`, `rems(15.0)`) — zero raw hex/`rgb` literals and no new `px(...)` layout literals. Domain-derived `ElementId`s only.

### 6.2 Dedicated GitHub Issue Template (`.github/ISSUE_TEMPLATE/crash_report.yml`)

Add `.github/ISSUE_TEMPLATE/crash_report.yml` with `labels: ["bug", "crash"]` and pre-fillable field IDs:
- `title`: `[Crash][<fingerprint>] <kind> in <version> (<target>)`
- `os`: dropdown matching the exact 6 release targets (`macOS (Apple Silicon)`, `macOS (Intel)`, `Windows (x64)`, `Windows (ARM64)`, `Linux (x64)`, `Linux (ARM64)`)
- `version`: `diagnostics::version()` (e.g. `0.1.0 (8f2a91c3e)`)
- `fingerprint`: 8-char hex fingerprint
- `what_happened`: optional textarea ("What were you doing right before Tabula closed?")
- `report`: required textarea pre-filled with the sanitized `Format: 2` report (or clipboard paste instruction when over `ISSUE_URL_BUDGET_BYTES`)

URL construction uses the existing `percent-encoding` crate in `Cargo.toml` — zero new dependencies.

---

## 7. Security, Privacy & Threat Model

| Threat | Mitigation | Verification |
| --- | --- | --- |
| Raw `.dmp` leaks SQL, result rows, or credentials from thread stack memory | `.dmp` is written to a private `pending-dumps/` subdir, unwound locally in the watcher child extracting ONLY `module+0xoffset` + `debug-id`, and deleted unconditionally by an RAII `Drop` guard (closing the handle first and covering both `Ok` and `Err`); startup unconditionally purges any leftover files in `pending-dumps/` | Unit test for RAII deletion on both success & corrupt `.dmp`; integration test verifying zero `.dmp` files remain after native crash |
| Dynamic panic payload quotes user data | Retain strict `payload.downcast_ref::<&'static str>()` whitelist; all `String` payloads are replaced by `(omitted: dynamic panic message)` | Existing + extended unit test in `src/diagnostics/` |
| Local username leaks via file paths in minidump module lists, panic locations, or abort assertions | Strip all directory prefixes from module names (basename only); apply `--remap-path-prefix` in CI; sanitize absolute paths (including quoted/parenthesized/`key='...'` tokens) in abort assertions | Unit tests with Unix `/Users/alice/...` and Windows `C:\Users\alice\...` paths |
| Corrupt or hostile `.dmp` / `crash-*.txt` / `session-*.lock` triggers DoS or panic on startup | Enforce `MAX_DMP_BYTES`, `MAX_REPORT_BYTES`, `MAX_FRAMES`, `MAX_MODULES`; reject symlinks on session locks; parse with fallible `Result` only; no `unwrap`/`expect`/`[]` indexing | Unit tests feeding truncated, oversized, symlinked, and malformed files |
| Shipped release binary accidentally includes debuginfo or `.pdb` | Dedicated CI verification step inspects packaged artifacts before upload and fails the release job if DWARF or `.pdb` is present or if UUID/Build-ID mismatches | CI workflow gate in `.github/workflows/package.yml` |

---

## 8. Rust Engineering Norms Binding (`AGENTS.md`)

| `AGENTS.md` Section | Concrete Binding for This Feature |
| --- | --- |
| Safety (`unsafe_code = "deny"`) | `unsafe_code = "deny"` at crate level (`Cargo.toml`). Tightly-scoped `#[allow(unsafe_code)]` is permitted only inside documented FFI wrappers in `src/diagnostics/native.rs` (`make_crash_event`, Unix `dladdr`, Linux `dlvsym` / `process_vm_readv` / `getppid`, Windows `CreateProcessW`). Pointer offsets use safe `ptr::addr()`; session locks use safe `std::fs::File::try_lock()`. |
| Error Handling | `anyhow::Result` with `.context()` at `main()` / UI boundaries and bounded fallback strings in the sidecar / panic hook. Zero `unwrap()` or `expect()` in production code. |
| Async & Concurrency | UI reads crash reports and marks seen on `AppRuntime::run_blocking`. Breadcrumb/metadata IPC forwarding uses a bounded `sync_channel` (`try_send`) + `send_lock` serialization so UI/Tokio threads never block and stream writes never interleave. Panic hook uses `parking_lot::Mutex::try_lock()` and `PANIC_IN_PROGRESS`. |
| `clippy.toml` Disallowed `std::fs` | Synchronous `std::fs` calls inside the panic hook, sidecar process (no Tokio runtime), and blocking startup sweep carry `#[expect(clippy::disallowed_types / disallowed_methods, reason = "...")]` matching existing `src/diagnostics.rs`. |
| Type Design & API | Closed `CrashKind`, `BreadcrumbKind`, `ViewArea`, `EngineSlug`, `EngineOp` types with `#[derive(Debug)]` and doc comments (`missing_docs`, `missing_debug_implementations` clean). No `Option<Vec<_>>`. |
| Automation via `Makefile` | Local symbolication exposed via `make symbolicate`, not an undocumented ad-hoc shell command. |
| Supply Chain (`deny.toml`) | All added crates (`crash-handler`, `minidumper`, `minidump`, `minidump-unwind`, `backtrace`, `libc`, `windows-sys`) use licenses permitted in `deny.toml`; verify with `cargo deny check` / `scripts/third-party-licenses.py`. |
| UI & GPUI Kit | Follow `gpui-kit-design-guides` and `gpui-kit` coding guides; test crash UI interactions with `#[gpui_kit::test]` in `src/ui/tests.rs`. |

---

## 9. Key Decisions

### D1 — Use Zed's direct `crash-handler` + `minidumper` sidecar architecture
- **Context**: Native crash capture matching Zed's proven design, with `unsafe_code = "deny"` relaxed from `forbid` and isolated strictly to `src/diagnostics/native.rs`.
- **Alternatives considered**: (a) `minidumper-child` wrapper (extra abstraction, harder to match Zed's `CreateProcessW` `STARTF_FORCEOFFFEEDBACK`, macOS `mach2` thread suspend/resume, and Linux glibc `__abort_msg` recovery); (b) Google `crashpad-rs` (C++ / `depot_tools` build complexity across 6 platforms); (c) In-process `sigaction` handler (fragile on macOS/Windows).
- **Decision**: Use `crash-handler 0.8.1` + `minidumper 0.11` directly following Zed's `crates/crashes/src/crashes.rs`, combined with Tabula's local unwind + immediate `.dmp` erasure.
- **Why**: Gives full control over Zed's production fixes (macOS 26 Mach exception handling, thread freeze before dump, Linux `set_ptracer` + `__abort_msg`, Windows `STARTF_FORCEOFFFEEDBACK`) and unifies fatal panics + native crashes through one sidecar.
- **Pinned by**: § 4.2, § 8.

### D2 — Unwind `.dmp` locally inside the sidecar and delete `.dmp` immediately
- **Context**: Protecting database users' SQL, query results, and secrets in stack memory.
- **Alternatives considered**: (a) Keep `.dmp` locally for user attachment to GitHub Issues (unacceptable privacy risk); (b) Unwind lazily on next launch (leaves raw stack memory on disk until restart).
- **Decision**: Unwind inside the sidecar's `on_minidump_created` callback with `minidump-unwind::NoSymbolication`, write only `module+0xoffset` + `debug-id`, and delete `.dmp` via an RAII guard (plus startup sweep).
- **Why**: Eliminates persistent storage of raw stack memory while keeping native crash traces fully symbolicatable offline.
- **Pinned by**: § 2.2, § 4.2, § 7.

### D3 — Gate native crash sidecar off on `windows-arm64`
- **Context**: Tabula ships 6 platform targets including `aarch64-pc-windows-msvc`.
- **Alternatives considered**: Block `windows-arm64` release or maintain a custom fork of `minidump-writer`.
- **Decision**: Gate `crash-handler`, `minidumper`, and `windows-sys` with `#[cfg(not(all(target_os = "windows", target_arch = "aarch64")))]` and rely on panic hook + unclean-exit sentinel on `windows-arm64`.
- **Why**: Upstream `crash-handling` and `minidump-writer` do not yet support `aarch64-pc-windows-msvc`; graceful degradation keeps all 6 release targets green and trivial to enable once upstream lands support.
- **Pinned by**: § 4.2, § 4.3.

### D4 — Separate symbols per OS (avoid Linux `.dwp`), strip in CI, symbolicate with `llvm-symbolizer`
- **Context**: Small end-user installers + reliable offline symbolication for all 6 targets from any maintainer laptop.
- **Alternatives considered**: (a) Ship `line-tables-only` inside user binaries (larger installers); (b) `split-debuginfo = "packed"` on Linux (`.dwp` tooling incompatibilities); (c) Build a custom Rust CLI using `symbolic` (adds heavy build/audit dependencies).
- **Decision**: Use `debug = "line-tables-only"` + `-C force-frame-pointers=yes`; split `.dSYM` (macOS), `.pdb` (Windows), and `objcopy --only-keep-debug` `.debug` (Linux); archive on GitHub Releases; symbolicate locally via `make symbolicate` (`scripts/symbolicate.py` + `llvm-symbolizer`).
- **Why**: `llvm-symbolizer` (available via `rustup component add llvm-tools`) natively reads ELF `.debug`, Mach-O `.dSYM`, and Windows `.pdb` cross-platform with zero extra Cargo dependencies.
- **Pinned by**: § 5.1, § 5.2, § 5.3.

### D5 — Emit ASLR-independent `module+0xoffset` for Rust panics too
- **Context**: Stripped release binaries cannot resolve symbol names or line numbers via `std::backtrace::Backtrace::force_capture()` alone.
- **Alternatives considered**: Keep `std::backtrace::Backtrace::force_capture()` only (produces `<unknown>` on stripped Windows/macOS/Linux binaries).
- **Decision**: Use Zed's unified `Panic` IPC + `abort()` when the sidecar is connected, and fall back to `backtrace::Backtrace::new_unresolved()` computing `ip.addr() - module_base_address.addr()` when unavailable.
- **Why**: Unifies panic and native reports onto the exact same offline `make symbolicate` workflow with zero `unsafe`.
- **Pinned by**: § 3.1, § 4.1.

### D6 — Multi-instance-safe unclean-exit detection via `File::try_lock()`
- **Context**: Detecting OOM kills, `SIGKILL`, and unhandled faults when users may run multiple Tabula windows/processes.
- **Alternatives considered**: Single `session.active` file (false positives with 2 instances) or OS PID-liveness syscalls (needs `unsafe` / platform-specific FFI + PID-reuse races).
- **Decision**: Hold an exclusive `std::fs::File::try_lock()` on `session-<pid>.lock`.
- **Why**: Standard library (Rust 1.89+), zero `unsafe`, cross-platform, and automatically released by the OS kernel upon any abnormal termination.
- **Pinned by**: § 4.3.

### D7 — Dedicated `crash_report.yml` template + clipboard-assisted URL prefill
- **Context**: Existing `bug_report.yml` requires manual reproduction steps and only pre-fills `version`.
- **Alternatives considered**: Reuse `bug_report.yml` with only `version` prefilled.
- **Decision**: Add `.github/ISSUE_TEMPLATE/crash_report.yml` (`labels: ["bug", "crash"]`) and pre-fill `title`, `os`, `version`, `fingerprint`, and `report` with a 3.5 KB URL budget and automatic clipboard fallback.
- **Why**: Minimizes user friction while keeping every report reviewable before leaving the machine.
- **Pinned by**: § 6.1, § 6.2.

---

## 10. Dependency-Ordered Implementation Plan

| Phase | Scope | Key Files | Exit Criteria & Scoped Verification |
| --- | --- | --- | --- |
| **Phase 0 — Dependency & Policy Setup** | Relax `unsafe_code = "forbid"` to `"deny"` (isolated to `src/diagnostics/native.rs`); add `crash-handler 0.8.1`, `minidumper 0.11`, `minidump 0.28`, `minidump-unwind 0.28`, `backtrace 0.3`, `libc 0.2` (Unix), `windows-sys 0.61` (`Win32_Foundation`, `Win32_Security`, `Win32_System_Threading`). | `Cargo.toml`, `src/main.rs`, `AGENTS.md`, `CLAUDE.md`, `deny.toml` | `cargo fetch`, `make check-agent-sync`, license script green. |
| **Phase 1 — Unified Report Foundation, Breadcrumbs, Panic Offsets & Session Sentinel** | Refactor `src/diagnostics.rs` into `src/diagnostics/` (`mod.rs`, `report.rs`, `breadcrumbs.rs`, `panic.rs`, `session.rs`). Implement `Format: 2` schema, fingerprint, whitelist `BreadcrumbKind` ring buffer, `EnterRecoverable` / `RecoverableFuture` guards for `catch_unwind` workers, ASLR-independent `tabula+0xoffset` panic fallback (`dladdr` on Unix), and `File::try_lock()` unclean-exit sentinel. | `src/diagnostics/*`, `src/engine/sqlite/driver/worker.rs`, `src/db/ssh_tunnel.rs`, `src/i18n.rs`, `src/main.rs` | Unit tests pass for redaction, path stripping, fingerprint stability, Unix `dladdr` ASLR offsets, dead-session detection, symlink lock rejection, `EnterRecoverable`, and hostile-file bounds. |
| **Phase 2 — Zed-Style Native Crash Handler Sidecar & Local Unwind** | Implement `src/diagnostics/native.rs` with `crash-handler 0.8.1` + `minidumper 0.11` (gated off on `windows-arm64`), `crash-handler` built-in macOS `ScopedSuspend`, Linux `set_ptracer` + glibc `__abort_msg` recovery, Windows `CreateProcessW` (`STARTF_FORCEOFFFEEDBACK | CREATE_NO_WINDOW`), serialized IPC breadcrumb/metadata relay, `minidump-unwind::NoSymbolication` local extraction, RAII `.dmp` deletion, and startup `pending-dumps/` sweep. | `src/diagnostics/native.rs`, `src/main.rs` | Integration test spawns separate sidecar & victim subprocesses, records breadcrumbs, triggers native crash, asserts `Format: 2` report written with `tabula+0x...` frames + breadcrumbs and zero `.dmp` files remain. |
| **Phase 3 — Separate Symbols CI & `make symbolicate`** | Add `[profile.release] debug = "line-tables-only"`, per-OS split/strip + UUID/Build-ID parity & stripped-artifact verification gate + symbol release upload in `.github/workflows/package.yml`, `scripts/symbolicate.py`, and `make symbolicate` target. | `Cargo.toml`, `.github/workflows/package.yml`, `scripts/symbolicate.py`, `Makefile`, `docs/releasing.md` | `python3 -I scripts/symbolicate.py --self-test` passes; workflow syntax valid; release symbol split/strip verified locally if tools present. |
| **Phase 4 — About Crash Preview UI & GitHub Issue Flow** | Add `.github/ISSUE_TEMPLATE/crash_report.yml`; upgrade `src/ui/preferences/about.rs` with inline sanitized report preview, `Report on GitHub…` (URL prefill + clipboard fallback), `Copy report`, `Open log folder`, `Dismiss`; wire breadcrumbs in `src/ui/preferences.rs`, `src/ui/catalog.rs`, and `src/ui/query.rs`; add `en-US.json` keys; update `specs/product-release-prd.md`. | `src/ui/preferences/about.rs`, `src/ui/preferences.rs`, `src/ui/catalog.rs`, `src/ui/query.rs`, `src/ui/tests.rs`, `src/i18n/en-US.json`, `.github/ISSUE_TEMPLATE/crash_report.yml` | `#[gpui_kit::test]` verifies inline preview render, copy action, GitHub URL button, and dismiss flow; `i18n` & `engine::tests` guards pass; `clippy` and tests green. |
