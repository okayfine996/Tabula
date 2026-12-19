use super::*;
pub const PAGE: u32 = 60;
pub const KINDS: [&str; 6] = ["string", "hash", "list", "set", "zset", "stream"];

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Cursor {
    node: usize,
    offset: u64,
}
pub struct Scan {
    pub cursor: Cursor,
    pub items: Vec<(String, String)>,
    pub binary: usize,
}

pub async fn scan(
    db: &Source,
    pattern: &str,
    mut cursor: Cursor,
    cancel: &CancellationToken,
) -> Result<Scan> {
    let nodes = driver(db)?.primaries().await?;
    let mut binary = 0;
    let mut items = Vec::new();
    for _ in 0..80 {
        check_cancel(cancel)?;
        let mut conn = nodes
            .nodes
            .get(cursor.node)
            .context("主节点数量已变化，请重新扫描")?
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
            if let Ok(s) = String::from_utf8(key) {
                names.insert(s);
            } else {
                binary += 1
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
    Ok(Scan {
        cursor,
        items,
        binary,
    })
}

pub(super) fn timestamp((sec, micro): (i64, i64)) -> Result<i64> {
    sec.checked_mul(1000)
        .and_then(|n| n.checked_add(micro / 1000))
        .context("Redis 时间超出范围")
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
    ensure!(kind != "none", "键已过期或被删除，请重新扫描");
    let memory: Option<u64> = cmd("MEMORY")
        .arg("USAGE")
        .arg(&key)
        .query_async(&mut conn)
        .await
        .unwrap_or(None);
    let stamp = if memory.is_some_and(|size| size > 32 * 1024 * 1024) {
        Err(anyhow::anyhow!("大键仅浏览，不加载完整版本"))
    } else {
        Version::capture(&mut conn, &key, false).await
    };
    check_cancel(cancel)?;
    let total = db.driver.count_rows(&key, None).await?;
    let offset = offset.min(total.saturating_sub(1)) / (PAGE as u64) * (PAGE as u64);
    let rows = if kind == "string" && memory.is_some_and(|size| size > 32 * 1024 * 1024) {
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
    let note = stamp
        .as_ref()
        .err()
        .map(|e| format!("不能建立编辑快照 · {e}"));
    Ok(KeyPage {
        key,
        kind,
        rows,
        total,
        offset,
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
    Rename,
    Expire,
    Persist,
    Delete,
}
impl Op {
    pub fn info(self) -> (&'static str, &'static str, Option<&'static str>, bool) {
        use Op::*;
        match self {
            Set => ("SET", "设置值", None, true),
            HashSet => ("HSET", "写入字段", Some("字段名"), true),
            HashDel => ("HDEL", "删除字段", Some("字段名"), false),
            Prepend => ("LPUSH", "插到开头", None, true),
            Append => ("RPUSH", "追加到末尾", None, true),
            ListSet => ("LSET", "替换元素", Some("下标"), true),
            PopFront => ("LPOP", "移除首项", None, false),
            PopBack => ("RPOP", "移除末项", None, false),
            SetAdd => ("SADD", "添加成员", None, true),
            SetDel => ("SREM", "移除成员", None, true),
            ZAdd => ("ZADD", "写入成员", Some("分数"), true),
            ZDel => ("ZREM", "移除成员", None, true),
            StreamAdd => ("XADD", "追加消息", Some("字段名"), true),
            StreamDel => ("XDEL", "删除消息", Some("消息 ID"), false),
            Rename => ("RENAMENX", "重命名", Some("新键名"), false),
            Expire => ("EXPIRE", "设置过期", Some("有效秒数"), false),
            Persist => ("PERSIST", "设为永久", None, false),
            Delete => ("DEL", "删除键", None, false),
        }
    }
    pub fn list(kind: &str, create: bool) -> Vec<Self> {
        use Op::*;
        let mut actions = match kind {
            "string" => vec![Set],
            "hash" => vec![HashSet, HashDel],
            "list" => vec![Append, Prepend, ListSet, PopFront, PopBack],
            "set" => vec![SetAdd, SetDel],
            "zset" => vec![ZAdd, ZDel],
            "stream" => vec![StreamAdd, StreamDel],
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
        ensure!(!name.is_empty(), "请输入键名");
        if let Some(v) = &expected {
            ensure!(
                v.key == name && v.kind != "none" && Op::list(&v.kind, false).contains(&op),
                "键类型与操作不匹配"
            );
        } else {
            ensure!(
                KINDS.iter().any(|k| Op::list(k, true).contains(&op)),
                "新建键的操作无效"
            );
        }
        let mut args = vec![name.as_bytes().to_vec()];
        if op == Op::StreamAdd {
            args.push(b"*".to_vec())
        }
        if let Some(label) = op.info().2 {
            ensure!(!field.is_empty(), "请输入{label}");
            match op {
                Op::Expire => ensure!(
                    field
                        .parse::<i64>()
                        .is_ok_and(|n| n > 0 && n <= i64::MAX / 2000),
                    "请输入有效的正整数秒数"
                ),
                Op::ListSet => ensure!(field.parse::<i64>().is_ok(), "下标需要整数"),
                Op::ZAdd => ensure!(
                    field.parse::<f64>().is_ok_and(f64::is_finite),
                    "请输入有效分数"
                ),
                Op::Rename => ensure!(field != name, "新键名未变化"),
                _ => (),
            }
            args.push(field.as_bytes().to_vec())
        }
        if op.info().3 {
            args.push(decode(value, hex)?)
        }
        if op == Op::Set {
            if expected.is_none() {
                args.push(b"NX".to_vec())
            } else {
                args.push(b"XX".to_vec());
                args.push(b"KEEPTTL".to_vec())
            }
        }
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
            Op::Rename => String::from_utf8(self.args[1].clone()).ok(),
            Op::Delete => None,
            _ => Some(self.key.clone()),
        }
    }
    pub async fn apply(&self, db: &Source, readonly: bool) -> Result<(String, Option<String>)> {
        ensure!(!readonly, "当前连接为只读");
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
                "键或有效期发生变化，请重新载入后再编辑"
            ),
            None => ensure!(current.kind == "none", "该键已存在，不会覆盖"),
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
        let (value, exists) = result.context("提交前键已变化，本次操作已取消")?;
        if self.op == Op::Rename && matches!(value, Value::Int(0)) {
            bail!("目标键已存在，不会覆盖")
        }
        if self.op == Op::Set && matches!(value, Value::Nil) {
            bail!("键已变化，请刷新")
        }
        Ok((
            format!(
                "{} · {}",
                self.op.info().1,
                match value {
                    Value::Int(n) => format!("返回 {n}"),
                    Value::Okay => "成功".into(),
                    Value::BulkString(b) => label(&b, 72),
                    _ => "已执行".into(),
                }
            ),
            next.filter(|_| exists),
        ))
    }
}
