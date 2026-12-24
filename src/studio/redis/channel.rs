use std::time::Duration;

use async_channel::Sender;
use futures_util::StreamExt;

use super::*;
use crate::i18n::tr;

#[derive(Debug, Clone)]
pub struct Message {
    pub at: String,
    pub channel: String,
    pub data: std::sync::Arc<[u8]>,
    pub total: usize,
    pub skipped: u64,
}
#[derive(Debug)]
pub enum Event {
    Ready,
    Received(Message),
    Closed(String),
}
pub async fn subscribe(
    db: Source,
    pattern: String,
    glob: bool,
    token: CancellationToken,
    tx: Sender<Event>,
) -> Result<()> {
    ensure!(!pattern.is_empty(), tr("请输入频道名或模式"));
    let mut subscription = tokio::select! {
        _=token.cancelled()=>return Ok(()),
        conn=tokio::time::timeout(Duration::from_secs(8),async{
            let mut connection=driver(&db)?.primaries().await?.primary().client.get_async_pubsub().await?;
            if glob{connection.psubscribe(pattern).await?}else{connection.subscribe(pattern).await?}
            Ok::<_,anyhow::Error>(connection)
        })=>conn.context(tr("连接订阅超时"))??
    };
    let mut stream = subscription.on_message();
    if tx.send(Event::Ready).await.is_err() {
        return Ok(());
    }
    let mut skipped = 0u64;
    loop {
        tokio::select! {
            biased;
            _=token.cancelled()=>return Ok(()),
            _=tx.closed()=>return Ok(()),
            msg=stream.next()=>{
                let msg=msg.context(tr("订阅连接断开，请重新订阅"))?;
                let bytes=msg.get_payload_bytes();
                let data=std::sync::Arc::from(&bytes[..bytes.len().min(64*1024)]);
                let item=Message{at:chrono::Local::now().format("%H:%M:%S%.3f").to_string(),
                    channel:msg.get_channel_name().into(),data,total:bytes.len(),skipped};
                if let Err(e)=tx.try_send(Event::Received(item)){
                    if e.is_closed(){return Ok(())}
                    skipped+=1;
                }
            }
        }
    }
}
pub async fn publish(
    db: &Source,
    channel: &str,
    payload: &str,
    hex: bool,
    readonly: bool,
) -> Result<u64> {
    ensure!(!readonly, tr("当前连接为只读"));
    ensure!(!channel.is_empty(), tr("请输入发布频道"));
    let bytes = decode(payload, hex)?;
    Ok(cmd("PUBLISH")
        .arg(channel)
        .arg(bytes)
        .query_async(&mut driver(db)?.connection().await?)
        .await?)
}
pub async fn active_channels(db: &Source, pattern: &str) -> Result<Vec<(String, u64)>> {
    let nodes = driver(db)?.primaries().await?;
    let mut counts = std::collections::BTreeMap::new();
    for node in &nodes.nodes {
        let mut conn = node.connection.clone();
        let mut names: Vec<Vec<u8>> = cmd("PUBSUB")
            .arg("CHANNELS")
            .arg(if pattern.is_empty() { "*" } else { pattern })
            .query_async(&mut conn)
            .await?;
        names.sort();
        names.truncate(500);
        if names.is_empty() {
            continue;
        }
        let items: Vec<(Vec<u8>, u64)> = cmd("PUBSUB")
            .arg("NUMSUB")
            .arg(names)
            .query_async(&mut conn)
            .await?;
        for (name, n) in items {
            if let Ok(name) = String::from_utf8(name) {
                *counts.entry(name).or_insert(0u64) += n;
            }
        }
    }
    Ok(counts.into_iter().take(500).collect())
}
