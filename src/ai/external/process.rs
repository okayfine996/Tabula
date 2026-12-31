//! The program of an adapter: where it is, what it may know, and that it ends.
use std::{
    collections::BTreeMap,
    env,
    ffi::{OsStr, OsString},
    io,
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    sync::Arc,
    task::{Context as TaskContext, Poll, ready},
    time::Duration,
};

use agent_client_protocol::Error as ProtocolError;
use anyhow::{Context, Result, anyhow, bail, ensure};
use parking_lot::Mutex;
#[cfg(unix)]
use rustix::{
    io::Errno,
    process::{Pid, Signal, kill_process_group},
};
use tempfile::TempDir;
use tokio::{
    fs,
    io::{AsyncRead, AsyncReadExt, ReadBuf},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command},
    time::{sleep, timeout},
};

use super::{Adapter, Kind, NoLogin, STOP_WAIT, Selection, managed};
use crate::{
    ai::outbound::contains_credential,
    i18n::{tf, tr},
};

/// The most that a message to the user takes over from an adapter, in characters.
const MAX_COMPLAINT: usize = 300;
/// What is kept of a line about problems, in bytes.
const MAX_ERROR_LINE: usize = 4 * 1024;
/// How long to listen to a program that has crashed.
const CRASH_WAIT: Duration = Duration::from_millis(500);
/// The longest message of an adapter, in bytes.
const MAX_LINE: usize = 4 * 1024 * 1024;

/// What an adapter may inherit, beside the login of its vendor. A variable that runs code, such as
/// `NODE_OPTIONS`, is not here.
const INHERITED: [&str; 29] = [
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "TZ",
    "TMPDIR",
    "TEMP",
    "TMP",
    "XDG_CONFIG_HOME",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "SYSTEMROOT",
    "COMSPEC",
    "PATHEXT",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "NODE_EXTRA_CA_CERTS",
];

impl Adapter {
    /// Finds the adapter where `chosen` says, or in the usual folders. This blocks.
    pub fn find(kind: Kind, chosen: Option<&Path>) -> Option<Self> {
        if chosen.is_none()
            && let Some(own) = managed::find(kind)
        {
            return Some(own);
        }
        let program = match chosen {
            Some(chosen) => chosen.is_file().then(|| chosen.to_owned()),
            None => folders().into_iter().find_map(|folder| {
                let names = if cfg!(windows) {
                    vec![
                        format!("{}.cmd", kind.program()),
                        format!("{}.exe", kind.program()),
                    ]
                } else {
                    vec![kind.program().to_owned()]
                };
                let files = names.into_iter().map(|name| folder.join(name));
                files.into_iter().find(|file| file.is_file())
            }),
        }?;
        Some(Self::new(kind, program))
    }

    /// What the records and the agreements call it.
    pub fn label(&self) -> String {
        self.kind.name().to_owned()
    }

    pub(super) fn command(&self, folder: &Path) -> Command {
        let mut command = self.start(&self.program, folder);
        if let Some(bundle) = &self.bundle {
            command
                .arg(&bundle.script)
                .env(self.kind.vendor_variable(), &bundle.program);
        }
        command
    }

    /// Runs the program of the vendor itself.
    pub(super) fn vendor_command(&self, folder: &Path) -> Command {
        if let Some(bundle) = &self.bundle {
            // On Windows, the adapter would pass it to a shell, which splits a path with a space.
            return self.start(&bundle.program, folder);
        }
        let mut command = self.command(folder);
        command.arg("cli");
        command
    }

    fn start(&self, program: &Path, folder: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(folder)
            .env_clear()
            .envs(inherited(self.kind, env::vars_os()))
            .env("PATH", path(&self.program))
            .envs(self.kind.variables().iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // On Windows, the programs behind it could not be found without it. See `Group`.
            .kill_on_drop(cfg!(not(windows)));
        // What it starts belongs to the same group, so that all of it can be ended.
        #[cfg(unix)]
        command.process_group(0);
        command
    }
}

pub(super) fn inherited(
    kind: Kind,
    all: impl Iterator<Item = (OsString, OsString)>,
) -> BTreeMap<OsString, OsString> {
    let is_known = |name: &OsStr| {
        INHERITED.iter().chain(kind.inherited()).any(|known| {
            if cfg!(windows) {
                name.eq_ignore_ascii_case(known)
            } else {
                name == *known
            }
        })
    };
    all.filter(|(name, _)| is_known(name)).collect()
}

/// The folders with programs. An app that was not started from a terminal often only knows those
/// of the system.
fn folders() -> Vec<PathBuf> {
    let mut folders = env::var_os("PATH")
        .map(|path| env::split_paths(&path).collect::<Vec<_>>())
        .unwrap_or_default();
    folders.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    if let Some(home) = directories::BaseDirs::new() {
        let own = [".local/bin", ".npm-global/bin", ".volta/bin", ".bun/bin"];
        folders.extend(own.map(|folder| home.home_dir().join(folder)));
        folders.push(home.data_dir().join("npm"));
    }
    // A relative folder would depend on where the app was started.
    folders.retain(|folder| folder.is_absolute());
    folders
}

/// The adapter is a script, and what runs it is usually in the same folder.
fn path(program: &Path) -> OsString {
    let own = program.parent().map(Path::to_owned);
    let all = own.into_iter().chain(folders());
    env::join_paths(all).unwrap_or_else(|_| env::var_os("PATH").unwrap_or_default())
}

pub(super) fn cannot_start(adapter: &Adapter) -> String {
    tf!(
        "无法启动 {}",
        "{} cannot be started",
        adapter.program.display()
    )
}

/// A running adapter with its folder, which goes when it ends.
pub(super) struct Running {
    child: Child,
    /// Where the agent works. It is empty.
    pub(super) work: PathBuf,
    /// Where its settings are, if it gets its own.
    pub(super) folder: TempDir,
    complaint: Arc<Mutex<String>>,
    kind: Kind,
    group: Group,
}

impl Running {
    pub(super) async fn start(adapter: &Adapter, preview: Option<&Selection>) -> Result<Self> {
        let folder = private_folder().context(tr("无法创建临时目录"))?;
        let [work, scratch] = ["work", "tmp"].map(|name| folder.path().join(name));
        for folder in [&work, &scratch] {
            fs::create_dir(folder)
                .await
                .context(tr("无法创建临时目录"))?;
        }
        let mut command = adapter.command(&work);
        // What the agent leaves there goes with the session.
        command.envs(["TMPDIR", "TEMP", "TMP"].map(|name| (name, &scratch)));
        command.envs(
            adapter
                .kind
                .prepare(adapter, folder.path(), preview)
                .await?,
        );
        let mut child = command.spawn().with_context(|| cannot_start(adapter))?;
        let group = Group::of(&child);
        let complaint = Arc::new(Mutex::new(String::new()));
        if let Some(errors) = child.stderr.take() {
            tokio::spawn(listen(errors, complaint.clone()));
        }
        Ok(Self {
            child,
            work,
            folder,
            complaint,
            kind: adapter.kind,
            group,
        })
    }

    pub(super) fn pipes(&mut self) -> Result<(ChildStdin, Lines<ChildStdout>)> {
        match (self.child.stdin.take(), self.child.stdout.take()) {
            (Some(input), Some(output)) => Ok((input, Lines::new(output))),
            _ => bail!("the adapter has no input or output"),
        }
    }

    /// Lets the adapter end by itself, so that it also ends what it has started.
    pub(super) async fn end(mut self) {
        let _ = timeout(STOP_WAIT, self.child.wait()).await;
        // The program behind it can still be there, also when the adapter has crashed.
        self.group.end().await;
        let _ = self.child.wait().await;
    }

    /// Ends when the adapter has ended without being asked. Something that it has started can keep
    /// its output open, so the connection does not always show it.
    pub(super) async fn crash(&mut self) -> anyhow::Error {
        let _ = self.child.wait().await;
        // What it has said before is still on its way.
        sleep(CRASH_WAIT).await;
        self.explain(&ProtocolError::new(0, String::new()))
    }

    /// Says what went wrong. Everything in it comes from outside.
    pub(super) fn explain(&self, error: &ProtocolError) -> anyhow::Error {
        // -32000 is the code of the protocol for a missing login.
        if i32::from(error.code) == -32000 {
            return anyhow!(NoLogin(self.kind.no_login()));
        }
        let message = clean(&error.message);
        let complaint = self.complaint.lock().clone();
        let detail = if !message.is_empty() && !message.contains("transport closed") {
            message
        } else if complaint.is_empty() {
            tr("程序意外退出").to_owned()
        } else {
            complaint
        };
        anyhow!(tf!(
            "外部 Agent 出错：{detail}",
            "The external agent failed: {detail}"
        ))
    }
}

/// A program and everything that it has started. Dropping it ends all of them.
struct Group(Option<u32>);

impl Group {
    fn of(child: &Child) -> Self {
        Self(child.id())
    }

    /// Ends the programs, and waits for it where that takes another program.
    async fn end(&mut self) {
        #[cfg(windows)]
        if let Some(mut kill) = self.take_down() {
            let _ = timeout(STOP_WAIT, kill.wait()).await;
        }
        #[cfg(unix)]
        self.take_down();
    }

    #[cfg(unix)]
    fn take_down(&mut self) {
        let id = self.0.take().and_then(|id| i32::try_from(id).ok());
        if let Some(group) = id.and_then(Pid::from_raw)
            && let Err(error) = kill_process_group(group, Signal::KILL)
            // Nothing of it is left.
            && error != Errno::SRCH
        {
            tracing::warn!(%error, "the external agent was not ended");
        }
    }

    #[cfg(windows)]
    fn take_down(&mut self) -> Option<Child> {
        let id = self.0.take()?;
        let killed = Command::new(r"C:\Windows\System32\taskkill.exe")
            .args(["/T", "/F", "/PID", &id.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        killed
            .inspect_err(|error| tracing::warn!(%error, "the external agent was not ended"))
            .ok()
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.take_down();
    }
}

impl Drop for Running {
    /// Before the folder goes, because a program that still runs would create it again.
    fn drop(&mut self) {
        self.group.take_down();
    }
}

/// A temporary folder that other users of the computer cannot read.
#[cfg(unix)]
pub(super) fn private_folder() -> io::Result<TempDir> {
    tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir()
}

/// A temporary folder. On Windows it is in the profile of the user, which others cannot read.
#[cfg(windows)]
pub(super) fn private_folder() -> io::Result<TempDir> {
    tempfile::tempdir()
}

/// Runs a short command to its end and returns what it wrote, up to `limit` bytes.
///
/// # Errors
/// Returns an error if it fails, takes too long or writes more.
pub(super) async fn output(mut command: Command, wait: Duration, limit: u64) -> Result<String> {
    let mut child = command.stdin(Stdio::null()).stderr(Stdio::null()).spawn()?;
    let _group = Group::of(&child);
    let output = child.stdout.take().context("no output")?;
    let mut text = Vec::new();
    let work = async {
        output.take(limit + 1).read_to_end(&mut text).await?;
        ensure!(u64::try_from(text.len())? <= limit, "too much output");
        ensure!(child.wait().await?.success(), "the command failed");
        Ok(())
    };
    timeout(wait, work).await??;
    Ok(String::from_utf8(text)?)
}

/// Makes text of an adapter fit to be shown: short, in one line and without a credential.
pub(super) fn clean(text: &str) -> String {
    if contains_credential(text) {
        return tr("（内容可能含有凭据，已隐藏）").to_owned();
    }
    let is_hidden = |c: &char| {
        // These change the direction of the text around them.
        matches!(c, '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    let seen = text.chars().filter(|c| !is_hidden(c));
    let line = seen.map(|c| if c.is_control() { ' ' } else { c });
    let line = line.take(MAX_COMPLAINT).collect::<String>();
    line.trim().to_owned()
}

/// Keeps the last line that the adapter writes about its own problems. It reads to the end in any
/// case, because the adapter could not go on if nobody did.
async fn listen(mut errors: ChildStderr, complaint: Arc<Mutex<String>>) {
    let (mut chunk, mut line) = (vec![0; 8 * 1024], Vec::new());
    while let Ok(length @ 1..) = errors.read(&mut chunk).await {
        for byte in chunk.iter().take(length) {
            if *byte != b'\n' {
                if line.len() < MAX_ERROR_LINE {
                    line.push(*byte);
                }
                continue;
            }
            let text = clean(&String::from_utf8_lossy(&line));
            line.clear();
            if !text.is_empty() {
                *complaint.lock() = text;
            }
        }
    }
}

/// Reads lines and fails at one that is too long, so that it does not fill the memory.
pub(super) struct Lines<R> {
    inner: R,
    length: usize,
}

impl<R> Lines<R> {
    fn new(inner: R) -> Self {
        Self { inner, length: 0 }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for Lines<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buffer.filled().len();
        ready!(Pin::new(&mut self.inner).poll_read(cx, buffer))?;
        let new = buffer.filled().get(before..).unwrap_or_default();
        self.length = match new.iter().rposition(|byte| *byte == b'\n') {
            Some(end) => new.len() - end - 1,
            None => self.length.saturating_add(new.len()),
        };
        if self.length > MAX_LINE {
            return Poll::Ready(Err(io::ErrorKind::FileTooLarge.into()));
        }
        Poll::Ready(Ok(()))
    }
}
