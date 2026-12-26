//! Our tools, as the agent sees them, and the limits for what it sends.
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use agent_client_protocol::{
    Agent,
    v1::{
        ConnectionTo,
        schema::{MessageMcpNotification, MessageMcpRequest, MessageMcpResponse},
    },
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, interval_at, sleep, sleep_until},
};
use tokio_util::sync::CancellationToken;

use super::{Asked, News, SERVER, STOP_WAIT};
use crate::{
    ai::{Call, Tool, journal::Later},
    i18n::tr,
};

/// A call that waits for the user has to show signs of life.
const PROGRESS: Duration = Duration::from_secs(15);
/// How long the agent may say nothing while no step runs.
const MAX_SILENCE: Duration = Duration::from_secs(300);
const MAX_ARGUMENTS: usize = 64 * 1024;
/// The most text for one question, in bytes.
const MAX_TEXT: usize = 1024 * 1024;
/// `studio` stops an agent earlier. This also counts the calls that it does not see.
const MAX_CALLS: usize = 100;

/// What the agent has used up.
#[derive(Debug)]
pub(super) struct Meter {
    text: AtomicUsize,
    calls: AtomicUsize,
    /// The calls that wait for a result.
    open: AtomicUsize,
    last: Mutex<Instant>,
    /// The agent has sent too much.
    pub(super) full: CancellationToken,
}

impl Meter {
    pub(super) fn new() -> Self {
        Self {
            text: AtomicUsize::new(0),
            calls: AtomicUsize::new(0),
            open: AtomicUsize::new(0),
            last: Mutex::new(Instant::now()),
            full: CancellationToken::new(),
        }
    }

    pub(super) fn sign_of_life(&self) {
        *self.last.lock() = Instant::now();
    }

    /// Counts text. Returns whether there is still room for it.
    pub(super) fn text(&self, length: usize) -> bool {
        self.count(&self.text, length, MAX_TEXT) <= MAX_TEXT
    }

    fn count(&self, counter: &AtomicUsize, more: usize, limit: usize) -> usize {
        let count = counter
            .fetch_add(more, Ordering::Relaxed)
            .saturating_add(more);
        if count > limit {
            self.full.cancel();
        }
        count
    }

    /// Ends when the agent has said nothing for too long.
    pub(super) async fn silence(&self) {
        loop {
            sleep(PROGRESS).await;
            if self.open.load(Ordering::Relaxed) > 0 {
                self.sign_of_life();
            } else if self.last.lock().elapsed() > MAX_SILENCE {
                return;
            }
        }
    }
}

/// Counts a call as open until it is dropped.
struct Open<'a>(&'a AtomicUsize);

impl<'a> Open<'a> {
    fn new(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(counter)
    }
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(super) struct Tools {
    pub(super) offered: Vec<Tool>,
    pub(super) events: mpsc::UnboundedSender<News>,
    /// What the agent gets also goes into the log. A mere check has none.
    pub(super) log: Option<Later>,
    pub(super) meter: Arc<Meter>,
}

impl Tools {
    /// Answers a message. `None` means that nobody waits for the answer any more.
    pub(super) async fn answer(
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
        let number = self.meter.count(&self.meter.calls, 1, MAX_CALLS);
        let _open = Open::new(&self.meter.open);
        if !self.offered.iter().any(|tool| tool.name == name) {
            return Some(tr("没有这个工具").to_owned());
        }
        if arguments.len() > MAX_ARGUMENTS {
            return Some(tr("参数过长").to_owned());
        }
        let call = Call {
            id: format!("external-{number}"),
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
        self.events.send(News::Asked(asked)).ok()?;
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
                    if let Some(log) = &self.log {
                        log.add(call, result.clone());
                    }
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
