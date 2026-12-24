//! Redis 8.10 adds a seventh field. Older servers can report a truncated
//! command, so we label its length as a sample and never expose arguments.
use std::cmp::Reverse;

use super::*;
use crate::i18n::tr;

const LOG_LIMIT: usize = 128;

#[derive(Clone, Debug)]
pub struct SlowQuery {
    pub id: u64,
    pub primary: usize,
    pub micros: u64,
    pub command: String,
    pub argc: u64,
    pub at: String,
    epoch: i64,
}

impl SlowQuery {
    pub(super) fn read(entry: Value, primary: usize) -> Result<Self> {
        let Value::Array(row) = entry else {
            bail!(tr("无效慢日志记录"))
        };
        let [id, stamp, elapsed, Value::Array(parts), ..] = row.as_slice() else {
            bail!(tr("慢日志缺少必填字段"))
        };
        let first = parts.first().context(tr("慢日志缺少命令"))?;
        let command = match first {
            Value::BulkString(v) => command_name(v),
            Value::SimpleString(v) => command_name(v.as_bytes()),
            _ => "—".into(),
        };
        let epoch: i64 = from_redis_value(stamp.clone())?;
        let argc = if let Some(count) = row.get(6) {
            from_redis_value(count.clone())?
        } else {
            parts.len() as u64
        };
        Ok(Self {
            id: from_redis_value(id.clone())?,
            primary,
            micros: from_redis_value(elapsed.clone())?,
            command,
            argc,
            at: clock(epoch, 0),
            epoch,
        })
    }
}

pub async fn slow_log(db: &Source, cancel: &CancellationToken) -> Result<Vec<SlowQuery>> {
    let read = async {
        let nodes = driver(db)?.primaries().await?;
        let mut all = Vec::new();
        for (index, node) in nodes.nodes.iter().enumerate() {
            check_cancel(cancel)?;
            let entries: Vec<Value> = cmd("SLOWLOG")
                .arg("GET")
                .arg(LOG_LIMIT)
                .query_async(&mut node.connection.clone())
                .await
                .context(tr("读取 Redis 慢日志失败"))?;
            ensure!(entries.len() <= LOG_LIMIT, tr("慢日志记录数超过请求上限"));
            for entry in entries {
                all.push(SlowQuery::read(entry, index.saturating_add(1))?);
            }
            all.sort_unstable_by_key(|e| (Reverse(e.epoch), Reverse(e.id), e.primary));
            all.truncate(LOG_LIMIT);
        }
        Ok(all)
    };
    tokio::select! {
        biased;
        ()=cancel.cancelled()=>bail!(tr("已取消读取慢日志")),
        response=timeout(Duration::from_secs(15),read)=>response.context(tr("读取慢日志超时"))?,
    }
}
