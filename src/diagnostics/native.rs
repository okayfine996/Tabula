//! Zed-style out-of-process crash handler (`crash-handler` + `minidumper`).
//!
//! Architecture:
//! 1. On startup, the parent spawns `<self> --crash-handler <socket_path> <logs_dir>` as a tiny
//!    sidecar before initializing Tokio or GPUI. On `windows-arm64`, where upstream
//!    `minidump-writer` does not yet support the target, this module compiles to clean no-op stubs
//!    and panics use the in-process `backtrace` fallback.
//! 2. In the sidecar, [`maybe_run_crash_handler`] runs `minidumper::Server` directly and returns
//!    before logging, runtime setup, or macOS Dock icon registration.
//! 3. When a native crash or unrecovered Rust panic occurs, the parent sends a dump request over
//!    IPC (`crash-handler` suspends sibling threads on macOS automatically). The sidecar writes a
//!    transient `.dmp` under `<logs_dir>/pending-dumps/`, wraps it immediately in [`DeleteOnDrop`],
//!    extracts ONLY the crashing thread's ASLR-independent `module_basename+0xoffset` frames and
//!    module IDs with `minidump` + `minidump-unwind`, writes a `Format: 2` report, and deletes the
//!    `.dmp`.
//!
//! This is the only module in Tabula permitted to use `#[allow(unsafe_code)]`; every `unsafe`
//! block documents its exact safety invariant.

#[cfg(not(all(target_os = "windows", target_arch = "aarch64")))]
mod imp {
    use std::{
        collections::HashSet,
        env, fs,
        io::{self, Write as _},
        path::{Path, PathBuf},
        sync::{
            Arc, OnceLock,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        thread,
        time::{Duration, Instant},
    };

    use async_trait::async_trait;
    use chrono::Utc;
    use crash_handler::{CrashContext, CrashEventResult, CrashHandler};
    use minidump::{
        Minidump, MinidumpBreakpadInfo, MinidumpException, MinidumpMemory64List,
        MinidumpMemoryList, MinidumpMiscInfo, MinidumpModuleList, MinidumpSystemInfo,
        MinidumpThreadList, MinidumpThreadNames, Module as _, UnifiedMemoryList,
    };
    use minidump_unwind::{
        CallStack, FileError, FileKind, FillSymbolError, FrameSymbolizer, FrameWalker,
        SymbolProvider, SystemInfo, walk_stack,
    };
    use minidumper::{Client, LoopAction, MinidumpBinary, Server, ServerHandler, SocketName};
    use parking_lot::Mutex;
    use serde::{Deserialize, Serialize};
    use tracing::warn;

    #[cfg(target_os = "linux")]
    use crate::diagnostics::report::sanitize_abort_message;
    use crate::{
        diagnostics::{
            breadcrumbs::MAX_BREADCRUMBS,
            current_locale_tag, current_mode,
            report::{
                CrashKind, CrashReport, FrameEntry, MAX_DMP_BYTES, MAX_FRAMES, MAX_MODULES,
                ModuleEntry, basename_only, is_tabula_module, normalize_location,
                sanitize_single_line, write_report,
            },
            target_triple, version,
        },
        local_file::ensure_folder,
    };

    const CRASH_HANDLER_FLAG: &str = "--crash-handler";
    const PENDING_DIR: &str = "pending-dumps";
    const SOCKET_PREFIX: &str = "crash-handler-";
    const SOCKET_SUFFIX: &str = ".sock";
    const USER_MSG_BREADCRUMB: u32 = 1;
    const USER_MSG_PANIC: u32 = 2;
    const USER_MSG_META: u32 = 3;
    #[cfg(target_os = "linux")]
    const USER_MSG_ABORT_ADDR: u32 = 4;
    const MAX_IPC_MSG_BYTES: usize = 4096;
    const IPC_QUEUE_CAP: usize = 64;
    const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
    const CONNECT_POLL: Duration = Duration::from_millis(20);
    const INITIAL_CONNECT_WATCHDOG: Duration = Duration::from_secs(10);
    #[cfg(not(target_os = "windows"))]
    const SHUTDOWN_REAP_TIMEOUT: Duration = Duration::from_millis(500);
    #[cfg(not(target_os = "windows"))]
    const SHUTDOWN_REAP_POLL: Duration = Duration::from_millis(20);
    /// Both Unix and Windows `AF_UNIX` `sun_path` buffers cap at 108 bytes (including NUL).
    const MAX_SOCKET_PATH_BYTES: usize = 103;

    static REQUESTED_MINIDUMP: AtomicBool = AtomicBool::new(false);
    static PANIC_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
    static ACTIVE_CLIENT: OnceLock<Mutex<Option<ActiveHandle>>> = OnceLock::new();

    struct ActiveHandle {
        client: Arc<Client>,
        send_lock: Arc<Mutex<()>>,
        handler: Arc<CrashHandler>,
        ipc_tx: mpsc::SyncSender<IpcCmd>,
    }

    enum IpcCmd {
        Breadcrumb(String),
        Meta(Vec<u8>),
        Shutdown,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct PanicMsg {
        thread: String,
        location: String,
        message: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct MetaMsg {
        version: String,
        target: String,
        build: String,
        locale: String,
        mode: String,
    }

    #[cfg(target_os = "linux")]
    #[derive(Debug, Clone, Copy, Serialize, Deserialize)]
    struct AbortAddrMsg {
        pid: i32,
        slot_addr: usize,
    }

    /// Guard that detaches the native crash handler, stops the IPC thread, and reaps the sidecar.
    #[derive(Debug)]
    pub struct CrashHandlerGuard {
        ipc_tx: Option<mpsc::SyncSender<IpcCmd>>,
        ipc_thread: Option<thread::JoinHandle<()>>,
        #[cfg(not(target_os = "windows"))]
        child: Option<std::process::Child>,
        socket_path: PathBuf,
    }

    impl Drop for CrashHandlerGuard {
        #[expect(
            clippy::disallowed_methods,
            reason = "clean shutdown removes the per-PID socket and reaps the sidecar \
                      synchronously"
        )]
        fn drop(&mut self) {
            if let Some(tx) = self.ipc_tx.take() {
                let _ = tx.try_send(IpcCmd::Shutdown);
            }
            if let Some(slot) = ACTIVE_CLIENT.get() {
                *slot.lock() = None;
            }
            if let Some(handle) = self.ipc_thread.take() {
                let _ = handle.join();
            }
            #[cfg(not(target_os = "windows"))]
            if let Some(mut child) = self.child.take() {
                let deadline = Instant::now() + SHUTDOWN_REAP_TIMEOUT;
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) | Err(_) => break,
                        Ok(None) if Instant::now() >= deadline => {
                            let _ = child.kill();
                            let _ = child.wait();
                            break;
                        }
                        Ok(None) => thread::sleep(SHUTDOWN_REAP_POLL),
                    }
                }
            }
            let _ = fs::remove_file(&self.socket_path);
        }
    }

    /// Unconditionally deletes a transient `.dmp` file when leaving scope (normal or error path).
    #[derive(Debug)]
    pub(crate) struct DeleteOnDrop(pub(crate) PathBuf);

    impl Drop for DeleteOnDrop {
        #[expect(
            clippy::disallowed_methods,
            reason = "RAII cleanup must delete raw minidumps synchronously before exit"
        )]
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    /// Minimal `SymbolProvider` that skips symbolication so only frame walking runs.
    struct NoSymbols;

    #[async_trait]
    impl SymbolProvider for NoSymbols {
        async fn fill_symbol(
            &self,
            _module: &(dyn minidump::Module + Sync),
            _frame: &mut (dyn FrameSymbolizer + Send),
        ) -> Result<(), FillSymbolError> {
            Err(FillSymbolError {})
        }

        async fn walk_frame(
            &self,
            _module: &(dyn minidump::Module + Sync),
            _walker: &mut (dyn FrameWalker + Send),
        ) -> Option<()> {
            None
        }

        async fn get_file_path(
            &self,
            _module: &(dyn minidump::Module + Sync),
            _file_kind: FileKind,
        ) -> Result<PathBuf, FileError> {
            Err(FileError::NotFound)
        }
    }

    /// Entry point checked at the very top of `main()` before logging, Tokio, or GPUI setup.
    #[expect(
        clippy::disallowed_methods,
        reason = "sidecar removes its IPC socket before exiting"
    )]
    pub fn maybe_run_crash_handler() -> Option<i32> {
        let mut args = env::args_os();
        let _exe = args.next()?;
        if args.next().as_deref() != Some(std::ffi::OsStr::new(CRASH_HANDLER_FLAG)) {
            return None;
        }
        let Some(socket_os) = args.next() else {
            let _ = writeln!(io::stderr(), "missing crash-handler socket path");
            return Some(1);
        };
        let socket_path = PathBuf::from(socket_os);
        let logs_dir = args.next().map(PathBuf::from).unwrap_or_else(|| {
            socket_path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
        });

        #[cfg(target_os = "linux")]
        // SAFETY: `getppid()` is an infallible POSIX syscall with no preconditions.
        #[allow(unsafe_code)]
        let expected_pid = Some(unsafe { libc::getppid() });
        #[cfg(not(target_os = "linux"))]
        let expected_pid: Option<i32> = None;

        let result = run_server_inner(&socket_path, &logs_dir, expected_pid);
        let _ = fs::remove_file(&socket_path);
        match result {
            Ok(()) => Some(0),
            Err(err) => {
                let _ = writeln!(io::stderr(), "crash-handler failed: {err}");
                Some(1)
            }
        }
    }

    /// Runs the `minidumper` IPC server until the client disconnects, crashes, or never connects.
    #[cfg(test)]
    pub(crate) fn run_server(socket_path: &Path, logs_dir: &Path) -> Result<(), String> {
        run_server_inner(socket_path, logs_dir, None)
    }

    fn run_server_inner(
        socket_path: &Path,
        logs_dir: &Path,
        expected_pid: Option<i32>,
    ) -> Result<(), String> {
        let pending_dir = logs_dir.join(PENDING_DIR);
        ensure_folder(&pending_dir).map_err(|e| e.to_string())?;
        let mut server =
            Server::with_name(SocketName::Path(socket_path)).map_err(|e| e.to_string())?;
        let connected = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));
        let wd_connected = Arc::clone(&connected);
        let wd_shutdown = Arc::clone(&shutdown);
        let _ = thread::Builder::new()
            .name("tabula-crash-watchdog".into())
            .spawn(move || {
                thread::sleep(INITIAL_CONNECT_WATCHDOG);
                if !wd_connected.load(Ordering::Relaxed) {
                    wd_shutdown.store(true, Ordering::Relaxed);
                }
            });
        let handler = Box::new(CrashServerHandler::new(
            logs_dir.to_owned(),
            pending_dir,
            connected,
            expected_pid,
        ));
        server
            .run(handler, &shutdown, None)
            .map_err(|e| e.to_string())
    }

    fn current_meta_msg() -> MetaMsg {
        MetaMsg {
            version: version(),
            target: target_triple().to_owned(),
            build: if cfg!(debug_assertions) {
                "debug".to_owned()
            } else {
                "release".to_owned()
            },
            locale: current_locale_tag().to_owned(),
            mode: current_mode().to_owned(),
        }
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "startup failure cleanup removes the orphaned IPC socket synchronously"
    )]
    fn cleanup_socket(socket_path: &Path) {
        let _ = fs::remove_file(socket_path);
    }

    /// Spawns the out-of-process crash handler sidecar and attaches OS crash/signal handlers.
    pub fn start_crash_handler(logs_dir: &Path) -> Option<CrashHandlerGuard> {
        REQUESTED_MINIDUMP.store(false, Ordering::SeqCst);
        PANIC_IN_PROGRESS.store(false, Ordering::SeqCst);
        if let Err(err) = ensure_folder(logs_dir) {
            warn!(error = %err, "cannot create log directory for crash handler");
            return None;
        }
        let socket_path = choose_socket_path(logs_dir)?;
        let exe = match env::current_exe() {
            Ok(exe) => exe,
            Err(err) => {
                warn!(error = %err, "cannot locate current executable for crash handler");
                return None;
            }
        };

        #[cfg(not(target_os = "windows"))]
        let mut child = match spawn_sidecar(&exe, &socket_path, logs_dir) {
            Ok(child) => child,
            Err(err) => {
                warn!(error = %err, "failed to spawn crash-handler sidecar");
                return None;
            }
        };
        #[cfg(not(target_os = "windows"))]
        let child_pid = Some(child.id());

        #[cfg(target_os = "windows")]
        let child_pid = match spawn_sidecar(&exe, &socket_path, logs_dir) {
            Ok(pid) => pid,
            Err(err) => {
                warn!(error = %err, "failed to spawn crash-handler sidecar");
                return None;
            }
        };

        let Some(client) = connect_with_retry(&socket_path).map(Arc::new) else {
            warn!("timed out connecting to crash-handler sidecar");
            #[cfg(not(target_os = "windows"))]
            {
                let _ = child.kill();
                let _ = child.wait();
            }
            cleanup_socket(&socket_path);
            return None;
        };

        if let Ok(bytes) = serde_json::to_vec(&current_meta_msg()) {
            let _ = client.send_message(USER_MSG_META, bytes);
        }

        let handler_client = Arc::clone(&client);
        // SAFETY: `on_crash` only swaps an atomic flag and calls `request_dump` on the pre-built
        // IPC client (`crash-handler` already suspends sibling threads on macOS), avoiding heap
        // allocation, locks, formatting, and logging in compromised contexts.
        #[allow(unsafe_code)]
        let crash_event = unsafe {
            crash_handler::make_crash_event(move |context: &CrashContext| {
                handle_crash_event(&handler_client, context)
            })
        };
        let handler = match CrashHandler::attach(crash_event) {
            Ok(handler) => Arc::new(handler),
            Err(err) => {
                warn!(error = %err, "failed to attach native crash handler");
                drop(client);
                #[cfg(not(target_os = "windows"))]
                {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                cleanup_socket(&socket_path);
                return None;
            }
        };

        #[cfg(target_os = "linux")]
        {
            if let Some(pid) = child_pid {
                handler.set_ptracer(Some(pid));
            }
            if let Some(slot_addr) = resolve_glibc_abort_msg_slot() {
                let msg = AbortAddrMsg {
                    pid: i32::try_from(std::process::id()).unwrap_or(0),
                    slot_addr,
                };
                if msg.pid > 0
                    && let Ok(bytes) = serde_json::to_vec(&msg)
                {
                    let _ = client.send_message(USER_MSG_ABORT_ADDR, bytes);
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = child_pid;

        let (ipc_tx, ipc_rx) = mpsc::sync_channel::<IpcCmd>(IPC_QUEUE_CAP);
        let send_lock = Arc::new(Mutex::new(()));
        let ipc_client = Arc::clone(&client);
        let ipc_send_lock = Arc::clone(&send_lock);
        let ipc_thread = thread::Builder::new()
            .name("tabula-crash-ipc".into())
            .spawn(move || ipc_worker_loop(&ipc_client, &ipc_send_lock, ipc_rx))
            .ok();

        let slot = ACTIVE_CLIENT.get_or_init(|| Mutex::new(None));
        *slot.lock() = Some(ActiveHandle {
            client,
            send_lock,
            handler,
            ipc_tx: ipc_tx.clone(),
        });

        Some(CrashHandlerGuard {
            ipc_tx: Some(ipc_tx),
            ipc_thread,
            #[cfg(not(target_os = "windows"))]
            child: Some(child),
            socket_path,
        })
    }

    fn choose_socket_path(logs_dir: &Path) -> Option<PathBuf> {
        let name = format!("{SOCKET_PREFIX}{}{SOCKET_SUFFIX}", std::process::id());
        let primary = logs_dir.join(&name);
        if primary.as_os_str().as_encoded_bytes().len() > MAX_SOCKET_PATH_BYTES {
            let fallback = env::temp_dir().join(&name);
            if fallback.as_os_str().as_encoded_bytes().len() <= MAX_SOCKET_PATH_BYTES {
                return Some(fallback);
            }
            warn!("socket path exceeds AF_UNIX sun_path limit; native crash handler disabled");
            return None;
        }
        Some(primary)
    }

    #[cfg(not(target_os = "windows"))]
    #[expect(
        clippy::disallowed_types,
        reason = "spawning the native crash-handler sidecar must work before Tokio starts"
    )]
    fn spawn_sidecar(
        exe: &Path,
        socket_path: &Path,
        logs_dir: &Path,
    ) -> io::Result<std::process::Child> {
        std::process::Command::new(exe)
            .arg(CRASH_HANDLER_FLAG)
            .arg(socket_path)
            .arg(logs_dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
    }

    #[cfg(target_os = "windows")]
    fn spawn_sidecar(exe: &Path, socket_path: &Path, logs_dir: &Path) -> io::Result<Option<u32>> {
        use std::os::windows::ffi::OsStrExt as _;

        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::Threading::{
                CREATE_NO_WINDOW, CreateProcessW, PROCESS_INFORMATION, STARTF_FORCEOFFFEEDBACK,
                STARTUPINFOW,
            },
        };

        fn quote_win_arg(arg: &std::ffi::OsStr) -> String {
            let s = arg.to_string_lossy();
            let mut out = String::with_capacity(s.len() + 2);
            out.push('"');
            let mut backslashes = 0usize;
            for ch in s.chars() {
                match ch {
                    '\\' => {
                        backslashes += 1;
                    }
                    '"' => {
                        for _ in 0..(backslashes * 2 + 1) {
                            out.push('\\');
                        }
                        out.push('"');
                        backslashes = 0;
                    }
                    _ => {
                        for _ in 0..backslashes {
                            out.push('\\');
                        }
                        backslashes = 0;
                        out.push(ch);
                    }
                }
            }
            for _ in 0..(backslashes * 2) {
                out.push('\\');
            }
            out.push('"');
            out
        }

        let app_wide: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
        let cmd_str = format!(
            "{} {CRASH_HANDLER_FLAG} {} {}",
            quote_win_arg(exe.as_os_str()),
            quote_win_arg(socket_path.as_os_str()),
            quote_win_arg(logs_dir.as_os_str()),
        );
        let mut cmd_wide: Vec<u16> = cmd_str.encode_utf16().chain(Some(0)).collect();

        // STARTF_FORCEOFFFEEDBACK matches Zed to suppress the Windows busy hourglass cursor.
        let startup = STARTUPINFOW {
            cb: u32::try_from(std::mem::size_of::<STARTUPINFOW>()).unwrap_or(0),
            dwFlags: STARTF_FORCEOFFFEEDBACK,
            ..Default::default()
        };
        let mut proc_info = PROCESS_INFORMATION::default();

        // SAFETY: `app_wide` and `cmd_wide` are valid NUL-terminated UTF-16 buffers outliving the
        // call, and `startup`/`proc_info` are properly initialized structs of the exact Win32 ABI.
        #[allow(unsafe_code)]
        let ok = unsafe {
            CreateProcessW(
                app_wide.as_ptr(),
                cmd_wide.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                CREATE_NO_WINDOW,
                std::ptr::null(),
                std::ptr::null(),
                &startup,
                &mut proc_info,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let pid = proc_info.dwProcessId;
        // SAFETY: `CreateProcessW` succeeded and returned valid handles we do not retain.
        #[allow(unsafe_code)]
        unsafe {
            CloseHandle(proc_info.hThread);
            CloseHandle(proc_info.hProcess);
        }
        Ok(Some(pid))
    }

    fn connect_with_retry(socket_path: &Path) -> Option<Client> {
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        loop {
            if let Ok(client) = Client::with_name(SocketName::Path(socket_path)) {
                return Some(client);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(CONNECT_POLL);
        }
    }

    /// Dedicated sender thread that serializes stream writes with `notify_panic_and_abort` and
    /// never calls `recv`, avoiding races with `ping`/`request_dump`.
    fn ipc_worker_loop(client: &Client, send_lock: &Mutex<()>, rx: mpsc::Receiver<IpcCmd>) {
        while let Ok(cmd) = rx.recv() {
            match cmd {
                IpcCmd::Breadcrumb(line) => {
                    let _guard = send_lock.lock();
                    if client
                        .send_message(USER_MSG_BREADCRUMB, line.as_bytes())
                        .is_err()
                    {
                        break;
                    }
                }
                IpcCmd::Meta(bytes) => {
                    let _guard = send_lock.lock();
                    if client.send_message(USER_MSG_META, bytes).is_err() {
                        break;
                    }
                }
                IpcCmd::Shutdown => break,
            }
        }
    }

    /// Relays a formatted breadcrumb line without blocking the UI or database threads.
    pub fn send_breadcrumb(line: &str) {
        let Some(slot) = ACTIVE_CLIENT.get() else {
            return;
        };
        let Some(guard) = slot.try_lock() else {
            return;
        };
        if let Some(active) = guard.as_ref() {
            let _ = active.ipc_tx.try_send(IpcCmd::Breadcrumb(line.to_owned()));
        }
    }

    /// Refreshes sidecar report metadata (for example after user locale settings are loaded).
    pub fn refresh_metadata() {
        let Some(slot) = ACTIVE_CLIENT.get() else {
            return;
        };
        let Some(guard) = slot.try_lock() else {
            return;
        };
        if let Some(active) = guard.as_ref()
            && let Ok(bytes) = serde_json::to_vec(&current_meta_msg())
        {
            let _ = active.ipc_tx.try_send(IpcCmd::Meta(bytes));
        }
    }

    /// Routes an unrecovered Rust panic through the sidecar minidump pipeline, matching Zed.
    ///
    /// Returns `false` if no sidecar is connected or reachable (caller falls back to in-process
    /// backtrace reporting).
    pub fn notify_panic_and_abort(thread_name: &str, location: &str, message: &str) -> bool {
        let Some(slot) = ACTIVE_CLIENT.get() else {
            return false;
        };
        let Some(guard) = slot.try_lock() else {
            return false;
        };
        let Some(active) = guard.as_ref() else {
            return false;
        };
        let client = Arc::clone(&active.client);
        let send_lock = Arc::clone(&active.send_lock);
        let handler = Arc::clone(&active.handler);
        drop(guard);

        // If another thread is already dumping a fatal panic or native crash, wait briefly for
        // that dump to finish rather than racing on `client.socket.recv()` or overwriting
        // `PanicMsg`, then terminate.
        if PANIC_IN_PROGRESS.swap(true, Ordering::SeqCst)
            || REQUESTED_MINIDUMP.load(Ordering::SeqCst)
        {
            thread::sleep(Duration::from_secs(5));
            std::process::abort();
        }

        let payload = PanicMsg {
            thread: sanitize_single_line(thread_name, 64),
            location: normalize_location(location),
            message: sanitize_single_line(message, 256),
        };
        let sidecar_alive = {
            let _send_guard = send_lock.lock();
            if let Ok(bytes) = serde_json::to_vec(&payload) {
                let _ = client.send_message(USER_MSG_PANIC, bytes);
            }
            // Acts as both a sidecar liveness check before `abort()` and a macOS barrier ensuring
            // `USER_MSG_PANIC` on the Unix stream is processed before the Mach dump request.
            client.ping().is_ok()
        };
        if !sidecar_alive {
            PANIC_IN_PROGRESS.store(false, Ordering::SeqCst);
            return false;
        }

        #[cfg(target_os = "windows")]
        {
            let _ = handler.simulate_exception(Some(234));
        }
        #[cfg(target_os = "macos")]
        {
            let _ = handler.simulate_exception(None);
        }
        #[cfg(target_os = "linux")]
        {
            let _ = handler.simulate_signal(crash_handler::Signal::Abort as u32);
        }
        std::process::abort();
    }

    fn handle_crash_event(client: &Client, context: &CrashContext) -> CrashEventResult {
        if REQUESTED_MINIDUMP.swap(true, Ordering::SeqCst) {
            return CrashEventResult::Handled(false);
        }
        // On macOS, `crash-handler` already suspends sibling threads via `ScopedSuspend` and
        // `request_dump` uses a dedicated Mach port. On Linux/Windows, `request_dump` travels over
        // the same FIFO socket as earlier messages. Returning `Handled(true)` on success matches
        // Zed: Linux restores `SIG_DFL` and Windows suppresses duplicate WER crash dialogs.
        CrashEventResult::Handled(client.request_dump(context).is_ok())
    }

    #[cfg(target_os = "linux")]
    fn resolve_glibc_abort_msg_slot() -> Option<usize> {
        // SAFETY: `dlvsym` with static NUL-terminated names is a standard glibc lookup; we only
        // record the symbol address integer and never dereference it in-process.
        #[allow(unsafe_code)]
        let ptr = unsafe {
            libc::dlvsym(
                libc::RTLD_DEFAULT,
                c"__abort_msg".as_ptr(),
                c"GLIBC_PRIVATE".as_ptr(),
            )
        };
        if ptr.is_null() {
            None
        } else {
            Some(ptr.addr())
        }
    }

    /// Reads glibc's `__abort_msg` from `pid` while the crashed process is parked waiting for ack.
    ///
    /// # Safety
    /// Caller ensures `slot_addr` refers to a valid `__abort_msg` pointer slot in `pid`.
    #[cfg(target_os = "linux")]
    #[allow(unsafe_code)]
    pub(crate) unsafe fn read_abort_message_from_pid(pid: i32, slot_addr: usize) -> Option<String> {
        if pid <= 0 || slot_addr == 0 {
            return None;
        }
        let mut msg_ptr: usize = 0;
        if !read_remote_bytes(
            pid,
            slot_addr,
            std::slice::from_mut(&mut msg_ptr).as_mut_ptr().cast::<u8>(),
            std::mem::size_of::<usize>(),
        ) {
            return None;
        }
        if msg_ptr == 0 {
            return None;
        }
        // glibc stores `struct abort_msg_s { unsigned int size; char msg[0]; }`.
        let mut size_val: u32 = 0;
        if !read_remote_bytes(
            pid,
            msg_ptr,
            std::ptr::addr_of_mut!(size_val).cast::<u8>(),
            std::mem::size_of::<u32>(),
        ) {
            return None;
        }
        let size = usize::try_from(size_val).ok()?;
        if size == 0 || !size.is_multiple_of(4096) {
            return None;
        }
        let max_payload = (4096usize - std::mem::size_of::<u32>())
            .min(crate::diagnostics::report::MAX_ABORT_MSG_BYTES);
        let read_len = size
            .saturating_sub(std::mem::size_of::<u32>())
            .min(max_payload);
        let mut buf = vec![0u8; read_len];
        let payload_addr = msg_ptr.checked_add(std::mem::size_of::<u32>())?;
        if !read_remote_bytes(pid, payload_addr, buf.as_mut_ptr(), buf.len()) {
            return None;
        }
        sanitize_abort_message(&buf)
    }

    #[cfg(target_os = "linux")]
    #[allow(unsafe_code)]
    fn read_remote_bytes(pid: i32, remote_addr: usize, local_dst: *mut u8, len: usize) -> bool {
        if len == 0 {
            return false;
        }
        let local = libc::iovec {
            iov_base: local_dst.cast::<libc::c_void>(),
            iov_len: len,
        };
        let remote = libc::iovec {
            iov_base: std::ptr::without_provenance_mut(remote_addr),
            iov_len: len,
        };
        // SAFETY: `local` points to an initialized writable buffer of `len` bytes, and kernel
        // `process_vm_readv` validates the remote mapping without crashing our sidecar.
        let read = unsafe { libc::process_vm_readv(pid, &local, 1, &remote, 1, 0) };
        read == isize::try_from(len).unwrap_or(-1)
    }

    /// Removes any orphaned transient `.dmp` files left behind under `<logs>/pending-dumps/`.
    #[expect(
        clippy::disallowed_methods,
        reason = "startup sweep removes leftover transient minidumps synchronously"
    )]
    pub fn sweep_pending_dumps(logs_dir: &Path) {
        let pending = logs_dir.join(PENDING_DIR);
        let Ok(entries) = fs::read_dir(&pending) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                let _ = fs::remove_file(path);
            }
        }
    }

    struct ServerState {
        meta: Option<MetaMsg>,
        panic: Option<PanicMsg>,
        breadcrumbs: Vec<String>,
        pending_dump_path: Option<PathBuf>,
        #[cfg(target_os = "linux")]
        abort_addr: Option<AbortAddrMsg>,
        started: Instant,
    }

    struct CrashServerHandler {
        logs_dir: PathBuf,
        pending_dir: PathBuf,
        connected: Arc<AtomicBool>,
        #[cfg(target_os = "linux")]
        expected_pid: Option<i32>,
        state: Mutex<ServerState>,
    }

    impl CrashServerHandler {
        fn new(
            logs_dir: PathBuf,
            pending_dir: PathBuf,
            connected: Arc<AtomicBool>,
            expected_pid: Option<i32>,
        ) -> Self {
            #[cfg(not(target_os = "linux"))]
            let _ = expected_pid;
            Self {
                logs_dir,
                pending_dir,
                connected,
                #[cfg(target_os = "linux")]
                expected_pid,
                state: Mutex::new(ServerState {
                    meta: None,
                    panic: None,
                    breadcrumbs: Vec::with_capacity(MAX_BREADCRUMBS),
                    pending_dump_path: None,
                    #[cfg(target_os = "linux")]
                    abort_addr: None,
                    started: Instant::now(),
                }),
            }
        }

        fn snapshot(&self) -> (Option<MetaMsg>, Option<PanicMsg>, Vec<String>, u64) {
            let guard = self.state.lock();
            (
                guard.meta.clone(),
                guard.panic.clone(),
                guard.breadcrumbs.clone(),
                guard.started.elapsed().as_secs(),
            )
        }
    }

    impl ServerHandler for CrashServerHandler {
        #[expect(
            clippy::disallowed_types,
            reason = "minidumper::ServerHandler trait requires std::fs::File"
        )]
        fn create_minidump_file(&self) -> Result<(fs::File, PathBuf), io::Error> {
            let name = format!("dump-{}.dmp", Utc::now().format("%Y%m%d-%H%M%S%3f"));
            let path = self.pending_dir.join(name);
            let file = fs::File::options()
                .create(true)
                .truncate(true)
                .read(true)
                .write(true)
                .open(&path)?;
            self.state.lock().pending_dump_path = Some(path.clone());
            Ok((file, path))
        }

        fn on_client_connected(&self, _num_clients: usize) -> LoopAction {
            self.connected.store(true, Ordering::Relaxed);
            LoopAction::Continue
        }

        fn on_minidump_created(
            &self,
            result: Result<MinidumpBinary, minidumper::Error>,
        ) -> LoopAction {
            // Guard the pending path up front so partial `.dmp` files are deleted even on `Err`.
            let _pending_cleanup = self.state.lock().pending_dump_path.take().map(DeleteOnDrop);

            #[cfg(target_os = "linux")]
            let abort_addr = self.state.lock().abort_addr;
            #[cfg(target_os = "linux")]
            let abort_message = abort_addr
                .filter(|info| self.expected_pid.is_none_or(|pid| pid == info.pid))
                .and_then(|info| {
                    // SAFETY: `info.pid` matches the spawning parent process (when configured) and
                    // `info.slot_addr` came from its `dlvsym("__abort_msg")` while parked for ack.
                    #[allow(unsafe_code)]
                    unsafe {
                        read_abort_message_from_pid(info.pid, info.slot_addr)
                    }
                });
            #[cfg(not(target_os = "linux"))]
            let abort_message: Option<String> = None;

            let (meta, panic_info, breadcrumbs, uptime_secs) = self.snapshot();

            let report = match result {
                Ok(binary) => {
                    let MinidumpBinary {
                        file,
                        path,
                        contents,
                    } = binary;
                    // Close the handle before reading/unlinking so Windows never hits file locks.
                    drop(file);
                    let _cleanup = DeleteOnDrop(path.clone());
                    let bytes = read_dump_bytes(contents, &path);
                    match bytes {
                        Ok(data) => build_report_from_dump(
                            &data,
                            meta.as_ref(),
                            panic_info.as_ref(),
                            abort_message,
                            breadcrumbs,
                            uptime_secs,
                        ),
                        Err(err) => build_degraded_report(
                            meta.as_ref(),
                            panic_info.as_ref(),
                            abort_message,
                            breadcrumbs,
                            uptime_secs,
                            &err,
                        ),
                    }
                }
                Err(err) => build_degraded_report(
                    meta.as_ref(),
                    panic_info.as_ref(),
                    abort_message,
                    breadcrumbs,
                    uptime_secs,
                    &format!("minidump capture failed: {err}"),
                ),
            };
            let _ = write_report(&self.logs_dir, &report);
            LoopAction::Exit
        }

        fn on_message(&self, kind: u32, buffer: Vec<u8>) {
            if buffer.len() > MAX_IPC_MSG_BYTES {
                return;
            }
            let mut state = self.state.lock();
            match kind {
                USER_MSG_BREADCRUMB => {
                    if let Ok(text) = std::str::from_utf8(&buffer) {
                        let line = sanitize_single_line(text, 96);
                        if !line.is_empty() {
                            if state.breadcrumbs.len() >= MAX_BREADCRUMBS {
                                let _ = state.breadcrumbs.remove(0);
                            }
                            state.breadcrumbs.push(line);
                        }
                    }
                }
                USER_MSG_PANIC => {
                    if let Ok(msg) = serde_json::from_slice::<PanicMsg>(&buffer) {
                        state.panic = Some(msg);
                    }
                }
                USER_MSG_META => {
                    if let Ok(meta) = serde_json::from_slice::<MetaMsg>(&buffer) {
                        state.meta = Some(meta);
                    }
                }
                #[cfg(target_os = "linux")]
                USER_MSG_ABORT_ADDR => {
                    if let Ok(addr) = serde_json::from_slice::<AbortAddrMsg>(&buffer) {
                        state.abort_addr = Some(addr);
                    }
                }
                _ => {}
            }
        }

        fn on_client_disconnected(&self, num_clients: usize) -> LoopAction {
            if num_clients == 0 {
                LoopAction::Exit
            } else {
                LoopAction::Continue
            }
        }
    }

    fn read_dump_bytes(contents: Option<Vec<u8>>, path: &Path) -> Result<Vec<u8>, String> {
        let max_len = usize::try_from(MAX_DMP_BYTES).unwrap_or(32 * 1024 * 1024);
        if let Some(buf) = contents {
            if buf.len() > max_len {
                return Err("minidump exceeded 32 MiB safety limit".to_owned());
            }
            return Ok(buf);
        }
        crate::local_file::read_limited(path, MAX_DMP_BYTES).map_err(|e| e.to_string())
    }

    /// Parses a minidump into a privacy-safe `Format: 2` report without retaining raw memory.
    #[cfg(test)]
    pub(crate) fn parse_dump_for_test(bytes: &[u8]) -> CrashReport {
        build_report_from_dump(bytes, None, None, None, Vec::new(), 5)
    }

    fn build_report_from_dump(
        bytes: &[u8],
        meta: Option<&MetaMsg>,
        panic_info: Option<&PanicMsg>,
        abort_message: Option<String>,
        breadcrumbs: Vec<String>,
        uptime_secs: u64,
    ) -> CrashReport {
        let dump = match Minidump::read(bytes) {
            Ok(dump) => dump,
            Err(err) => {
                return build_degraded_report(
                    meta,
                    panic_info,
                    abort_message,
                    breadcrumbs,
                    uptime_secs,
                    &format!("minidump parse failed: {}", err.name()),
                );
            }
        };

        let sys_stream = dump.get_stream::<MinidumpSystemInfo>().ok();
        let os = sys_stream
            .as_ref()
            .map_or(minidump::system_info::Os::Unknown(0), |s| s.os);
        let cpu = sys_stream
            .as_ref()
            .map_or(minidump::system_info::Cpu::Unknown(0), |s| s.cpu);
        let (os_version, os_build) = sys_stream.as_ref().map_or((None, None), |s| {
            let (ver, build) = s.os_parts();
            (Some(ver), build)
        });
        let system_info = SystemInfo {
            os,
            os_version,
            os_build,
            cpu,
            cpu_info: sys_stream
                .as_ref()
                .and_then(|s| s.cpu_info().map(std::borrow::Cow::into_owned)),
            cpu_microcode_version: None,
            cpu_count: sys_stream
                .as_ref()
                .map_or(0, |s| usize::from(s.raw.number_of_processors)),
        };

        let exception = dump.get_stream::<MinidumpException>().ok();
        let breakpad_info = dump.get_stream::<MinidumpBreakpadInfo>().ok();
        let misc = dump.get_stream::<MinidumpMiscInfo>().ok();
        let modules_stream = dump.get_stream::<MinidumpModuleList>().ok();
        let threads_stream = dump.get_stream::<MinidumpThreadList>().ok();
        let thread_names = dump.get_stream::<MinidumpThreadNames>().ok();
        let memory_list = dump
            .get_stream::<MinidumpMemoryList>()
            .ok()
            .map(UnifiedMemoryList::Memory)
            .or_else(|| {
                dump.get_stream::<MinidumpMemory64List>()
                    .ok()
                    .map(UnifiedMemoryList::Memory64)
            });

        // On macOS, `simulate_exception(None)` (used for Rust panics) omits `MinidumpException`
        // and records the crashing thread in `MinidumpBreakpadInfo::requesting_thread_id`.
        let crashing_tid = exception
            .as_ref()
            .map(MinidumpException::get_crashing_thread_id)
            .or_else(|| {
                breakpad_info
                    .as_ref()
                    .and_then(|bp| bp.requesting_thread_id)
                    .filter(|&tid| tid != 0)
            });
        let native_reason = exception.as_ref().map_or_else(
            || "unknown".to_owned(),
            |e| e.get_crash_reason(os, cpu).to_string(),
        );

        let (kind, thread_name, reason, location) = if let Some(p) = panic_info {
            (
                CrashKind::Panic,
                p.thread.clone(),
                p.message.clone(),
                normalize_location(&p.location),
            )
        } else {
            let name = crashing_tid
                .and_then(|tid| thread_names.as_ref()?.get_name(tid))
                .map_or_else(|| "unknown".to_owned(), std::borrow::Cow::into_owned);
            (CrashKind::Native, name, native_reason, "unknown".to_owned())
        };

        let (modules, frames) = unwind_crashing_thread(
            sys_stream.as_ref(),
            &system_info,
            exception.as_ref(),
            misc.as_ref(),
            threads_stream.as_ref(),
            modules_stream.as_ref(),
            memory_list.as_ref(),
            crashing_tid,
        );

        CrashReport {
            kind,
            version: meta.map_or_else(version, |m| m.version.clone()),
            target: meta.map_or_else(|| target_triple().to_owned(), |m| m.target.clone()),
            build: meta.map_or_else(
                || {
                    if cfg!(debug_assertions) {
                        "debug".to_owned()
                    } else {
                        "release".to_owned()
                    }
                },
                |m| m.build.clone(),
            ),
            locale: meta.map_or_else(|| current_locale_tag().to_owned(), |m| m.locale.clone()),
            mode: meta.map_or_else(|| current_mode().to_owned(), |m| m.mode.clone()),
            time: Utc::now().to_rfc3339(),
            uptime_secs,
            thread: thread_name,
            reason,
            location,
            abort_message,
            breadcrumbs,
            modules,
            frames,
        }
    }

    #[expect(clippy::too_many_arguments)]
    fn unwind_crashing_thread(
        sys_stream: Option<&MinidumpSystemInfo>,
        system_info: &SystemInfo,
        exception: Option<&MinidumpException<'_>>,
        misc: Option<&MinidumpMiscInfo>,
        threads: Option<&MinidumpThreadList<'_>>,
        modules: Option<&MinidumpModuleList>,
        memory_list: Option<&UnifiedMemoryList<'_>>,
        crashing_tid: Option<u32>,
    ) -> (Vec<ModuleEntry>, Vec<FrameEntry>) {
        let Some(sys) = sys_stream else {
            return (Vec::new(), Vec::new());
        };
        let Some(module_list) = modules else {
            return (Vec::new(), Vec::new());
        };
        let thread = crashing_tid.and_then(|tid| threads?.get_thread(tid));
        let context = exception
            .and_then(|e| e.context(sys, misc))
            .or_else(|| thread.and_then(|t| t.context(sys, misc)));
        let Some(context) = context else {
            return (Vec::new(), Vec::new());
        };
        let stack_memory = thread
            .zip(memory_list)
            .and_then(|(t, mem)| t.stack_memory(mem));

        let mut call_stack = CallStack::with_context(context.into_owned());
        call_stack.thread_id = crashing_tid.unwrap_or(0);

        let rt = tokio::runtime::Builder::new_current_thread().build().ok();
        if let Some(rt) = rt {
            rt.block_on(walk_stack(
                0,
                (),
                &mut call_stack,
                stack_memory,
                module_list,
                system_info,
                &NoSymbols,
            ));
        }

        let mut frames = Vec::with_capacity(call_stack.frames.len().min(MAX_FRAMES));
        let mut referenced = HashSet::new();
        let mut out_modules = Vec::new();

        for frame in call_stack.frames.iter().take(MAX_FRAMES) {
            if let Some(module) = &frame.module {
                let name = basename_only(&module.code_file());
                let offset = frame.instruction.saturating_sub(module.base_address());
                if referenced.insert(name.clone()) && out_modules.len() < MAX_MODULES {
                    out_modules.push(module_entry(&name, module));
                }
                frames.push(FrameEntry {
                    module: name,
                    offset,
                    trust: frame.trust.as_str().to_owned(),
                    symbol: None,
                });
            } else {
                frames.push(FrameEntry {
                    module: "unknown".to_owned(),
                    offset: frame.instruction,
                    trust: frame.trust.as_str().to_owned(),
                    symbol: None,
                });
            }
        }

        // Ensure `tabula` module metadata is listed even if all top frames were in external code.
        if !out_modules.iter().any(|m| is_tabula_module(&m.name))
            && let Some(main_mod) = module_list
                .iter()
                .find(|m| is_tabula_module(&basename_only(&m.code_file())))
        {
            if out_modules.len() >= MAX_MODULES {
                let _ = out_modules.pop();
            }
            let name = basename_only(&main_mod.code_file());
            out_modules.insert(0, module_entry(&name, main_mod));
        }

        (out_modules, frames)
    }

    fn module_entry(name: &str, module: &minidump::MinidumpModule) -> ModuleEntry {
        let debug_id = module
            .debug_identifier()
            .map_or_else(|| "none".to_owned(), |id| id.to_string());
        let code_id = module
            .code_identifier()
            .map_or_else(|| "none".to_owned(), |id| id.to_string());
        ModuleEntry {
            name: name.to_owned(),
            debug_id,
            code_id,
        }
    }

    fn build_degraded_report(
        meta: Option<&MetaMsg>,
        panic_info: Option<&PanicMsg>,
        abort_message: Option<String>,
        breadcrumbs: Vec<String>,
        uptime_secs: u64,
        fallback_reason: &str,
    ) -> CrashReport {
        let (kind, thread, reason, location) = if let Some(p) = panic_info {
            (
                CrashKind::Panic,
                p.thread.clone(),
                p.message.clone(),
                normalize_location(&p.location),
            )
        } else {
            (
                CrashKind::Native,
                "unknown".to_owned(),
                fallback_reason.to_owned(),
                "unknown".to_owned(),
            )
        };
        CrashReport {
            kind,
            version: meta.map_or_else(version, |m| m.version.clone()),
            target: meta.map_or_else(|| target_triple().to_owned(), |m| m.target.clone()),
            build: meta.map_or_else(
                || {
                    if cfg!(debug_assertions) {
                        "debug".to_owned()
                    } else {
                        "release".to_owned()
                    }
                },
                |m| m.build.clone(),
            ),
            locale: meta.map_or_else(|| current_locale_tag().to_owned(), |m| m.locale.clone()),
            mode: meta.map_or_else(|| current_mode().to_owned(), |m| m.mode.clone()),
            time: Utc::now().to_rfc3339(),
            uptime_secs,
            thread,
            reason,
            location,
            abort_message,
            breadcrumbs,
            modules: Vec::new(),
            frames: Vec::new(),
        }
    }

    /// Connects to a test crash server, sends a breadcrumb, attaches the handler, and aborts.
    #[cfg(test)]
    pub(crate) fn run_victim_for_test(socket_path: &Path, server_pid: u32) -> ! {
        REQUESTED_MINIDUMP.store(false, Ordering::SeqCst);
        let Some(client) = connect_with_retry(socket_path).map(Arc::new) else {
            std::process::exit(91);
        };
        let meta = MetaMsg {
            version: version(),
            target: target_triple().to_owned(),
            build: "debug".to_owned(),
            locale: "en-US".to_owned(),
            mode: "cli".to_owned(),
        };
        if let Ok(bytes) = serde_json::to_vec(&meta) {
            let _ = client.send_message(USER_MSG_META, bytes);
        }
        let _ = client.send_message(USER_MSG_BREADCRUMB, b"+0000.1s app:start");
        let _ = client.ping();

        let handler_client = Arc::clone(&client);
        // SAFETY: Test victim exits immediately after requesting one minidump over IPC.
        #[allow(unsafe_code)]
        let crash_event = unsafe {
            crash_handler::make_crash_event(move |context: &CrashContext| {
                handle_crash_event(&handler_client, context)
            })
        };
        let Ok(handler) = CrashHandler::attach(crash_event) else {
            std::process::exit(92);
        };
        #[cfg(target_os = "linux")]
        handler.set_ptracer(Some(server_pid));
        #[cfg(not(target_os = "linux"))]
        let _ = server_pid;

        #[cfg(target_os = "windows")]
        {
            let _ = handler.simulate_exception(Some(234));
        }
        #[cfg(target_os = "macos")]
        {
            let _ = handler.simulate_exception(None);
        }
        #[cfg(target_os = "linux")]
        {
            let _ = handler.simulate_signal(crash_handler::Signal::Abort as u32);
        }
        std::process::abort();
    }
}

#[cfg(all(target_os = "windows", target_arch = "aarch64"))]
mod imp {
    use std::path::Path;

    /// No-op guard on `windows-arm64` until upstream `minidump-writer` supports the target.
    #[derive(Debug)]
    pub struct CrashHandlerGuard;

    /// No-op on `windows-arm64`.
    pub fn maybe_run_crash_handler() -> Option<i32> {
        None
    }

    /// No-op on `windows-arm64` (panics use the in-process `backtrace` fallback).
    pub fn start_crash_handler(_logs_dir: &Path) -> Option<CrashHandlerGuard> {
        None
    }

    pub fn send_breadcrumb(_line: &str) {}

    /// No-op on `windows-arm64`.
    pub fn refresh_metadata() {}

    pub fn notify_panic_and_abort(_thread_name: &str, _location: &str, _message: &str) -> bool {
        false
    }

    pub fn sweep_pending_dumps(_logs_dir: &Path) {}
}

/// Resolves the image base address and sanitized basename for `addr` on Unix via `dladdr`.
///
/// Used by the fallback panic walker because `backtrace`'s Unix `libunwind` backend does not
/// populate `module_base_address()`.
#[cfg(unix)]
pub(crate) fn resolve_address_module(addr: usize) -> Option<(usize, String)> {
    if addr == 0 {
        return None;
    }
    let mut info = std::mem::MaybeUninit::<libc::Dl_info>::zeroed();
    // SAFETY: `dladdr` accepts any address without dereferencing it and writes into `info`.
    #[allow(unsafe_code)]
    let ok = unsafe { libc::dladdr(std::ptr::without_provenance(addr), info.as_mut_ptr()) };
    if ok == 0 {
        return None;
    }
    // SAFETY: `dladdr` returned non-zero, so `info` is initialized.
    #[allow(unsafe_code)]
    let info = unsafe { info.assume_init() };
    if info.dli_fbase.is_null() {
        return None;
    }
    let base = info.dli_fbase.addr();
    let name = if info.dli_fname.is_null() {
        "unknown".to_owned()
    } else {
        // SAFETY: `dli_fname` is a non-null NUL-terminated path owned by the dynamic linker.
        #[allow(unsafe_code)]
        let raw = unsafe { std::ffi::CStr::from_ptr(info.dli_fname) };
        crate::diagnostics::report::basename_only(&raw.to_string_lossy())
    };
    Some((base, name))
}

/// Non-Unix fallback: Windows uses `backtrace::Frame::module_base_address()` directly.
#[cfg(not(unix))]
pub(crate) fn resolve_address_module(_addr: usize) -> Option<(usize, String)> {
    None
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) use imp::read_abort_message_from_pid;
#[cfg(all(test, not(all(target_os = "windows", target_arch = "aarch64"))))]
pub(crate) use imp::{DeleteOnDrop, parse_dump_for_test, run_server, run_victim_for_test};
pub use imp::{maybe_run_crash_handler, refresh_metadata, start_crash_handler};
pub(crate) use imp::{notify_panic_and_abort, send_breadcrumb, sweep_pending_dumps};
