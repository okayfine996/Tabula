//! Agents of other vendors on this computer, such as the one of Claude. The user installs them, or
//! Tabula does it, see [`managed`].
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
mod claude;
mod codex;
pub mod managed;
mod options;
pub use options::{Catalog, OptionValue, Selection, catalog};
mod policy;
mod process;
mod tools;

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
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
            McpServer, McpServerAcp, MessageMcpRequest, Meta, NewSessionRequest, PromptRequest,
            PromptResponse, RequestPermissionOutcome, RequestPermissionRequest,
            RequestPermissionResponse, SessionNotification, SessionOptionsRequest, SessionUpdate,
            SetSessionModeRequest, StopReason, SystemPrompt, TextContent,
        },
    },
};
use anyhow::{Result, anyhow, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::{
    sync::{mpsc, oneshot},
    time::{sleep, timeout},
};
use tokio_util::{
    compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt},
    sync::CancellationToken,
};

use self::{
    managed::Bundle,
    process::{Running, clean},
    tools::{Meter, Tools},
};
use super::{
    Call, Finish, Item, Outbound, Tool,
    journal::{self, Later, Usage},
};
use crate::i18n::{tf, tr};

/// The name of our tools for the agent, which calls them `mcp__tabula__…`.
const SERVER: &str = "tabula";
const START_WAIT: Duration = Duration::from_secs(60);
/// How long the agent has to end after the user has stopped it.
const STOP_WAIT: Duration = Duration::from_secs(5);
/// How long the user has for the login in the browser.
const LOGIN_WAIT: Duration = Duration::from_secs(10 * 60);
/// The longest wait for the user, for the clock of the agent.
const TOOL_WAIT: &str = "900000";

/// The agents that can run a conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Claude,
    Codex,
}

/// The agent has no login that works.
#[derive(Clone, Copy, Debug, Error)]
#[error("{0}")]
pub struct NoLogin(&'static str);

impl Kind {
    pub const ALL: [Self; 2] = [Self::Claude, Self::Codex];

    /// What the user reads.
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => tr("Claude（本机 Agent）"),
            Self::Codex => tr("Codex（本机 Agent）"),
        }
    }

    /// The name of the product, for a command.
    pub fn vendor(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
        }
    }

    /// The package of the adapter, and the only version that was tested.
    pub fn package(self) -> (&'static str, &'static str) {
        match self {
            Self::Claude => claude::PACKAGE,
            Self::Codex => codex::PACKAGE,
        }
    }

    /// The name in the settings, which does not depend on the language.
    pub fn key(self) -> &'static str {
        self.program()
    }

    pub fn by_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.key() == key)
    }

    /// The command that installs the tested version.
    pub fn install(self) -> String {
        let (package, version) = self.package();
        format!("npm install -g {package}@{version}")
    }

    /// What helps when the program is missing or is not the tested one.
    fn remedy(self) -> String {
        if managed::size(self).is_some() {
            return tr("请在“设置 → AI 助手 → 外部 Agent”中安装").to_owned();
        }
        tf!(
            "请在终端中运行：{}",
            "Run this in a terminal: {}",
            self.install()
        )
    }

    /// Says that there is no program, and what helps.
    pub fn missing(self) -> String {
        tf!(
            "没有找到程序。{}",
            "The program was not found. {}",
            self.remedy()
        )
    }

    /// Tells the adapter which program of the vendor to start.
    fn vendor_variable(self) -> &'static str {
        match self {
            Self::Claude => "CLAUDE_CODE_EXECUTABLE",
            Self::Codex => "CODEX_PATH",
        }
    }

    /// Whether Tabula can start the login of the vendor.
    pub fn offers_login(self) -> bool {
        match self {
            // Anthropic does not allow other apps to offer its login.
            Self::Claude => false,
            Self::Codex => true,
        }
    }

    fn program(self) -> &'static str {
        match self {
            Self::Claude => claude::PROGRAM,
            Self::Codex => codex::PROGRAM,
        }
    }

    fn inherited(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &claude::INHERITED,
            Self::Codex => &codex::INHERITED,
        }
    }

    fn variables(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Claude => &claude::VARIABLES,
            Self::Codex => &codex::VARIABLES,
        }
    }

    /// Refuses a computer on which commands of somebody else would run beside the agent.
    async fn check_policy(self) -> Result<()> {
        match self {
            Self::Claude => claude::check_policy().await,
            Self::Codex => codex::check_policy().await,
        }
    }

    /// The part of the policy that can arrive while the agent starts.
    async fn check_late_policy(self, folder: &Path) -> Result<()> {
        match self {
            Self::Claude => claude::check_late_policy().await,
            Self::Codex => codex::check_late_policy(folder).await,
        }
    }

    /// Prepares the folder of a session. Returns the variables that name what is in it.
    async fn prepare(
        self,
        adapter: &Adapter,
        folder: &Path,
        preview: Option<&Selection>,
    ) -> Result<Vec<(&'static str, OsString)>> {
        match self {
            // On Linux, it would leave a folder for every question behind.
            Self::Claude => {
                let mut variables = claude::service().await?;
                variables.push(("XDG_CACHE_HOME", folder.join("cache").into()));
                Ok(variables)
            }
            Self::Codex => codex::prepare(adapter, folder, preview).await,
        }
    }

    /// Restrict the adapter even for a preview with no session, tools or prompt.
    fn session_meta(self, system: &str, tools: &[Tool]) -> Result<Meta> {
        let value = match self {
            Self::Claude => claude::session(system, tools),
            Self::Codex => codex::session(),
        };
        let Value::Object(meta) = value else {
            bail!("missing session restrictions for {}", self.vendor());
        };
        Ok(meta)
    }

    /// A session in which the agent only has our tools.
    fn session(self, folder: &Path, system: &str, meta: Meta) -> NewSessionRequest {
        let request = NewSessionRequest::new(folder)
            .meta(meta)
            .mcp_servers(vec![McpServer::Acp(McpServerAcp::new(SERVER, SERVER))]);
        match self {
            Self::Claude => request,
            Self::Codex => {
                let text = vec![ContentBlock::Text(TextContent::new(system))];
                request.system_prompt(SystemPrompt::new(text))
            }
        }
    }

    /// The mode in which the agent asks before it uses a tool that is not ours. Without this,
    /// the settings of the user decide, which can allow everything.
    fn mode(self) -> Option<&'static str> {
        match self {
            Self::Claude => Some("default"),
            // A variable of the adapter says it.
            Self::Codex => None,
        }
    }

    fn no_login(self) -> &'static str {
        match self {
            Self::Claude => tr(
                "Claude 没有登录，或登录被拒绝。请在“设置 → AI 助手 → 外部 Agent”中查看登录命令"
            ),
            Self::Codex => {
                tr("Codex 没有登录，或登录被拒绝。请在“设置 → AI 助手 → 外部 Agent”中登录")
            }
        }
    }
}

/// An adapter on this computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Adapter {
    pub kind: Kind,
    pub program: PathBuf,
    /// What the program runs, if Tabula has installed it. Then the program is Node.js.
    bundle: Option<Bundle>,
    selection: Selection,
}

impl Adapter {
    /// An adapter that is a program of its own.
    pub fn new(kind: Kind, program: PathBuf) -> Self {
        Self {
            kind,
            program,
            bundle: None,
            selection: Selection::default(),
        }
    }

    /// Use this explicit choice only for the session started by this handle.
    pub fn with_selection(mut self, selection: Selection) -> Self {
        self.selection = selection;
        self
    }
}

/// What the agent does while it works on a question.
#[derive(Debug)]
pub enum News {
    Text(String),
    /// What the agent thinks. It is no part of the reply.
    Thought(String),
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

impl From<Finish> for Ended {
    fn from(finish: Finish) -> Self {
        Self {
            finish,
            usage: Usage::default(),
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
            "只支持 {package} {version}，找到的是 {}。{}",
            "Only {package} {version} is supported, but this is {}. {}",
            found.map_or_else(
                || tr("未知版本").to_owned(),
                |(name, version)| clean(&format!("{name} {version}"))
            ),
            kind.remedy()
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
    let (events, _received) = mpsc::unbounded_channel();
    let nothing = Job {
        kind: adapter.kind,
        system: String::new(),
        request: Request::Check,
        tools: Vec::new(),
    };
    talk(adapter, nothing, events, &CancellationToken::new(), None)
        .await
        .map(|_| ())
}

/// Lets the vendor log the user in, with its own page in the browser. Tabula sees neither the page
/// nor the login.
///
/// # Errors
/// Returns an error if there is no login afterwards.
pub async fn login(adapter: &Adapter, stop: &CancellationToken) -> Result<()> {
    let work = async {
        match adapter.kind {
            Kind::Claude => bail!(adapter.kind.no_login()),
            Kind::Codex => codex::login(adapter).await,
        }
    };
    tokio::select! {
        biased;
        () = stop.cancelled() => bail!(tr("已取消登录")),
        result = work => result,
    }
}

/// The command for a terminal that logs the user in with the program that Tabula has installed, if
/// Tabula cannot start the login itself. This blocks shortly.
pub fn login_command(kind: Kind) -> Option<String> {
    if kind.offers_login() {
        return None;
    }
    let program = managed::vendor_program(kind)?;
    // PowerShell takes a path in quotes for a text, unless it is called.
    let call = if cfg!(windows) { "& " } else { "" };
    Some(format!("{call}\"{}\" auth login", program.display()))
}

/// Whether the agent seems to have a login. It can still be refused. This blocks shortly.
pub fn has_login(kind: Kind) -> bool {
    match kind {
        // Its login can be in the credential store of the system.
        Kind::Claude => true,
        Kind::Codex => codex::has_login(),
    }
}

enum Request {
    Check,
    Catalog(oneshot::Sender<Catalog>),
    Prompt(Vec<ContentBlock>),
}

/// What the agent has to do.
struct Job {
    kind: Kind,
    system: String,
    request: Request,
    tools: Vec<Tool>,
}

/// Lets the agent work on a question. `outbound` has one message with the whole conversation.
///
/// # Errors
/// Returns an error if the agent cannot be used or breaks off.
pub async fn converse(
    adapter: &Adapter,
    outbound: &Outbound,
    events: mpsc::UnboundedSender<News>,
    stop: &CancellationToken,
) -> Result<Ended> {
    // Tabula records what it hands over. Only the agent knows what it sends to its service.
    let record = journal::Entry::begin(adapter.label(), "ACP", outbound);
    let result = match job(adapter.kind, outbound) {
        Ok(job) => talk(adapter, job, events, stop, Some(record.later())).await,
        Err(error) => Err(error),
    };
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
        request: Request::Prompt(pictures.chain([text]).collect()),
        tools: outbound.tools().to_vec(),
    })
}

async fn talk(
    adapter: &Adapter,
    job: Job,
    events: mpsc::UnboundedSender<News>,
    stop: &CancellationToken,
    log: Option<Later>,
) -> Result<Ended> {
    let start = async {
        job.kind.check_policy().await?;
        let preview = matches!(job.request, Request::Catalog(_)).then_some(&adapter.selection);
        Running::start(adapter, preview).await
    };
    let mut running = tokio::select! {
        biased;
        () = stop.cancelled() => return Ok(Ended::from(Finish::Stopped)),
        running = start => running?,
    };
    let (input, output) = running.pipes()?;
    let place = Place {
        work: running.work.clone(),
        folder: running.folder.path().to_owned(),
    };
    let meter = Arc::new(Meter::new());
    let (texts, heard) = (events.clone(), meter.clone());
    let tools = Arc::new(Tools {
        offered: job.tools.clone(),
        events,
        log,
        meter: meter.clone(),
    });
    let connection = Client
        .v1()
        .on_receive_notification(
            async move |note: SessionNotification, _cx| {
                heard.sign_of_life();
                let text = |content| match content {
                    ContentBlock::Text(text) => Some(text.text),
                    _ => None,
                };
                let news = match note.update {
                    SessionUpdate::AgentMessageChunk(chunk) => text(chunk.content)
                        .filter(|text| heard.text(text.len()))
                        .map(News::Text),
                    SessionUpdate::AgentThoughtChunk(chunk) => text(chunk.content)
                        .filter(|text| heard.thought(text.len()))
                        .map(News::Thought),
                    _ => None,
                };
                if let Some(news) = news {
                    let _ = texts.send(news);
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
                if !tools.meter.request() {
                    return responder.respond_with_error(ProtocolError::request_cancelled());
                }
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
            async |cx: ConnectionTo<Agent>| {
                session(cx, job, &adapter.selection, &place, &meter, stop).await
            },
        );
    // An adapter that does not read any more would keep the connection open.
    let overdue = async {
        stop.cancelled().await;
        sleep(STOP_WAIT * 2).await;
    };
    let result = tokio::select! {
        biased;
        () = meter.full.cancelled() => Ok(Ok(Ended::from(Finish::Limit))),
        result = connection => result,
        error = running.crash() => Ok(Err(error)),
        () = overdue => Ok(Ok(Ended::from(Finish::Stopped))),
    };
    let result = result.unwrap_or_else(|error| Err(running.explain(&error)));
    // An agent that has sent too much gets no time to end by itself.
    if !meter.full.is_cancelled() {
        running.end().await;
    }
    result
}

/// The folders of a session.
struct Place {
    /// Where the agent works. It is empty.
    work: PathBuf,
    folder: PathBuf,
}

/// One session with one question. The outer error is one of the protocol.
async fn session(
    cx: ConnectionTo<Agent>,
    job: Job,
    selection: &Selection,
    place: &Place,
    meter: &Meter,
    stop: &CancellationToken,
) -> Result<Result<Ended>, ProtocolError> {
    let late = || anyhow!(tr("外部 Agent 没有及时启动，请重试"));
    let start = async {
        let started = cx
            .send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        if let Err(error) = check_version(job.kind, &started) {
            return Ok(Err(error));
        }
        if matches!(job.request, Request::Check) {
            return Ok(Ok(None));
        }
        let querying = matches!(job.request, Request::Catalog(_));
        let supported = started
            .agent_capabilities
            .session_capabilities
            .options
            .is_some();
        if !supported && (querying || !selection.is_empty()) {
            return Ok(Err(anyhow!(tr("此外部 Agent 不支持选择模型或思考强度"))));
        }
        // Codex reads model overrides from the private preview folder. Claude needs
        // a restricted session to compute the effort levels for a different model.
        let preview = querying && (job.kind == Kind::Codex || selection.is_empty());
        let meta = match job.kind.session_meta(&job.system, &job.tools) {
            Ok(meta) => meta,
            Err(error) => return Ok(Err(error)),
        };
        let (id, config) = if preview {
            let options = SessionOptionsRequest::new(&place.work).meta(meta);
            let response = cx.send_request(options).block_task().await?;
            (None, response.config_options)
        } else {
            let request = job
                .kind
                .session(&place.work, &job.system, meta)
                .config_options(selection.initial(job.kind));
            let session = cx.send_request(request).block_task().await?;
            if let Some(mode) = job.kind.mode() {
                let request = SetSessionModeRequest::new(session.session_id.clone(), mode);
                cx.send_request(request).block_task().await?;
            }
            (Some(session.session_id), session.config_options)
        };
        if let Err(error) = job.kind.check_late_policy(&place.folder).await {
            return Ok(Err(error));
        }
        let catalog = Catalog::read(job.kind, config.as_deref().unwrap_or_default());
        if let Err(error) = selection.check(&catalog) {
            return Ok(Err(error));
        }
        let prompt = match job.request {
            Request::Check => None,
            Request::Catalog(reply) => {
                let _ = reply.send(catalog);
                None
            }
            Request::Prompt(content) => id.map(|id| (id, content)),
        };
        Ok::<_, ProtocolError>(Ok(prompt))
    };
    let (id, content) = tokio::select! {
        biased;
        () = stop.cancelled() => return Ok(Ok(Ended::from(Finish::Stopped))),
        started = timeout(START_WAIT, start) => match started {
            Err(_) => return Ok(Err(late())),
            Ok(started) => match started? {
                Ok(Some(id)) => id,
                Ok(None) => return Ok(Ok(Ended::from(Finish::Stopped))),
                Err(error) => return Ok(Err(error)),
            },
        },
    };
    let prompt = PromptRequest::new(id.clone(), content);
    let answer = cx.send_request(prompt).block_task();
    tokio::pin!(answer);
    meter.sign_of_life();
    // Why it is stopped, if it does not end by itself.
    let cut = tokio::select! {
        end = &mut answer => return Ok(Ok(Ended::from(&end?))),
        () = stop.cancelled() => Finish::Stopped,
        reason = meter.overdue() => Finish::Interrupted(reason.to_owned()),
    };
    cx.send_notification(CancelNotification::new(id))?;
    let usage = match timeout(STOP_WAIT, answer).await {
        Ok(end) => usage(&end?),
        Err(_) => Usage::default(),
    };
    Ok(Ok(Ended { finish: cut, usage }))
}

impl From<&PromptResponse> for Ended {
    fn from(end: &PromptResponse) -> Self {
        Self {
            finish: finish(end),
            usage: usage(end),
        }
    }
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
    // What came from a cache or went into one is counted apart, under different names.
    let cached = [
        "cachedInputTokens",
        "cachedWriteTokens",
        "cacheWriteInputTokens",
    ];
    let cached = cached
        .into_iter()
        .filter_map(count)
        .fold(0, u64::saturating_add);
    Usage {
        input: count("inputTokens").map(|input| input.saturating_add(cached)),
        output: count("outputTokens"),
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use anyhow::Context;

    use super::{process::inherited, *};
    #[cfg(unix)]
    use crate::ai::testing::model_adapter;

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
        let kept = inherited(Kind::Claude, all.into_iter())
            .into_keys()
            .collect::<Vec<_>>();
        assert_eq!(kept, ["HOME", "PATH"]);
    }

    /// A script that answers the first request with `answer`, which can use `$id`.
    #[cfg(unix)]
    async fn script(folder: &Path, answer: &str) -> Result<Adapter> {
        use std::os::unix::fs::PermissionsExt as _;

        let program = folder.join("claude-agent-acp");
        // The `sed` of macOS only knows alternatives with `-E`.
        let read = r#"id=$(printf '%s' "$line" | sed -E 's/.*"id":("[^"]*"|[0-9]+).*/\1/')"#;
        let text = format!("#!/bin/sh\nread -r line\n{read}\n{answer}\n");
        tokio::fs::write(&program, text).await?;
        let mode = std::fs::Permissions::from_mode(0o755);
        tokio::fs::set_permissions(&program, mode).await?;
        Adapter::find(Kind::Claude, Some(&program)).context("not found")
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_should_discover_models_without_a_prompt_and_require_the_requested_one()
    -> Result<()> {
        let folder = tempfile::tempdir()?;
        let program = model_adapter(folder.path()).await?;
        let adapter = Adapter::find(Kind::Claude, Some(&program)).context("not found")?;
        let stop = CancellationToken::new();
        let found = catalog(&adapter, &stop).await?;
        assert_eq!(found.models.current().context("default model")?.id(), "a");
        let mut selection = Selection {
            model: found.models.current().cloned(),
            effort: None,
        };
        let confirmed = adapter.clone().with_selection(selection.clone());
        let options = catalog(&confirmed, &stop).await?;
        assert_eq!(options.models.current(), found.models.current());
        selection.model = found.models.choices.last().cloned();
        let rejected = adapter.with_selection(selection);
        let error = catalog(&rejected, &stop)
            .await
            .err()
            .context("accepted a different model")?;
        assert!(
            error.to_string().contains(tr(
                "外部 Agent 未接受所选模型或思考强度，请刷新模型列表后重选"
            )),
            "{error}"
        );
        let (events, _received) = mpsc::unbounded_channel();
        let job = Job {
            kind: Kind::Claude,
            system: String::new(),
            request: Request::Prompt(vec![ContentBlock::Text(TextContent::new(
                "private question",
            ))]),
            tools: Vec::new(),
        };
        let error = talk(&rejected, job, events, &stop, None)
            .await
            .err()
            .context("sent a prompt")?;
        assert!(error.to_string().contains(tr(
            "外部 Agent 未接受所选模型或思考强度，请刷新模型列表后重选"
        )));
        assert!(!program.with_extension("prompt").exists());
        Ok(())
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
