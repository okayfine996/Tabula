use super::*;
use crate::i18n::{tf, tr};
pub const PAGE: u32 = 60;
pub const KINDS: [&str; 10] = [
    "string",
    "hash",
    "list",
    "set",
    "zset",
    "stream",
    "bitmap",
    "HyperLogLog",
    "geo",
    "JSON",
];

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Cursor {
    node: usize,
    offset: u64,
}
pub struct Scan {
    pub cursor: Cursor,
    pub items: Vec<(String, String)>,
    pub hidden: usize,
}

pub async fn scan(
    db: &Source,
    pattern: &str,
    mut cursor: Cursor,
    cancel: &CancellationToken,
) -> Result<Scan> {
    let nodes = driver(db)?.primaries().await?;
    ensure!(pattern.len() <= 4096, tr("键名过滤条件超过 4 KiB"));
    let mut hidden = 0;
    let mut items = Vec::new();
    for _ in 0..80 {
        check_cancel(cancel)?;
        let mut conn = nodes
            .nodes
            .get(cursor.node)
            .context(tr("主节点数量已变化，请重新扫描"))?
            .connection
            .clone();
        let (next, batch): (u64, Vec<Vec<u8>>) = cmd("SCAN")
            .arg(cursor.offset)
            .arg("MATCH")
            .arg(if pattern.is_empty() { "*" } else { pattern })
            .arg("COUNT")
            .arg(100)
            .query_async(&mut conn)
            .await?;
        cursor.offset = next;
        if next == 0 {
            cursor.node = (cursor.node + 1) % nodes.nodes.len();
        }
        let mut names = BTreeSet::new();
        for key in batch {
            if (1..=4096).contains(&key.len())
                && let Ok(s) = String::from_utf8(key)
                && !s.chars().any(char::is_control)
            {
                names.insert(s);
            } else {
                hidden += 1
            }
        }
        if !names.is_empty() {
            let mut batch = pipe();
            for name in &names {
                batch.cmd("TYPE").arg(name);
            }
            let types: Vec<String> = batch.query_async(&mut conn).await?;
            items.extend(
                names
                    .into_iter()
                    .zip(types)
                    .filter(|(_, kind)| kind != "none"),
            );
        }
        if cursor == Cursor::default()
            || items.len() >= 100
            || (!items.is_empty() && cursor.offset != 0)
        {
            break;
        }
    }
    items.sort_unstable();
    items.dedup_by(|a, b| a.0 == b.0);
    Ok(Scan {
        cursor,
        items,
        hidden,
    })
}

pub(super) fn timestamp((sec, micro): (i64, i64)) -> Result<i64> {
    sec.checked_mul(1000)
        .and_then(|n| n.checked_add(micro / 1000))
        .context(tr("Redis 时间超出范围"))
}

#[derive(Clone, Debug)]
pub struct Version {
    key: String,
    kind: String,
    digest: Option<[u8; 32]>,
    expires: i64,
    pub ttl: i64,
    pub bytes: usize,
}
impl Version {
    async fn capture(conn: &mut impl ConnectionLike, key: &str, watched: bool) -> Result<Self> {
        let mut batch = pipe();
        // An intermediate EXEC would also clear WATCH.
        if !watched {
            batch.atomic();
        }
        let (kind, raw, ttl, now): (String, Option<Vec<u8>>, i64, (i64, i64)) = batch
            .cmd("TYPE")
            .arg(key)
            .cmd("DUMP")
            .arg(key)
            .cmd("PTTL")
            .arg(key)
            .cmd("TIME")
            .query_async(conn)
            .await?;
        let expires = if ttl < 0 {
            ttl
        } else {
            timestamp(now)?.saturating_add(ttl)
        };
        let digest = raw.as_ref().map(|data| Sha256::digest(data).into());
        Ok(Self {
            key: key.into(),
            kind,
            digest,
            expires,
            ttl,
            bytes: raw.map_or(0, |d| d.len()),
        })
    }
    fn same(&self, other: &Self) -> bool {
        self.key == other.key
            && self.digest == other.digest
            && self.kind == other.kind
            && (self.expires == other.expires
                || (self.expires > 0
                    && other.expires > 0
                    && self.expires.abs_diff(other.expires) <= 5))
    }
}

pub struct KeyPage {
    pub key: String,
    pub kind: String,
    pub rows: QueryResultSet,
    pub total: u64,
    pub offset: u64,
    pub size: Option<u64>,
    pub version: Option<Version>,
    pub note: Option<String>,
}

pub async fn load(
    db: &Source,
    key: String,
    offset: u64,
    cancel: &CancellationToken,
) -> Result<KeyPage> {
    let mut conn = driver(db)?
        .primaries()
        .await?
        .for_key(key.as_bytes())
        .connection
        .clone();
    let kind: String = cmd("TYPE").arg(&key).query_async(&mut conn).await?;
    ensure!(kind != "none", tr("键已过期或被删除，请重新扫描"));
    let memory: Option<u64> = cmd("MEMORY")
        .arg("USAGE")
        .arg(&key)
        .query_async(&mut conn)
        .await
        .unwrap_or(None);
    let size = if kind == "string" {
        cmd("STRLEN")
            .arg(&key)
            .query_async::<u64>(&mut conn)
            .await
            .ok()
    } else {
        None
    };
    let large = memory
        .into_iter()
        .chain(size)
        .any(|bytes| bytes > 32 * 1024 * 1024);
    let stamp = if large {
        Err(anyhow::anyhow!(tr("大键仅浏览，不加载完整版本")))
    } else {
        Version::capture(&mut conn, &key, false).await
    };
    check_cancel(cancel)?;
    let total = db.driver.count_rows(&key, None).await?;
    let offset = offset.min(total.saturating_sub(1)) / (PAGE as u64) * (PAGE as u64);
    let rows = if kind == "string" && large {
        db.rows(&format!("GETRANGE {} 0 4095", quoted(key.as_bytes())))
            .await?
    } else {
        db.driver
            .query_page(PageQueryRequest {
                table: key.clone(),
                schema: None,
                offset,
                limit: PAGE,
                order_by: vec![],
                where_clause: None,
            })
            .await?
    };
    let note = stamp.as_ref().err().map(|e| {
        tf!(
            "不能建立编辑快照 · {e}",
            "Cannot take an edit snapshot · {e}"
        )
    });
    Ok(KeyPage {
        key,
        kind,
        rows,
        total,
        offset,
        size,
        version: stamp.ok(),
        note,
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    Set,
    HashSet,
    HashDel,
    Prepend,
    Append,
    ListSet,
    PopFront,
    PopBack,
    SetAdd,
    SetDel,
    ZAdd,
    ZDel,
    StreamAdd,
    StreamDel,
    BitSet,
    PfAdd,
    GeoAdd,
    JsonSet,
    JsonAppend,
    JsonDel,
    StreamTrim,
    GroupCreate,
    GroupSetId,
    GroupDrop,
    ConsumerCreate,
    ConsumerDrop,
    StreamAck,
    Rename,
    Expire,
    Persist,
    Delete,
}
impl Op {
    pub fn info(self) -> (&'static str, &'static str, Option<&'static str>, bool) {
        use Op::*;
        match self {
            Set => ("SET", tr("设置值"), None, true),
            HashSet => ("HSET", tr("写入字段"), Some(tr("字段名")), true),
            HashDel => ("HDEL", tr("删除字段"), Some(tr("字段名")), false),
            Prepend => ("LPUSH", tr("插到开头"), None, true),
            Append => ("RPUSH", tr("追加到末尾"), None, true),
            ListSet => ("LSET", tr("替换元素"), Some(tr("下标")), true),
            PopFront => ("LPOP", tr("移除首项"), None, false),
            PopBack => ("RPOP", tr("移除末项"), None, false),
            SetAdd => ("SADD", tr("添加成员"), None, true),
            SetDel => ("SREM", tr("移除成员"), None, true),
            ZAdd => ("ZADD", tr("写入成员"), Some(tr("分数")), true),
            ZDel => ("ZREM", tr("移除成员"), None, true),
            StreamAdd => ("XADD", tr("追加消息"), Some(tr("字段名")), true),
            StreamDel => ("XDEL", tr("删除消息"), Some(tr("消息 ID")), false),
            BitSet => ("SETBIT", tr("设置单个位"), Some(tr("位偏移")), true),
            PfAdd => ("PFADD", tr("添加去重样本"), None, true),
            GeoAdd => ("GEOADD", tr("写入坐标"), Some(tr("经度, 纬度")), true),
            JsonSet => ("JSON.SET", tr("写入 JSON"), Some(tr("JSON 路径")), true),
            JsonAppend => (
                "JSON.ARRAPPEND",
                tr("追加数组值"),
                Some(tr("JSON 路径")),
                true,
            ),
            JsonDel => ("JSON.DEL", tr("删除路径"), Some(tr("JSON 路径")), false),
            StreamTrim => ("XTRIM", tr("保留最新消息"), Some(tr("保留条数")), false),
            GroupCreate => ("XGROUP", tr("创建消费组"), Some(tr("消费组")), true),
            GroupSetId => ("XGROUP", tr("重置读取位置"), Some(tr("消费组")), true),
            GroupDrop => ("XGROUP", tr("删除消费组"), Some(tr("消费组")), false),
            ConsumerCreate => ("XGROUP", tr("创建消费者"), Some(tr("消费组")), true),
            ConsumerDrop => ("XGROUP", tr("删除消费者"), Some(tr("消费组")), true),
            StreamAck => ("XACK", tr("确认待处理消息"), Some(tr("消费组")), true),
            Rename => ("RENAMENX", tr("重命名"), Some(tr("新键名")), false),
            Expire => ("EXPIRE", tr("设置过期"), Some(tr("有效秒数")), false),
            Persist => ("PERSIST", tr("设为永久"), None, false),
            Delete => ("DEL", tr("删除键"), None, false),
        }
    }
    pub fn list(kind: &str, create: bool) -> Vec<Self> {
        use Op::*;
        let mut actions = match kind {
            "string" => vec![Set, BitSet, PfAdd],
            "bitmap" => vec![BitSet],
            "HyperLogLog" => vec![PfAdd],
            "geo" => vec![GeoAdd],
            "JSON" | "ReJSON-RL" => vec![JsonSet, JsonAppend, JsonDel],
            "hash" => vec![HashSet, HashDel],
            "list" => vec![Append, Prepend, ListSet, PopFront, PopBack],
            "set" => vec![SetAdd, SetDel],
            "zset" => vec![ZAdd, ZDel, GeoAdd],
            "stream" => vec![
                StreamAdd,
                StreamDel,
                StreamTrim,
                GroupCreate,
                GroupSetId,
                GroupDrop,
                ConsumerCreate,
                ConsumerDrop,
                StreamAck,
            ],
            _ => vec![],
        };
        if create {
            actions.truncate(1)
        } else {
            actions.extend([Rename, Expire, Persist, Delete])
        }
        actions
    }
}
#[derive(Clone)]
pub struct Change {
    key: String,
    expected: Option<Version>,
    op: Op,
    args: Vec<Vec<u8>>,
}
impl Change {
    pub fn prepare(
        name: &str,
        expected: Option<Version>,
        op: Op,
        field: &str,
        value: &str,
        hex: bool,
    ) -> Result<Self> {
        ensure!(
            !name.is_empty() && name.len() <= 4096,
            tr("键名应为 1 至 4,096 字节")
        );
        ensure!(field.len() <= 4096, tr("操作参数超过 4 KiB"));
        ensure!(
            value.len() <= 8 * 1024 * 1024,
            tr("编辑内容超过 8 MiB，请使用文件导入")
        );
        ensure!(!hex || op.binary_input(), tr("该操作需要文本参数"));
        if let Some(v) = &expected {
            ensure!(
                v.key == name && v.kind != "none" && Op::list(&v.kind, false).contains(&op),
                tr("键类型与操作不匹配")
            );
        } else {
            ensure!(
                KINDS.iter().any(|k| Op::list(k, true).contains(&op)),
                tr("新建键的操作无效")
            );
        }
        let args = op.arguments(name, field, value, hex, expected.is_none())?;
        Ok(Self {
            key: name.into(),
            expected,
            op,
            args,
        })
    }
    pub fn preview(&self) -> String {
        std::iter::once(self.op.info().0.to_owned())
            .chain(self.args.iter().map(|arg| quoted(arg)))
            .collect::<Vec<_>>()
            .join(" ")
    }
    fn next(&self) -> Option<String> {
        match self.op {
            Op::Rename => String::from_utf8(self.args.get(1)?.clone()).ok(),
            Op::Delete => None,
            _ => Some(self.key.clone()),
        }
    }
    pub async fn apply(&self, db: &Source, readonly: bool) -> Result<(String, Option<String>)> {
        ensure!(!readonly, tr("当前连接为只读"));
        tokio::time::timeout(std::time::Duration::from_secs(25), self.write(db))
            .await
            .context(tr("等待 Redis 超时，修改可能已经生效，请刷新核对"))?
    }
    async fn write(&self, db: &Source) -> Result<(String, Option<String>)> {
        // Never WATCH a pooled connection. Any error drops this session,
        // including a failed version check or a disconnect before EXEC.
        let mut conn = driver(db)?
            .primaries()
            .await?
            .for_key(self.key.as_bytes())
            .client
            .get_multiplexed_async_connection()
            .await?;
        cmd("WATCH")
            .arg(&self.key)
            .query_async::<()>(&mut conn)
            .await?;
        let current = Version::capture(&mut conn, &self.key, true).await?;
        match &self.expected {
            Some(before) => ensure!(
                before.same(&current),
                tr("键或有效期发生变化，请重新载入后再编辑")
            ),
            None => ensure!(current.kind == "none", tr("该键已存在，不会覆盖")),
        }
        let mut txn = pipe();
        txn.atomic().cmd(self.op.info().0);
        for arg in &self.args {
            txn.arg(arg.as_slice());
        }
        // Removing the last member of a Redis collection can remove the
        // key too. Read its existence in this transaction, before another
        // client could recreate it and influence the selected row.
        let next = self.next();
        txn.cmd("EXISTS").arg(next.as_deref().unwrap_or(&self.key));
        let result: Option<(Value, bool)> = txn.query_async(&mut conn).await?;
        let (value, exists) = result.context(tr("提交前键已变化，本次操作已取消"))?;
        if self.op == Op::Rename && matches!(value, Value::Int(0)) {
            bail!(tr("目标键已存在，不会覆盖"))
        }
        if self.op == Op::JsonSet && matches!(value, Value::Nil) {
            bail!(tr("JSON 路径不存在或父级不匹配，未写入"));
        }
        if self.op == Op::JsonAppend
            && matches!(&value,Value::Array(results) if results.iter().all(|v|matches!(v, Value::Nil)))
        {
            bail!(tr("JSON 路径没有匹配数组，未追加"));
        }
        if self.op == Op::Set && matches!(value, Value::Nil) {
            bail!(tr("键已变化，请刷新"))
        }
        Ok((
            format!(
                "{} · {}",
                self.op.info().1,
                match value {
                    Value::Int(n) => tf!("返回 {n}", "Returned {n}"),
                    Value::Okay => tr("成功").into(),
                    Value::BulkString(b) => label(&b, 72),
                    _ => tr("已执行").into(),
                }
            ),
            next.filter(|_| exists),
        ))
    }
}
