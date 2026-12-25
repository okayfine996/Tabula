//! Sends a request and passes the reply on while it arrives.
use std::{
    fmt,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::{Client, Response, StatusCode, redirect::Policy};
use serde_json::{Value, json};
use tokio::{sync::mpsc, time::timeout};
use tokio_util::sync::CancellationToken;
use tracing::debug;
use zeroize::Zeroizing;

use super::{
    endpoint::{Endpoint, ModelName, Provider},
    journal::{Entry, Usage},
    outbound::Outbound,
    sse::Decoder,
};
use crate::i18n::{tf, tr};

const ANTHROPIC_VERSION: &str = "2023-06-01";
/// Thinking counts towards this limit, and current models think unless told not to.
const ANTHROPIC_MAX_TOKENS: u32 = 16_000;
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
        })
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

/// What arrives while the model answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The service is at work but has no text yet, for example while the model thinks.
    Active,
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
    stream_within(
        Limits::of(&service.endpoint),
        service,
        outbound,
        events,
        stop,
    )
    .await
}

/// Sends the request and keeps a record of it.
async fn stream_within(
    limits: Limits,
    service: &Service,
    outbound: &Outbound,
    events: mpsc::Sender<Event>,
    stop: &CancellationToken,
) -> Result<Finish> {
    if stop.is_cancelled() {
        return Ok(Finish::Stopped);
    }
    let entry = Entry::begin(service.endpoint.label(), service.model.as_str(), outbound);
    let result = exchange(limits, service, outbound, events, stop, &entry).await;
    entry.end(&result);
    result
}

async fn exchange(
    limits: Limits,
    service: &Service,
    outbound: &Outbound,
    events: mpsc::Sender<Event>,
    stop: &CancellationToken,
    entry: &Entry,
) -> Result<Finish> {
    let mut sink = Sink {
        entry,
        events,
        started: Instant::now(),
        bytes: 0,
        has_text: false,
    };
    let ended = tokio::select! {
        biased;
        () = stop.cancelled() => return Ok(Finish::Stopped),
        ended = timeout(limits.total, receive(limits, service, outbound, &mut sink)) => {
            ended.unwrap_or_else(|_| Err(too_slow(service)))
        }
    };
    debug!(elapsed = ?sink.started.elapsed(), bytes = sink.bytes, "AI reply ended");
    match ended {
        Ok(Finish::Complete) if !sink.has_text => bail!(tr("模型没有返回可用内容")),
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
    events: mpsc::Sender<Event>,
    started: Instant,
    bytes: usize,
    has_text: bool,
}

impl Sink<'_> {
    /// Returns how the reply ends early, if it does.
    async fn take(&mut self, piece: Piece) -> Result<Option<Finish>> {
        if !piece.usage.is_empty() {
            self.entry.usage(piece.usage);
        }
        let event = match piece.text {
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

/// What one event of either format means.
#[derive(Debug, Default, PartialEq, Eq)]
struct Piece {
    text: Option<String>,
    finish: Option<Finish>,
    usage: Usage,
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
        return Err(status_error(status));
    }
    let provider = service.endpoint.provider;
    let mut decoder = Decoder::default();
    let mut size = 0_usize;
    while let Some(chunk) = next(limits, service, &mut response).await? {
        // A service that ignores `stream` sends one object. Events never start with a brace.
        if size == 0 && chunk.trim_ascii_start().first() == Some(&b'{') {
            let body = rest(limits, service, &mut response, chunk).await?;
            let piece = whole_reply(provider, &body)?;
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
        for data in decoded {
            if let Some(finish) = sink.take(event(provider, &data)?).await? {
                if service.endpoint.reports_usage_on_request() {
                    let rest = late_usage(&mut response, &mut decoder, sink.entry);
                    // The reply is complete without it.
                    let _ = timeout(USAGE_LIMIT, rest).await;
                }
                return Ok(finish);
            }
        }
    }
    if let Some(data) = decoder.finish()
        && let Some(finish) = sink.take(event(provider, &data)?).await?
    {
        return Ok(finish);
    }
    Ok(Finish::Interrupted(tr("连接提前结束").to_owned()))
}

/// Reads the event with the usage, which comes after the one that ends the text.
async fn late_usage(response: &mut Response, decoder: &mut Decoder, entry: &Entry) {
    while let Ok(Some(chunk)) = response.chunk().await {
        let Ok(events) = decoder.push(&chunk) else {
            return;
        };
        for data in events {
            match event(Provider::ChatCompletions, &data) {
                Ok(piece) if !piece.usage.is_empty() => return entry.usage(piece.usage),
                Ok(Piece { finish: None, .. }) => {}
                _ => return,
            }
        }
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
    let model = service.model.as_str();
    let body = match endpoint.provider {
        Provider::ChatCompletions => {
            let mut messages = vec![json!({"role": "system", "content": outbound.system()})];
            messages.extend(outbound.messages().iter().map(|message| json!(message)));
            let mut body = json!({"model": model, "stream": true, "messages": messages});
            // Other services can refuse a request with a field that they do not know.
            if endpoint.reports_usage_on_request() {
                body["stream_options"] = json!({"include_usage": true});
            }
            body
        }
        Provider::Anthropic => json!({
            "model": model,
            "stream": true,
            "max_tokens": ANTHROPIC_MAX_TOKENS,
            "system": outbound.system(),
            "messages": outbound.messages(),
        }),
    };
    let request = client(endpoint)?.post(endpoint.url.clone()).json(&body);
    Ok(authorize(endpoint.provider, request, service.secret()))
}

fn event(provider: Provider, data: &str) -> Result<Piece> {
    if provider == Provider::ChatCompletions && data.trim() == "[DONE]" {
        return Ok(Piece {
            finish: Some(Finish::Complete),
            ..Piece::default()
        });
    }
    if data.trim().is_empty() {
        return Ok(Piece::default());
    }
    let value: Value = serde_json::from_str(data).context(tr("AI 服务返回的 JSON 无效"))?;
    check_error(&value)?;
    Ok(match provider {
        Provider::ChatCompletions => Piece {
            text: text_at(&value, "/choices/0/delta/content"),
            finish: chat_finish(&value),
            usage: chat_usage(&value),
        },
        Provider::Anthropic => anthropic_event(&value),
    })
}

fn anthropic_event(value: &Value) -> Piece {
    let text = match value.get("type").and_then(Value::as_str) {
        // Text blocks follow each other without a separator.
        Some("content_block_start")
            if value.pointer("/content_block/type").and_then(Value::as_str) == Some("text")
                && value.get("index").and_then(Value::as_u64) > Some(0) =>
        {
            let start = text_at(value, "/content_block/text").unwrap_or_default();
            Some(format!("\n{start}"))
        }
        Some("content_block_delta") => text_at(value, "/delta/text"),
        _ => None,
    };
    Piece {
        text,
        finish: value
            .pointer("/delta/stop_reason")
            .and_then(Value::as_str)
            .map(anthropic_finish),
        // The first event counts the input, the last one the output.
        usage: value
            .pointer("/message/usage")
            .or_else(|| value.get("usage"))
            .map(anthropic_usage)
            .unwrap_or_default(),
    }
}

fn chat_usage(value: &Value) -> Usage {
    let count = |name: &str| value.get("usage")?.get(name)?.as_u64();
    Usage {
        input: count("prompt_tokens"),
        output: count("completion_tokens"),
    }
}

/// Text that comes from the cache of the service is counted apart, but it was sent too.
fn anthropic_usage(usage: &Value) -> Usage {
    let count = |name: &str| usage.get(name).and_then(Value::as_u64);
    let cached = ["cache_read_input_tokens", "cache_creation_input_tokens"]
        .iter()
        .filter_map(|name| count(name))
        .fold(0_u64, u64::saturating_add);
    Usage {
        input: count("input_tokens").map(|input| input.saturating_add(cached)),
        output: count("output_tokens"),
    }
}

/// Reads a reply that came as one object.
fn whole_reply(provider: Provider, body: &[u8]) -> Result<Piece> {
    let value: Value = serde_json::from_slice(body).context(tr("AI 服务返回的 JSON 无效"))?;
    check_error(&value)?;
    let (text, finish, usage) = match provider {
        Provider::ChatCompletions => (
            text_at(&value, "/choices/0/message/content"),
            chat_finish(&value),
            chat_usage(&value),
        ),
        Provider::Anthropic => (
            value
                .get("content")
                .and_then(Value::as_array)
                .map(|blocks| {
                    blocks
                        .iter()
                        .filter_map(|block| text_at(block, "/text"))
                        .collect::<Vec<_>>()
                        .join("\n")
                }),
            value
                .get("stop_reason")
                .and_then(Value::as_str)
                .map(anthropic_finish),
            value.get("usage").map(anthropic_usage).unwrap_or_default(),
        ),
    };
    Ok(Piece {
        text,
        finish,
        usage,
    })
}

fn text_at(value: &Value, pointer: &str) -> Option<String> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn chat_finish(value: &Value) -> Option<Finish> {
    Some(match text_at(value, "/choices/0/finish_reason")?.as_str() {
        "stop" => Finish::Complete,
        "length" => Finish::Limit,
        "content_filter" => Finish::Refused,
        _ => unknown_finish(),
    })
}

fn anthropic_finish(reason: &str) -> Finish {
    match reason {
        "end_turn" | "stop_sequence" => Finish::Complete,
        "max_tokens" | "model_context_window_exceeded" => Finish::Limit,
        "refusal" => Finish::Refused,
        _ => unknown_finish(),
    }
}

fn unknown_finish() -> Finish {
    Finish::Interrupted(tr("服务没有说明结束原因").to_owned())
}

/// Fails if the service reports an error inside a successful response. Only the kind of error is
/// used, because the message can repeat the request.
fn check_error(value: &Value) -> Result<()> {
    let Some(error) = value.get("error").filter(|error| !error.is_null()) else {
        return Ok(());
    };
    bail!(match error.get("type").and_then(Value::as_str) {
        Some("overloaded_error") => tr("AI 服务繁忙，请稍后重试"),
        Some("rate_limit_error") => tr("请求过多或额度不足，请稍后重试"),
        _ => tr("AI 服务报告了错误"),
    })
}

fn status_error(status: StatusCode) -> anyhow::Error {
    let code = status.as_u16();
    let text = match code {
        401 | 403 => tr("密钥无效，或没有使用此模型的权限"),
        404 => tr("没有找到此模型或服务地址"),
        429 => tr("请求过多或额度不足，请稍后重试"),
        529 => tr("AI 服务繁忙，请稍后重试"),
        _ => tr("请检查服务地址、密钥和模型名称"),
    };
    anyhow!(tf!(
        "服务返回 HTTP {code}：{text}",
        "The service returned HTTP {code}: {text}"
    ))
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
