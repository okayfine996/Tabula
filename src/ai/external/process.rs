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
};

use agent_client_protocol::Error as ProtocolError;
use anyhow::{Context, Result, anyhow, bail};
use parking_lot::Mutex;
#[cfg(unix)]
use rustix::process::{Pid, Signal, kill_process_group};
use tempfile::TempDir;
use tokio::{
    fs,
    io::{AsyncBufReadExt, AsyncRead, BufReader, ReadBuf},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command},
    time::timeout,
};

use super::{Adapter, Kind, NoLogin, STOP_WAIT};
use crate::{
    ai::outbound::contains_credential,
    i18n::{tf, tr},
};

/// The most that a message to the user takes over from an adapter, in characters.
const MAX_COMPLAINT: usize = 300;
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
        Some(Self { kind, program })
    }

    /// What the records and the agreements call it.
    pub fn label(&self) -> String {
        self.kind.name().to_owned()
    }

    pub(super) fn command(&self, folder: &Path) -> Command {
        let mut command = Command::new(&self.program);
        command
            .args(self.kind.arguments())
            .current_dir(folder)
            .env_clear()
            .envs(inherited(self.kind, env::vars_os()))
            .env("PATH", path(&self.program))
            .envs(self.kind.variables().iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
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
    has_ended: bool,
}

impl Running {
    pub(super) async fn start(adapter: &Adapter) -> Result<Self> {
        let folder = tempfile::tempdir().context(tr("无法创建临时目录"))?;
        let work = folder.path().join("work");
        fs::create_dir(&work)
            .await
            .context(tr("无法创建临时目录"))?;
        let mut command = adapter.command(&work);
        command.envs(adapter.kind.prepare(adapter, folder.path()).await?);
        let mut child = command.spawn().with_context(|| cannot_start(adapter))?;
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
            has_ended: false,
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
        self.has_ended = timeout(STOP_WAIT, self.child.wait()).await.is_ok();
    }

    /// Says what went wrong. Everything in it comes from outside.
    pub(super) fn explain(&mut self, error: &ProtocolError) -> anyhow::Error {
        // -32000 is the code of the protocol for a missing login.
        if i32::from(error.code) == -32000 {
            return anyhow!(NoLogin(self.kind.no_login()));
        }
        let message = clean(&error.message);
        let complaint = self.complaint.lock().clone();
        let has_crashed = matches!(self.child.try_wait(), Ok(Some(_)));
        let detail = if complaint.is_empty() || !(has_crashed || message.is_empty()) {
            message
        } else {
            complaint
        };
        anyhow!(tf!(
            "外部 Agent 出错：{detail}",
            "The external agent failed: {detail}"
        ))
    }
}

impl Drop for Running {
    /// Ends everything that the adapter has started. Without it, the program behind it can go on.
    fn drop(&mut self) {
        if self.has_ended {
            return;
        }
        let Some(id) = self.child.id() else {
            return;
        };
        #[cfg(unix)]
        if let Some(group) = i32::try_from(id).ok().and_then(Pid::from_raw)
            && let Err(error) = kill_process_group(group, Signal::KILL)
        {
            tracing::warn!(%error, "the external agent was not ended");
        }
        #[cfg(windows)]
        if let Err(error) = Command::new(r"C:\Windows\System32\taskkill.exe")
            .args(["/T", "/F", "/PID", &id.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            tracing::warn!(%error, "the external agent was not ended");
        }
    }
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

/// Keeps the last line that the adapter writes about its own problems.
async fn listen(errors: ChildStderr, complaint: Arc<Mutex<String>>) {
    let mut lines = BufReader::new(Lines::new(errors)).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let line = clean(&line);
        if !line.is_empty() {
            *complaint.lock() = line;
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
