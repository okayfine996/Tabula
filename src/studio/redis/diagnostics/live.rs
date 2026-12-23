//! A bounded, opt-in MONITOR session. Connections are private and are dropped
//! on timeout, cancellation or a single primary disconnect. Only metadata
//! crosses the channel to GPUI.
use std::net::SocketAddr;

use async_channel::Sender;
use futures_util::{
    StreamExt,
    stream::{self, SelectAll},
};

use super::*;
use crate::i18n::{tf, tr};

pub const MAX_SECONDS: u64 = 60;
const MAX_PRIMARIES: usize = 16;

#[derive(Clone, Debug)]
pub struct Capture {
    pub at: String,
    pub primary: usize,
    pub database: u32,
    pub source: String,
    pub command: String,
}

#[derive(Debug)]
pub enum Event {
    Ready(usize),
    Command(Capture, u64),
}

impl Capture {
    pub(super) fn parse(line: &str, primary: usize) -> Option<Self> {
        // Only visit a small prefix. Redis escapes quotes and control
        // characters in arguments, and can emit very long lines.
        let prefix = line.get(..line.floor_char_boundary(line.len().min(512)))?;
        let (stamp, tail) = prefix.split_once(" [")?;
        let (seconds, micros) = stamp.split_once('.')?;
        if micros.len() != 6 || !micros.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let (origin, args) = tail.split_once("] ")?;
        let (db, host) = origin.split_once(' ')?;
        let source = match host {
            "lua" | "module" => host.to_owned(),
            _ => host
                .parse::<SocketAddr>()
                .map_or_else(|_| tr("本地").to_owned(), |addr| addr.to_string()),
        };
        let (verb, _) = args.strip_prefix('"')?.split_once('"')?;
        let command = command_name(verb.as_bytes());
        Some(Self {
            at: clock(seconds.parse().ok()?, micros.parse().ok()?),
            database: db.parse().ok()?,
            primary,
            command,
            source,
        })
    }
}

pub async fn trace(db: Source, tx: Sender<Event>, cancel: CancellationToken) -> Result<u64> {
    let start = async {
        let nodes = driver(&db)?.primaries().await?;
        ensure!(
            (1..=MAX_PRIMARIES).contains(&nodes.nodes.len()),
            tr("最多同时监听 16 个主节点")
        );
        let mut streams = SelectAll::new();
        for (index, node) in nodes.nodes.iter().enumerate() {
            let primary = index.saturating_add(1);
            let monitor = node
                .client
                .get_async_monitor()
                .await
                .context(tr("无法打开 MONITOR 专用连接"))?;
            let mut messages = monitor.into_on_message::<String>();
            // Confirm that this is a live feed before claiming Ready. Some
            // protocol versions can represent a denied MONITOR as a reply.
            let token =
                getrandom::u64().map_err(|_| anyhow::anyhow!(tr("无法生成监听探测标识")))?;
            let marker = format!("tabula-probe-{token:016x}");
            cmd("PING")
                .arg(&marker)
                .query_async::<String>(&mut node.connection.clone())
                .await
                .context(tr("无法探测 MONITOR 权限"))?;
            let suffix = format!(r#""{marker}""#);
            loop {
                let raw = messages
                    .next()
                    .await
                    .context(tr("MONITOR 初始化时断开连接"))?;
                if raw.ends_with(&suffix) {
                    break;
                }
            }
            let events = messages
                .map(move |line| (primary, Some(line)))
                .chain(stream::iter([(primary, None)]))
                .boxed();
            streams.push(events);
        }
        Ok::<_, anyhow::Error>(streams)
    };
    let mut streams = tokio::select! {
        biased;
        ()=cancel.cancelled()=>return Ok(0),
        ()=tx.closed()=>return Ok(0),
        response=timeout(Duration::from_secs(10),start)=>response.context(tr("未收到 MONITOR 探测响应，请检查权限和连接"))??,
    };
    tx.try_send(Event::Ready(streams.len()))
        .context(tr("监听队列已关闭"))?;
    let mut skipped = 0u64;
    let end = tokio::time::sleep(Duration::from_secs(MAX_SECONDS));
    tokio::pin!(end);
    loop {
        tokio::select! {
            biased;
            ()=cancel.cancelled()=>break,
            ()=tx.closed()=>break,
            ()=&mut end=>break,
            event=streams.next()=>{
                let (node,raw)=event.context(tr("所有 MONITOR 连接已关闭"))?;
                let raw=raw.with_context(||tf!("主节点 {node} 的 MONITOR 连接已关闭", "The MONITOR connection of primary {node} is closed"))?;
                if let Some(item)=Capture::parse(&raw,node) {
                    if let Err(error)=tx.try_send(Event::Command(item,skipped)){
                        if error.is_closed(){break;}
                        skipped=skipped.saturating_add(1);
                    }
                } else {
                    skipped=skipped.saturating_add(1);
                }
            }
        }
    }
    Ok(skipped)
}
