//! SCAN has a count hint, not a hard limit. Always consume complete replies
//! before saving cursors; keep only the largest 100 sampled keys between calls.
use redis::aio::ConnectionManager;

use super::*;
use crate::i18n::tr;

const SCAN_STEPS: usize = 80;
const SCAN_COUNT: usize = 128;
const TOP: usize = 100;

#[derive(Clone, Debug)]
pub struct Usage {
    key: Vec<u8>,
    pub kind: String,
    pub bytes: u64,
    pub ttl: i64,
    pub primary: usize,
}
impl Usage {
    pub fn key(&self) -> Result<&str> {
        let key = std::str::from_utf8(&self.key).context(tr("二进制键仅支持查看和备份"))?;
        ensure!(
            !key.is_empty() && !key.chars().any(char::is_control),
            tr("此键名仅支持查看和备份")
        );
        Ok(key)
    }
    pub fn title(&self) -> String {
        self.key().map_or_else(
            |_| format!("0x{}", hex_bytes(self.key.get(..128).unwrap_or(&self.key))),
            str::to_owned,
        )
    }
}

#[derive(Clone, Debug, Default)]
pub struct LargeKeys {
    pub pattern: String,
    pub sampled: u64,
    pub skipped: u64,
    pub keys: Vec<Usage>,
    nodes: Vec<String>,
    primary: usize,
    cursor: u64,
}

impl LargeKeys {
    pub fn complete(&self) -> bool {
        self.primary >= self.nodes.len()
    }
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    fn add(&mut self, item: Usage) {
        self.sampled = self.sampled.saturating_add(1);
        if let Some(last) = self.keys.last()
            && self.keys.len() == TOP
            && item.bytes < last.bytes
        {
            return;
        }
        // SCAN may repeat keys. Rank by the largest observed sample.
        if self
            .keys
            .iter()
            .any(|u| u.key == item.key && u.bytes >= item.bytes)
        {
            return;
        }
        self.keys.retain(|u| u.key != item.key);
        let i = self
            .keys
            .partition_point(|v| v.bytes > item.bytes || v.bytes == item.bytes && v.key < item.key);
        if i < TOP {
            self.keys.insert(i, item);
            self.keys.truncate(TOP);
        }
    }

    async fn measure(&mut self, conn: &mut ConnectionManager, names: &[Vec<u8>]) -> Result<()> {
        let mut p = pipe();
        for name in names {
            p.cmd("TYPE")
                .arg(name)
                .cmd("MEMORY")
                .arg("USAGE")
                .arg(name)
                .arg("SAMPLES")
                .arg(5)
                .cmd("PTTL")
                .arg(name);
        }
        let response: Vec<Value> = p
            .query_async(conn)
            .await
            .context(tr("读取键类型、内存用量及过期时间失败"))?;
        ensure!(
            response.len() == names.len().saturating_mul(3),
            tr("Redis 内存用量响应不完整")
        );
        for (key, [kind, size, ttl]) in names.iter().zip(response.as_chunks::<3>().0) {
            let kind: String = from_redis_value(kind.clone())?;
            let bytes: Option<u64> = from_redis_value(size.clone())?;
            let ttl: i64 = from_redis_value(ttl.clone())?;
            if let Some(bytes) = bytes
                && ttl != -2
                && kind != "none"
            {
                self.add(Usage {
                    key: key.clone(),
                    kind,
                    bytes,
                    ttl,
                    primary: self.primary.saturating_add(1),
                });
            } else {
                self.skipped = self.skipped.saturating_add(1);
            }
        }
        Ok(())
    }

    async fn scan(&mut self, db: &Source, cancel: &CancellationToken) -> Result<()> {
        let nodes = driver(db)?.primaries().await?;
        let addresses = nodes
            .nodes
            .iter()
            .map(|node| node.client.get_connection_info().addr().to_string())
            .collect::<Vec<_>>();
        if self.nodes.is_empty() {
            self.nodes = addresses;
        } else {
            ensure!(
                self.nodes == addresses,
                tr("Redis 主节点已变化，请重新扫描")
            );
        }
        ensure!(!self.complete(), tr("扫描已完成，请重新扫描"));
        for _ in 0..SCAN_STEPS {
            check_cancel(cancel)?;
            let Some(node) = nodes.nodes.get(self.primary) else {
                break;
            };
            let mut conn = node.connection.clone();
            let (next, mut names): (u64, Vec<Vec<u8>>) = cmd("SCAN")
                .arg(self.cursor)
                .arg("MATCH")
                .arg(&self.pattern)
                .arg("COUNT")
                .arg(SCAN_COUNT)
                .query_async(&mut conn)
                .await?;
            ensure!(
                names.len() <= 8192,
                tr("一次扫描返回过多键，请缩小匹配范围")
            );
            let before = names.len();
            names.retain(|key| key.len() <= 4096);
            names.sort_unstable();
            names.dedup();
            self.skipped = self
                .skipped
                .saturating_add(before.saturating_sub(names.len()) as u64);
            for batch in names.chunks(SCAN_COUNT) {
                check_cancel(cancel)?;
                self.measure(&mut conn, batch).await?;
            }
            self.cursor = next;
            if next == 0 {
                self.primary = self.primary.saturating_add(1);
            }
        }
        Ok(())
    }
}

pub async fn large_keys(
    db: &Source,
    pattern: &str,
    previous: Option<LargeKeys>,
    cancel: &CancellationToken,
) -> Result<LargeKeys> {
    ensure!(pattern.len() <= 4096, tr("键名匹配模式超过 4 KiB"));
    let pattern = if pattern.is_empty() { "*" } else { pattern };
    let mut result = previous.unwrap_or_else(|| LargeKeys {
        pattern: pattern.into(),
        ..LargeKeys::default()
    });
    ensure!(result.pattern == pattern, tr("匹配模式已变化，请重新扫描"));
    tokio::select! {
        biased;
        ()=cancel.cancelled()=>bail!(tr("已停止扫描")),
        response=timeout(Duration::from_secs(45),result.scan(db,cancel))=>response.context(tr("大键扫描超时，请缩小匹配范围"))??,
    }
    Ok(result)
}
