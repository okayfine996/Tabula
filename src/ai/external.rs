//! Agents of other vendors that the user has installed, such as the one of Claude.
//!
//! ```text
//!  Tabula ──starts──▶ adapter ──▶ the program of the vendor ──▶ its own AI service
//!    ▲  ◀── text, calls of the tools of Tabula ──┘
//!    └─── results
//! ```
//!
//! They speak the Agent Client Protocol over the standard input and output of the adapter. The
//! protocol cannot forbid the tools that an agent brings along, such as a shell. Each adapter has
//! its own way to turn them off, which holds for the version that was tested with
//! `test_should_leave_the_agent_only_our_tools`. So no other version is accepted.
//!
//! Settings of an administrator cannot be turned off, so [`policy`] looks for them first.
//!
//! The adapter gets no address and no password of a database. It runs in an empty folder and only
//! inherits the variables in [`INHERITED`].
mod policy;

use std::{
    collections::BTreeMap,
    env,
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use agent_client_protocol::{
    Agent, ByteStreams, Client, Error as ProtocolError, on_receive_notification,
    on_receive_request,
    schema::ProtocolVersion,
    v1::{
        ConnectionTo,
        schema::{
            CancelNotification, ContentBlock, ImageContent, InitializeRequest, InitializeResponse,
            McpServer, McpServerAcp, MessageMcpNotification, MessageMcpRequest, MessageMcpResponse,
            NewSessionRequest, PromptRequest, PromptResponse, RequestPermissionOutcome,
            RequestPermissionRequest, RequestPermissionResponse, SessionNotification,
            SessionUpdate, StopReason, TextContent,
        },
    },
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, ChildStderr, Command},
    sync::{mpsc, oneshot},
    time::{Instant, interval_at, sleep_until, timeout},
};
use tokio_util::{
    compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt},
    sync::CancellationToken,
};

use super::{
    Call, Finish, Item, Outbound, Part, PartSource, Say, Tool,
    journal::{self, Usage},
    outbound::contains_credential,
};
use crate::i18n::{tf, tr};

/// The name of our tools for the agent, which calls them `mcp__tabula__…`.
const SERVER: &str = "tabula";
const START_WAIT: Duration = Duration::from_secs(60);
/// How long the agent has to end after the user has stopped it.
const STOP_WAIT: Duration = Duration::from_secs(5);
/// A call that waits for the user has to show signs of life.
const PROGRESS: Duration = Duration::from_secs(15);
/// The longest wait for the user, for the clock of the agent.
const TOOL_WAIT: &str = "900000";
const MAX_ARGUMENTS: usize = 64 * 1024;
const MAX_COMPLAINT: usize = 300;

/// What the adapter may inherit. A variable that runs code, such as `NODE_OPTIONS`, is not here,
/// and neither is a login with a subscription.
const INHERITED: [&str; 34] = [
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
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_MODEL",
    "CLAUDE_CONFIG_DIR",
];

/// The agents that can run a conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Claude,
}

impl Kind {
    pub const ALL: [Self; 1] = [Self::Claude];

    /// What the user reads. It names the vendor and not a product of theirs.
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => tr("Claude（本机 Agent）"),
        }
    }

    /// The package of the adapter, and the only version that was tested.
    pub fn package(self) -> (&'static str, &'static str) {
        match self {
            Self::Claude => ("@agentclientprotocol/claude-agent-acp", "0.119.2"),
        }
    }

    fn program(self) -> &'static str {
        match self {
            Self::Claude => "claude-agent-acp",
        }
    }

    /// The command that installs the tested version.
    pub fn install(self) -> String {
        let (package, version) = self.package();
        format!("npm install -g {package}@{version}")
    }

    fn arguments(self) -> &'static [&'static str] {
        match self {
            // Refuses a conversation that a personal subscription would pay for. The terms do not
            // say that another app may use one.
            Self::Claude => &["--hide-claude-auth"],
        }
    }

    fn variables(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Claude => &[
                ("MCP_TOOL_TIMEOUT", TOOL_WAIT),
                ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
                ("CLAUDE_CODE_MAX_RETRIES", "3"),
            ],
        }
    }

    /// Refuses a computer on which commands of somebody else would run beside the agent.
    async fn check_policy(self) -> Result<()> {
        match self {
            Self::Claude => policy::check_none().await,
        }
    }

    /// The part of the policy that can arrive while the agent starts.
    async fn check_late_policy(self) -> Result<()> {
        match self {
            Self::Claude => policy::check_remote().await,
        }
    }

    /// The settings of a session in which the agent only has our tools. Settings of the user are
    /// not read, because they can hold hooks, permissions and other servers.
    fn session(self, system: &str, tools: &[Tool]) -> Value {
        match self {
            Self::Claude => {
                let allowed = tools
                    .iter()
                    .map(|tool| format!("mcp__{SERVER}__{}", tool.name));
                json!({
                    "systemPrompt": system,
                    "claudeCode": {"options": {
                        "tools": [],
                        "settingSources": [],
                        "strictMcpConfig": true,
                        "skills": [],
                        "persistSession": false,
                        "permissionMode": "default",
                        // Tabula asks the user itself, so the agent does not have to.
                        "allowedTools": allowed.collect::<Vec<_>>(),
                    }},
                })
            }
        }
    }
}

/// An adapter on this computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Adapter {
    pub kind: Kind,
    pub program: PathBuf,
}

/// What the agent does while it works on a question.
#[derive(Debug)]
pub enum News {
    Text(String),
    Asked(Asked),
}

/// A call that waits for its result.
#[derive(Debug)]
pub struct Asked {
    pub call: Call,
    /// The agent does not want the result any more.
    pub withdrawn: CancellationToken,
    pub answer: oneshot::Sender<String>,
}

/// How the work on a question ended.
#[derive(Debug)]
pub struct Ended {
    pub finish: Finish,
    pub usage: Usage,
}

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

    fn command(&self, folder: &Path) -> Command {
        let mut command = Command::new(&self.program);
        command
            .args(self.kind.arguments())
            .current_dir(folder)
            .env_clear()
            .envs(inherited(env::vars_os()))
            .env("PATH", path(&self.program))
            .envs(self.kind.variables().iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    }
}

fn inherited(all: impl Iterator<Item = (OsString, OsString)>) -> BTreeMap<OsString, OsString> {
    let is_known = |name: &OsStr| {
        INHERITED.iter().any(|known| {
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

/// A running adapter with its folder, which goes when it ends.
struct Running {
    child: Child,
    folder: tempfile::TempDir,
    complaint: Arc<Mutex<String>>,
}

impl Running {
    fn start(adapter: &Adapter) -> Result<Self> {
        let folder = tempfile::tempdir().context(tr("无法创建临时目录"))?;
        let mut child = adapter.command(folder.path()).spawn().with_context(|| {
            tf!(
                "无法启动 {}",
                "{} cannot be started",
                adapter.program.display()
            )
        })?;
        let complaint = Arc::new(Mutex::new(String::new()));
        if let Some(errors) = child.stderr.take() {
            tokio::spawn(listen(errors, complaint.clone()));
        }
        Ok(Self {
            child,
            folder,
            complaint,
        })
    }

    /// Lets the adapter end by itself, so that it also ends what it has started.
    async fn end(mut self) {
        if timeout(STOP_WAIT, self.child.wait()).await.is_err() {
            let _ = self.child.kill().await;
        }
    }

    fn explain(&self, error: &ProtocolError) -> anyhow::Error {
        // -32000 is the code of the protocol for a missing login.
        if i32::from(error.code) == -32000 {
            return anyhow!(tr("Claude 没有可用的登录。请在终端中为它设置 API \
                               密钥。Tabula 不能使用 Free、Pro、Max 或 Team 订阅"));
        }
        let complaint = self.complaint.lock().clone();
        let detail = if complaint.is_empty() {
            error.message.clone()
        } else {
            format!("{} · {complaint}", error.message)
        };
        anyhow!(tf!(
            "外部 Agent 出错：{detail}",
            "The external agent failed: {detail}"
        ))
    }
}

/// Keeps the last line that the adapter writes about its own problems.
async fn listen(errors: ChildStderr, complaint: Arc<Mutex<String>>) {
    let mut lines = BufReader::new(errors).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let line = line.trim();
        if !line.is_empty() && !contains_credential(line) {
            let line = line.chars().filter(|c| !c.is_control());
            *complaint.lock() = line.take(MAX_COMPLAINT).collect();
        }
    }
}

/// Whether this is the version that was tested.
fn check_version(kind: Kind, started: &InitializeResponse) -> Result<()> {
    let (package, version) = kind.package();
    let found = started.agent_info.as_ref();
    let found = found.map(|info| (info.name.as_str(), info.version.as_str()));
    ensure!(
        found == Some((package, version)),
        tf!(
            "只支持 {package} {version}，找到的是 {}。请运行：{}",
            "Only {package} {version} is supported, but this is {}. Run: {}",
            found.map_or_else(
                || tr("未知版本").to_owned(),
                |(name, version)| format!("{name} {version}")
            ),
            kind.install()
        )
    );
    let has_tools = &started.agent_capabilities.mcp_capabilities;
    ensure!(has_tools.acp, tr("此版本不能使用 Tabula 的工具"));
    Ok(())
}

/// Starts the adapter and checks its version, without a conversation.
///
/// # Errors
/// Returns an error if it does not start or has another version.
pub async fn check(adapter: &Adapter) -> Result<()> {
    let (events, _received) = mpsc::channel(1);
    let nothing = Job {
        kind: adapter.kind,
        system: String::new(),
        prompt: Vec::new(),
        tools: Vec::new(),
    };
    let stop = CancellationToken::new();
    talk(adapter, nothing, events, &stop, Arc::default())
        .await
        .map(|_| ())
}

/// What the agent has to do.
struct Job {
    kind: Kind,
    system: String,
    /// Without one, only the version is checked.
    prompt: Vec<ContentBlock>,
    tools: Vec<Tool>,
}

/// The calls and their results, for the log.
type Said = Arc<Mutex<Vec<(Call, String)>>>;

/// Lets the agent work on a question. `outbound` has one message with the whole conversation.
///
/// # Errors
/// Returns an error if the agent cannot be used or breaks off.
pub async fn converse(
    adapter: &Adapter,
    outbound: &Outbound,
    events: mpsc::Sender<News>,
    stop: &CancellationToken,
) -> Result<Ended> {
    let record = journal::Entry::begin(adapter.label(), "ACP", outbound);
    let said = Said::default();
    let result = match job(adapter.kind, outbound) {
        Ok(job) => talk(adapter, job, events, stop, said.clone()).await,
        Err(error) => Err(error),
    };
    // The results went to the agent too. Only it knows what it sends to its service.
    if let Some(whole) = with_results(outbound, &said.lock()) {
        record.replace(&whole);
    }
    if let Ok(ended) = &result {
        record.usage(ended.usage);
    }
    record.end(result.as_ref().map(|ended| &ended.finish));
    result
}

fn job(kind: Kind, outbound: &Outbound) -> Result<Job> {
    let [Item::User { text, pictures }] = outbound.items() else {
        bail!("an external agent gets the conversation as one message");
    };
    let pictures = pictures.iter().map(|picture| {
        let data = STANDARD.encode(picture.bytes());
        ContentBlock::Image(ImageContent::new(data, picture.media()))
    });
    let text = ContentBlock::Text(TextContent::new(text.clone()));
    Ok(Job {
        kind,
        system: outbound.system().to_owned(),
        prompt: pictures.chain([text]).collect(),
        tools: outbound.tools().to_vec(),
    })
}

fn with_results(outbound: &Outbound, said: &[(Call, String)]) -> Option<Outbound> {
    let [Item::User { text, .. }] = outbound.items() else {
        return None;
    };
    if said.is_empty() {
        return None;
    }
    let results = said.iter().map(|(call, result)| {
        let part = Part::new(PartSource::Step(call.name.clone()), result.clone());
        (call.id.clone(), part)
    });
    let says = vec![
        Say::User(vec![Part::new(PartSource::History(1), text.clone())]),
        Say::Assistant {
            text: Vec::new(),
            calls: said.iter().map(|(call, _)| call.clone()).collect(),
            original: None,
        },
        Say::Results(results.collect()),
    ];
    Outbound::converse(
        outbound.system().to_owned(),
        outbound.tools().to_vec(),
        says,
    )
    .ok()
}

async fn talk(
    adapter: &Adapter,
    job: Job,
    events: mpsc::Sender<News>,
    stop: &CancellationToken,
    said: Said,
) -> Result<Ended> {
    job.kind.check_policy().await?;
    let mut running = Running::start(adapter)?;
    let (Some(input), Some(output)) = (running.child.stdin.take(), running.child.stdout.take())
    else {
        bail!("the adapter has no input or output");
    };
    let folder = running.folder.path().to_owned();
    let (texts, tools) = (events.clone(), Arc::new(Tools::new(&job, events, said)));
    let connection = Client
        .v1()
        .on_receive_notification(
            async move |note: SessionNotification, _cx| {
                if let SessionUpdate::AgentMessageChunk(chunk) = note.update
                    && let ContentBlock::Text(text) = chunk.content
                {
                    let _ = texts.send(News::Text(text.text)).await;
                }
                Ok(())
            },
            on_receive_notification!(),
        )
        .on_receive_request(
            // Our own tools need no permission here, so this is always about something else.
            async move |_: RequestPermissionRequest, responder, _cx| {
                let refused = RequestPermissionOutcome::Cancelled;
                responder.respond(RequestPermissionResponse::new(refused))
            },
            on_receive_request!(),
        )
        .on_receive_request(
            async move |request: MessageMcpRequest, responder, cx: ConnectionTo<Agent>| {
                let (tools, withdrawn) = (tools.clone(), responder.cancellation());
                let notes = cx.clone();
                // A call can wait for the user, while other messages arrive.
                cx.spawn(async move {
                    let work = tools.answer(request, notes, async { withdrawn.cancelled().await });
                    match work.await {
                        Some(answer) => responder.respond(answer),
                        None => responder.respond_with_error(ProtocolError::request_cancelled()),
                    }
                })
            },
            on_receive_request!(),
        )
        .connect_with(
            ByteStreams::new(input.compat_write(), output.compat()),
            async |cx: ConnectionTo<Agent>| session(cx, &job, &folder, stop).await,
        );
    let result = connection.await;
    let result = match result {
        Ok(result) => result,
        Err(error) => Err(running.explain(&error)),
    };
    running.end().await;
    result
}

/// One session with one question. The outer error is one of the protocol.
async fn session(
    cx: ConnectionTo<Agent>,
    job: &Job,
    folder: &Path,
    stop: &CancellationToken,
) -> Result<Result<Ended>, ProtocolError> {
    let stopped = || Ended {
        finish: Finish::Stopped,
        usage: Usage::default(),
    };
    let late = || anyhow!(tr("外部 Agent 没有及时启动，请重试"));
    let start = async {
        let started = cx
            .send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        if let Err(error) = check_version(job.kind, &started) {
            return Ok(Err(error));
        }
        if job.prompt.is_empty() {
            return Ok(Ok(None));
        }
        let settings = job.kind.session(&job.system, &job.tools);
        let request = NewSessionRequest::new(folder)
            .mcp_servers(vec![McpServer::Acp(McpServerAcp::new(SERVER, SERVER))])
            .meta(settings.as_object().cloned());
        let session = cx.send_request(request).block_task().await?;
        if let Err(error) = job.kind.check_late_policy().await {
            return Ok(Err(error));
        }
        Ok::<_, ProtocolError>(Ok(Some(session.session_id)))
    };
    let id = tokio::select! {
        biased;
        () = stop.cancelled() => return Ok(Ok(stopped())),
        started = timeout(START_WAIT, start) => match started {
            Err(_) => return Ok(Err(late())),
            Ok(started) => match started? {
                Ok(Some(id)) => id,
                Ok(None) => return Ok(Ok(stopped())),
                Err(error) => return Ok(Err(error)),
            },
        },
    };
    let prompt = PromptRequest::new(id.clone(), job.prompt.clone());
    let answer = cx.send_request(prompt).block_task();
    tokio::pin!(answer);
    let end = tokio::select! {
        end = &mut answer => end?,
        () = stop.cancelled() => {
            cx.send_notification(CancelNotification::new(id))?;
            match timeout(STOP_WAIT, answer).await {
                Ok(end) => end?,
                Err(_) => return Ok(Ok(stopped())),
            }
        }
    };
    Ok(Ok(Ended {
        finish: finish(&end),
        usage: usage(&end),
    }))
}

fn finish(end: &PromptResponse) -> Finish {
    match end.stop_reason {
        StopReason::EndTurn => Finish::Complete,
        StopReason::MaxTokens | StopReason::MaxTurnRequests => Finish::Limit,
        StopReason::Refusal => Finish::Refused,
        StopReason::Cancelled => Finish::Stopped,
        _ => Finish::Interrupted(tr("外部 Agent 没有说明结束的原因").to_owned()),
    }
}

/// The adapter counts tokens in a field of its own.
fn usage(end: &PromptResponse) -> Usage {
    let count = |name: &str| {
        let counted = end.meta.as_ref()?.get("quota")?.get("token_count")?;
        counted.get(name)?.as_u64()
    };
    Usage {
        input: count("inputTokens"),
        output: count("outputTokens"),
    }
}

/// Our tools, as the agent sees them.
struct Tools {
    offered: Vec<Tool>,
    events: mpsc::Sender<News>,
    said: Said,
}

impl Tools {
    fn new(job: &Job, events: mpsc::Sender<News>, said: Said) -> Self {
        Self {
            offered: job.tools.clone(),
            events,
            said,
        }
    }

    /// Answers a message. `None` means that nobody waits for the answer any more.
    async fn answer(
        &self,
        request: MessageMcpRequest,
        cx: ConnectionTo<Agent>,
        withdrawn: impl Future<Output = ()>,
    ) -> Option<MessageMcpResponse> {
        let result = match request.method.as_str() {
            "server/discover" => json!({
                "supportedVersions": ["2026-07-28"], "capabilities": {"tools": {}},
                "serverInfo": {"name": SERVER, "version": env!("CARGO_PKG_VERSION")},
            }),
            "tools/list" => {
                let tools = self.offered.iter().map(|tool| {
                    json!({
                        "name": tool.name, "description": tool.description,
                        "inputSchema": tool.arguments,
                    })
                });
                json!({"tools": tools.collect::<Vec<_>>()})
            }
            "tools/call" => {
                let text = self.call(&request, cx, withdrawn).await?;
                json!({"content": [{"type": "text", "text": text}], "isError": false})
            }
            _ => {
                let error = json!({"error": {"code": -32601, "message": "unknown method"}});
                return serde_json::from_value(error).ok();
            }
        };
        let mut result = result;
        result["resultType"] = json!("complete");
        result["ttlMs"] = json!(0);
        result["cacheScope"] = json!("private");
        serde_json::from_value(json!({ "result": result })).ok()
    }

    async fn call(
        &self,
        request: &MessageMcpRequest,
        cx: ConnectionTo<Agent>,
        withdrawn: impl Future<Output = ()>,
    ) -> Option<String> {
        let params = request.params.clone().unwrap_or_default();
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let arguments = arguments.to_string();
        if !self.offered.iter().any(|tool| tool.name == name) {
            return Some(tr("没有这个工具").to_owned());
        }
        if arguments.len() > MAX_ARGUMENTS {
            return Some(tr("参数过长").to_owned());
        }
        let call = Call {
            id: format!("external-{}", self.said.lock().len() + 1),
            name: name.to_owned(),
            arguments,
        };
        let gone = CancellationToken::new();
        // Whatever ends this call also takes its question back from the user.
        let _guard = gone.clone().drop_guard();
        let (answer, answered) = oneshot::channel();
        let asked = Asked {
            call: call.clone(),
            withdrawn: gone.clone(),
            answer,
        };
        self.events.send(News::Asked(asked)).await.ok()?;
        let token = params
            .get("_meta")
            .and_then(|meta| meta.get("progressToken"));
        let mut signs = interval_at(Instant::now() + PROGRESS, PROGRESS);
        let mut count = 0_u64;
        tokio::pin!(withdrawn, answered);
        loop {
            tokio::select! {
                result = &mut answered => {
                    let result = result.ok()?;
                    self.said.lock().push((call, result.clone()));
                    return Some(result);
                }
                () = &mut withdrawn => {
                    gone.cancel();
                    // The step ends in its own time. A write can already have happened.
                    wait_for_step(&mut answered).await;
                    return None;
                }
                _ = signs.tick() => {
                    if let Some(token) = token {
                        count += 1;
                        let note = json!({"progressToken": token, "progress": count});
                        let note = MessageMcpNotification::new(
                            request.server_id.clone(),
                            request.request_id.clone(),
                            "notifications/progress",
                        )
                        .params(note.as_object().cloned());
                        let _ = cx.send_notification(note);
                    }
                }
            }
        }
    }
}

/// Waits until a step that was withdrawn has ended, but not forever.
async fn wait_for_step(answered: &mut oneshot::Receiver<String>) {
    let end = Instant::now() + STOP_WAIT * 2;
    tokio::select! {
        _ = answered => {}
        () = sleep_until(end) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool() -> Tool {
        Tool {
            name: "run_query",
            description: "Runs a query".into(),
            arguments: json!({"type": "object"}),
        }
    }

    #[test]
    fn test_should_turn_everything_off_but_our_tools() {
        let settings = Kind::Claude.session("system", &[tool()]);
        let options = &settings["claudeCode"]["options"];
        for name in ["tools", "settingSources", "skills"] {
            assert_eq!(options[name], json!([]), "{name}");
        }
        assert_eq!(options["strictMcpConfig"], json!(true));
        assert_eq!(options["persistSession"], json!(false));
        assert_eq!(options["permissionMode"], json!("default"));
        assert_eq!(options["allowedTools"], json!(["mcp__tabula__run_query"]));
        assert_eq!(settings["systemPrompt"], json!("system"));
    }

    #[test]
    fn test_should_only_pass_known_variables_on() {
        let all = [
            "PATH",
            "NODE_OPTIONS",
            "PGPASSWORD",
            "CLAUDE_CODE_EXECUTABLE",
            "HOME",
        ];
        let all = all.map(|name| (OsString::from(name), OsString::from("x")));
        let kept = inherited(all.into_iter()).into_keys().collect::<Vec<_>>();
        assert_eq!(kept, ["HOME", "PATH"]);
    }

    /// A script that answers the first request with `answer`, which can use `$id`.
    #[cfg(unix)]
    async fn script(folder: &Path, answer: &str) -> Result<Adapter> {
        use std::os::unix::fs::PermissionsExt as _;

        let program = folder.join("claude-agent-acp");
        let text = format!(
            "#!/bin/sh\nread -r line\nid=$(printf '%s' \"$line\" | sed \
             's/.*\"id\":\\(\"[^\"]*\"\\|[0-9]*\\).*/\\1/')\n{answer}\n"
        );
        tokio::fs::write(&program, text).await?;
        let mode = std::fs::Permissions::from_mode(0o755);
        tokio::fs::set_permissions(&program, mode).await?;
        Adapter::find(Kind::Claude, Some(&program)).context("not found")
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_should_refuse_another_version_and_a_broken_program() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let started = |version: &str| {
            format!(
                "echo '{{\"jsonrpc\":\"2.0\",\"id\":'$id',\"result\":{{\"protocolVersion\":1,\"\
                 agentCapabilities\":{{\"mcpCapabilities\":{{\"acp\":true}}}},\"agentInfo\":{{\"\
                 name\":\"@agentclientprotocol/claude-agent-acp\",\"version\":\"{version}\"}}}}}}'"
            )
        };
        let (_, version) = Kind::Claude.package();
        let adapter = script(folder.path(), &started(version)).await?;
        check(&adapter).await?;
        let adapter = script(folder.path(), &started("0.119.3")).await?;
        let error = check(&adapter).await.err().context("accepted")?;
        assert!(error.to_string().contains("0.119.3"), "{error}");
        let adapter = script(folder.path(), "echo 'Node is too old' >&2; exit 1").await?;
        assert!(check(&adapter).await.is_err());
        assert!(Adapter::find(Kind::Claude, Some(folder.path())).is_none());
        Ok(())
    }
}
