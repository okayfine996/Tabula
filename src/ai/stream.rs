//! Sends a request and passes the reply on while it arrives.
use std::{
    fmt,
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow, bail, ensure};
use reqwest::{
    Client, Response, StatusCode,
    header::{HeaderMap, RETRY_AFTER},
    redirect::Policy,
};
use tokio::{sync::mpsc, time::timeout};
use tokio_util::sync::CancellationToken;
use tracing::debug;
use zeroize::Zeroizing;

use super::{
    endpoint::{Endpoint, ModelName, Provider},
    journal::{Entry, Usage},
    outbound::Outbound,
    parameters::ModelParameters,
    sse::Decoder,
    tools::{Call, Original},
    wire::{Piece, Reader, body},
};
use crate::i18n::{tf, tr};

const ANTHROPIC_VERSION: &str = "2023-06-01";
const MAX_TEXT_BYTES: usize = 1024 * 1024;
/// The format wraps every few characters in an object, so the reply is far larger than its text.
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;
/// How many events wait for the reader before the connection does.
pub const EVENT_BUFFER: usize = 64;
/// How long to wait for the count of the service once the text is complete.
const USAGE_LIMIT: Duration = Duration::from_secs(1);
const CONNECT_LIMIT: Duration = Duration::from_secs(10);

/// How long to wait for the service.
#[derive(Clone, Copy, Debug)]
struct Limits {
    /// Until the reply starts, and between two pieces of it.
    idle: Duration,
    total: Duration,
}

impl Limits {
    fn of(endpoint: &Endpoint) -> Self {
        // A local server first loads the model from disk, and it gives up if the client leaves.
        let idle = if endpoint.is_local() { 600 } else { 90 };
        Self {
            idle: Duration::from_secs(idle),
            total: Duration::from_secs(30 * 60),
        }
    }
}

/// Where a request goes: an address, a model and the key.
#[derive(Clone)]
pub struct Service {
    endpoint: Endpoint,
    model: ModelName,
    key: Option<Zeroizing<String>>,
    parameters: ModelParameters,
}

impl Service {
    /// # Errors
    /// Returns an error if a remote service has no key.
    pub fn new(
        endpoint: Endpoint,
        model: ModelName,
        key: Option<Zeroizing<String>>,
    ) -> Result<Self> {
        let key = key.filter(|key| !key.trim().is_empty());
        ensure!(
            endpoint.is_local() || key.is_some(),
            tr("请先在 AI 设置中保存该服务的 API 密钥")
        );
        Ok(Self {
            endpoint,
            model,
            key,
            parameters: ModelParameters::default(),
        })
    }

    pub(crate) fn with_parameters(mut self, parameters: ModelParameters) -> Result<Self> {
        parameters.validate(&self.endpoint)?;
        self.parameters = parameters;
        Ok(self)
    }

    /// The address and the model, for telling whether two services are the same receiver.
    pub fn receiver(&self) -> (String, String) {
        (self.endpoint.label(), self.model.as_str().to_owned())
    }

    fn secret(&self) -> Option<&str> {
        self.key.as_ref().map(|key| key.trim())
    }
}

impl fmt::Debug for Service {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Service")
            .field("endpoint", &self.endpoint.label())
            .field("model", &self.model)
            .field("key", &self.key.as_ref().map(|_| "***"))
            .finish()
    }
}

/// The service has not taken a request, because there are too many. Nothing was generated, so the
/// same request can go out again.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Busy {
    message: String,
    /// How long the service wants the next request to wait.
    pub wait: Option<Duration>,
}

/// What arrives while the model answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The service is at work but has no text yet, for example while the model thinks.
    Active,
    /// What the model thinks. It is no part of the reply.
    Thought(String),
    Text(String),
}

/// Why a reply ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finish {
    Complete,
    /// The model reached the limit for its output or its context.
    Limit,
    Refused,
    /// The user stopped it.
    Stopped,
    /// The connection broke, or the service did not say why the reply ended.
    Interrupted(String),
}

impl Finish {
    /// Why the reply is incomplete, or `None` for a complete one.
    pub fn problem(&self) -> Option<&str> {
        match self {
            Self::Complete => None,
            Self::Limit => Some(tr("达到长度上限")),
            Self::Refused => Some(tr("模型拒绝回答")),
            Self::Stopped => Some(tr("已停止")),
            Self::Interrupted(reason) => Some(reason),
        }
    }
}

/// A reply that ended.
#[derive(Debug)]
pub struct Reply {
    pub finish: Finish,
    /// The tools that a complete reply asks for. An incomplete one asks for none, because its
    /// last call can be cut off.
    pub calls: Vec<Call>,
    /// A complete reply as the service wants it back.
    pub original: Option<Original>,
    pub usage: Usage,
}

impl From<Finish> for Reply {
    fn from(finish: Finish) -> Self {
        Self {
            finish,
            calls: Vec::new(),
            original: None,
            usage: Usage::default(),
        }
    }
}

/// Sends `outbound` once and passes the text on through `events`.
///
/// It never sends again by itself, because a second request costs money and repeats text.
///
/// # Errors
/// Returns an error if the request fails before any text arrives. Once there is text, a failure is
/// a [`Finish::Interrupted`], so that the text is kept.
pub async fn stream(
    service: &Service,
    outbound: &Outbound,
    events: mpsc::Sender<Event>,
    stop: &CancellationToken,
) -> Result<Finish> {
    Ok(converse(service, outbound, events, stop).await?.finish)
}

/// The same as [`stream()`], for a request that offers tools.
///
/// # Errors
/// The same as [`stream()`].
pub async fn converse(
    service: &Service,
    outbound: &Outbound,
    events: mpsc::Sender<Event>,
    stop: &CancellationToken,
) -> Result<Reply> {
    let limits = Limits::of(&service.endpoint);
    converse_within(limits, service, outbound, events, stop).await
}

/// Sends the request and keeps a record of it.
async fn converse_within(
    limits: Limits,
    service: &Service,
    outbound: &Outbound,
    events: mpsc::Sender<Event>,
    stop: &CancellationToken,
) -> Result<Reply> {
    if stop.is_cancelled() {
        return Ok(Finish::Stopped.into());
    }
    let entry = Entry::begin(service.endpoint.label(), service.model.as_str(), outbound);
    let mut sink = Sink {
        entry: &entry,
        reader: Reader::new(service.endpoint.provider),
        usage: Usage::default(),
        events,
        started: Instant::now(),
        bytes: 0,
        has_text: false,
    };
    let result = exchange(limits, service, outbound, &mut sink, stop).await;
    let (reader, usage) = (sink.reader, sink.usage);
    let result = result.and_then(|finish| {
        let mut reply = Reply::from(finish);
        reply.usage = usage;
        if reply.finish == Finish::Complete {
            let (calls, original) = reader.finish()?;
            reply.calls = calls;
            reply.original = Some(original);
        }
        Ok(reply)
    });
    entry.end(result.as_ref().map(|reply| &reply.finish));
    result
}

async fn exchange(
    limits: Limits,
    service: &Service,
    outbound: &Outbound,
    sink: &mut Sink<'_>,
    stop: &CancellationToken,
) -> Result<Finish> {
    let ended = tokio::select! {
        biased;
        () = stop.cancelled() => return Ok(Finish::Stopped),
        ended = timeout(limits.total, receive(limits, service, outbound, sink)) => {
            ended.unwrap_or_else(|_| Err(too_slow(service)))
        }
    };
    debug!(elapsed = ?sink.started.elapsed(), bytes = sink.bytes, "AI reply ended");
    match ended {
        Ok(Finish::Complete) if !sink.has_text && !sink.reader.has_calls() => {
            bail!(tr("模型没有返回可用内容"))
        }
        Ok(Finish::Interrupted(reason)) if !sink.has_text => bail!(reason),
        Err(error) if sink.has_text => Ok(Finish::Interrupted(error.to_string())),
        ended => ended,
    }
}

/// Collects a whole reply, for callers that cannot use a part of one.
///
/// # Errors
/// Returns an error if the request fails or the reply is incomplete.
pub async fn complete(
    service: &Service,
    outbound: &Outbound,
    stop: &CancellationToken,
) -> Result<String> {
    let (events, mut received) = mpsc::channel(EVENT_BUFFER);
    let collect = async {
        let mut text = String::new();
        while let Some(event) = received.recv().await {
            if let Event::Text(piece) = event {
                text.push_str(&piece);
            }
        }
        text
    };
    let (finish, text) = tokio::join!(stream(service, outbound, events, stop), collect);
    match finish? {
        Finish::Complete => Ok(text.trim().to_owned()),
        Finish::Stopped => bail!(tr("已停止等待回复")),
        finish => bail!(tf!(
            "模型的回复不完整：{}",
            "The reply is incomplete: {}",
            finish.problem().unwrap_or_default()
        )),
    }
}

/// Counts the text and hands it to the reader.
struct Sink<'a> {
    entry: &'a Entry,
    reader: Reader,
    usage: Usage,
    events: mpsc::Sender<Event>,
    started: Instant,
    bytes: usize,
    has_text: bool,
}

impl Sink<'_> {
    /// Returns how the reply ends early, if it does.
    async fn take(&mut self, piece: Piece) -> Result<Option<Finish>> {
        if !piece.usage.is_empty() {
            self.usage.update(piece.usage);
            self.entry.usage(piece.usage);
        }
        let (text, thought) = (piece.text, piece.thought);
        if let Some(thought) = thought
            && self.events.send(Event::Thought(thought)).await.is_err()
        {
            return Ok(Some(Finish::Stopped));
        }
        let event = match text {
            Some(text) => {
                self.bytes = self.bytes.saturating_add(text.len());
                ensure!(self.bytes <= MAX_TEXT_BYTES, tr("模型回复超过 1 MiB"));
                if !self.has_text && !text.trim().is_empty() {
                    self.has_text = true;
                    debug!(elapsed = ?self.started.elapsed(), "first AI text");
                }
                Event::Text(text)
            }
            None => Event::Active,
        };
        if self.events.send(event).await.is_err() {
            return Ok(Some(Finish::Stopped));
        }
        Ok(piece.finish)
    }
}

async fn receive(
    limits: Limits,
    service: &Service,
    outbound: &Outbound,
    sink: &mut Sink<'_>,
) -> Result<Finish> {
    let mut response = timeout(limits.idle, request(service, outbound)?.send())
        .await
        .map_err(|_| too_slow(service))?
        .map_err(|error| request_error(error, &service.endpoint))?;
    let status = response.status();
    debug!(elapsed = ?sink.started.elapsed(), status = status.as_u16(), "AI service replied");
    if !status.is_success() {
        // Some gateways echo the request, including its authorization header.
        return Err(status_error(status, response.headers()));
    }
    let mut decoder = Decoder::default();
    let mut size = 0_usize;
    while let Some(chunk) = next(limits, service, &mut response).await? {
        // A service that ignores `stream` sends one object. Events never start with a brace.
        if size == 0 && chunk.trim_ascii_start().first() == Some(&b'{') {
            let body = rest(limits, service, &mut response, chunk).await?;
            let piece = sink.reader.whole(&body)?;
            let finish = piece.finish.clone();
            return Ok(sink
                .take(piece)
                .await?
                .or(finish)
                .unwrap_or(Finish::Complete));
        }
        size = size.saturating_add(chunk.len());
        ensure!(size <= MAX_BODY_BYTES, tr("模型回复过大"));
        let decoded = decoder
            .push(&chunk)
            .map_err(|_| anyhow!(tr("模型回复过大")))?;
        let mut events = decoded.into_iter();
        while let Some(data) = events.next() {
            let piece = sink.reader.event(&data)?;
            if let Some(finish) = sink.take(piece).await? {
                if service.endpoint.reports_usage_on_request() {
                    let rest = late_usage(events.collect(), &mut response, &mut decoder, sink);
                    // The reply is complete without it.
                    let _ = timeout(USAGE_LIMIT, rest).await;
                }
                return Ok(finish);
            }
        }
    }
    if let Some(data) = decoder.finish() {
        let piece = sink.reader.event(&data)?;
        if let Some(finish) = sink.take(piece).await? {
            return Ok(finish);
        }
    }
    Ok(Finish::Interrupted(tr("连接提前结束").to_owned()))
}

/// Reads the event with the usage, which comes after the one that ends the text. Both can arrive
/// together, so it can already be in `events`.
async fn late_usage(
    mut events: Vec<String>,
    response: &mut Response,
    decoder: &mut Decoder,
    sink: &mut Sink<'_>,
) {
    loop {
        for data in events {
            match sink.reader.event(&data) {
                Ok(piece) if !piece.usage.is_empty() => {
                    sink.usage.update(piece.usage);
                    sink.entry.usage(piece.usage);
                    return;
                }
                Ok(Piece { finish: None, .. }) => {}
                _ => return,
            }
        }
        let Ok(Some(chunk)) = response.chunk().await else {
            return;
        };
        let Ok(next) = decoder.push(&chunk) else {
            return;
        };
        events = next;
    }
}

async fn next(
    limits: Limits,
    service: &Service,
    response: &mut Response,
) -> Result<Option<Vec<u8>>> {
    let chunk = timeout(limits.idle, response.chunk())
        .await
        .map_err(|_| too_slow(service))?
        .map_err(|error| anyhow::Error::new(error.without_url()).context(tr("连接中断")))?;
    Ok(chunk.map(Into::into))
}

async fn rest(
    limits: Limits,
    service: &Service,
    response: &mut Response,
    mut body: Vec<u8>,
) -> Result<Vec<u8>> {
    while let Some(chunk) = next(limits, service, response).await? {
        body.extend_from_slice(&chunk);
        ensure!(body.len() <= MAX_TEXT_BYTES, tr("模型回复超过 1 MiB"));
    }
    Ok(body)
}

/// A client that follows no redirects, so a key only reaches the address it was saved for.
pub(super) fn client(endpoint: &Endpoint) -> Result<Client> {
    let mut builder = Client::builder()
        .connect_timeout(CONNECT_LIMIT)
        .redirect(Policy::none());
    if endpoint.is_local() {
        builder = builder.no_proxy();
    }
    Ok(builder.build()?)
}

/// Adds the key in the way the service expects it.
pub(super) fn authorize(
    provider: Provider,
    request: reqwest::RequestBuilder,
    key: Option<&str>,
) -> reqwest::RequestBuilder {
    match (provider, key) {
        (Provider::ChatCompletions, Some(key)) => request.bearer_auth(key),
        (Provider::ChatCompletions, None) => request,
        (Provider::Anthropic, key) => request
            .header("x-api-key", key.unwrap_or_default())
            .header("anthropic-version", ANTHROPIC_VERSION),
    }
}

fn request(service: &Service, outbound: &Outbound) -> Result<reqwest::RequestBuilder> {
    let endpoint = &service.endpoint;
    let mut body = body(endpoint, service.model.as_str(), outbound);
    service.parameters.apply(endpoint.provider, &mut body);
    let request = client(endpoint)?.post(endpoint.url.clone()).json(&body);
    Ok(authorize(endpoint.provider, request, service.secret()))
}

/// The seconds of a `Retry-After`. A date is not worth reading: only short waits matter.
fn wait_of(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?;
    value.trim().parse().ok().map(Duration::from_secs)
}

fn status_error(status: StatusCode, headers: &HeaderMap) -> anyhow::Error {
    let code = status.as_u16();
    let text = match code {
        401 | 403 => tr("密钥无效，或没有使用此模型的权限"),
        404 => tr("没有找到此模型或服务地址"),
        429 => tr("请求过多或额度不足，请稍后重试"),
        503 | 529 => tr("AI 服务繁忙，请稍后重试"),
        _ => tr("请检查服务地址、密钥和模型名称"),
    };
    let message = tf!(
        "服务返回 HTTP {code}：{text}",
        "The service returned HTTP {code}: {text}"
    );
    if matches!(code, 429 | 503 | 529) {
        let wait = wait_of(headers);
        return Busy { message, wait }.into();
    }
    anyhow!(message)
}

fn too_slow(service: &Service) -> anyhow::Error {
    let host = service.endpoint.label();
    anyhow!(tf!(
        "{host} 没有在规定时间内回复，请重试或换用较小的模型",
        "{host} did not reply in time. Try again, or use a smaller model."
    ))
}

pub(super) fn request_error(error: reqwest::Error, endpoint: &Endpoint) -> anyhow::Error {
    let host = endpoint.label();
    let summary = if error.is_connect() {
        tf!(
            "无法连接 {host}，请确认 AI 服务正在运行",
            "Cannot reach {host}. Check that the AI service is running."
        )
    } else {
        tr("请求 AI 服务失败").to_owned()
    };
    anyhow::Error::new(error.without_url()).context(summary)
}

#[cfg(test)]
mod tests;
