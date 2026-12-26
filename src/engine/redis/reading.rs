//! The commands that the agent may run. Redis has no session that refuses writes, so everything
//! that is not listed here is refused.
//!
//! That a command only reads is not enough: Redis runs one command at a time, and a command that
//! walks through a large key stops everyone else. So the list also limits how much a command can
//! ask for, and [`RedisDriver::read_command`] looks at the size of a key before it reads all of
//! it. `docs/research/spike-nosql-reading.md` has the measurements.
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use redis::Value;
use serde_json::json;

use super::driver::{
    RedisDriver, list_result, pair_result, parse_commands, result_set, value_cell,
};
use crate::{
    db::{Entries, QueryResultSet, value::DbValue},
    engine::ReadCommands,
    i18n::{tf, tr},
};

/// The most entries of a key that one command can ask for.
const MAX_ENTRIES: i64 = 100;
/// The most fields or members that a command can name.
const MAX_NAMED: usize = 51;
/// A collection with more entries is read in parts.
const MAX_WHOLE: i64 = 1_000;
/// The most bytes that a reply can have, as far as the server can tell before.
const MAX_BYTES: i64 = 1024 * 1024;
const MAX_KEY: usize = 4 * 1024;
/// How often one search asks the server for the next keys, and for how many each time.
const MAX_ROUNDS: usize = 100;
const ROUND: usize = 1_000;
const MAX_FOUND: usize = 500;

/// How many arguments a command can have.
const ARGUMENTS: [(&str, usize, usize); 42] = [
    ("DBSIZE", 0, 0),
    ("EXISTS", 1, MAX_NAMED),
    ("EXPIRETIME", 1, 1),
    ("GEODIST", 3, 4),
    ("GEOPOS", 2, MAX_NAMED),
    ("GET", 1, 1),
    ("GETBIT", 2, 2),
    ("GETRANGE", 3, 3),
    ("HEXISTS", 2, 2),
    ("HGET", 2, 2),
    ("HGETALL", 1, 1),
    ("HKEYS", 1, 1),
    ("HLEN", 1, 1),
    ("HMGET", 2, MAX_NAMED),
    ("HSCAN", 2, 6),
    ("HSTRLEN", 2, 2),
    ("HVALS", 1, 1),
    ("LINDEX", 2, 2),
    ("LLEN", 1, 1),
    ("LRANGE", 3, 3),
    ("MEMORY", 2, 2),
    ("OBJECT", 2, 2),
    ("PEXPIRETIME", 1, 1),
    ("PTTL", 1, 1),
    ("SCARD", 1, 1),
    ("SISMEMBER", 2, 2),
    ("SMEMBERS", 1, 1),
    ("SMISMEMBER", 2, MAX_NAMED),
    ("SSCAN", 2, 6),
    ("STRLEN", 1, 1),
    ("TTL", 1, 1),
    ("TYPE", 1, 1),
    ("XINFO", 2, 2),
    ("XLEN", 1, 1),
    ("XRANGE", 5, 5),
    ("XREVRANGE", 5, 5),
    ("ZCARD", 1, 1),
    ("ZCOUNT", 3, 3),
    ("ZMSCORE", 2, MAX_NAMED),
    ("ZRANGE", 3, 5),
    ("ZREVRANGE", 3, 4),
    ("ZSCAN", 2, 6),
];
const ALSO: [(&str, usize, usize); 3] = [("ZRANK", 2, 2), ("ZREVRANK", 2, 2), ("ZSCORE", 2, 2)];

pub(super) struct Reading;

impl ReadCommands for Reading {
    fn check(&self, script: &str) -> Result<String> {
        one(script)?;
        Ok(script.trim().to_owned())
    }

    fn guide(&self) -> &'static str {
        tr(
            "可用的命令：TYPE、TTL、EXISTS、DBSIZE、OBJECT ENCODING、MEMORY \
             USAGE；GET、GETRANGE、STRLEN；HGET、HMGET、HGETALL、HKEYS、HVALS、HLEN、HSCAN；\
             LRANGE、LINDEX、LLEN；SMEMBERS、SISMEMBER、SCARD、SSCAN；ZRANGE、ZREVRANGE、ZSCORE、\
             ZRANK、ZCOUNT、ZCARD、ZSCAN；XRANGE、XREVRANGE、XLEN、XINFO STREAM、XINFO \
             GROUPS；GEOPOS、GEODIST。范围最多 100 个元素，例如 LRANGE key 0 99；XRANGE 必须有 \
             COUNT。HSCAN、SSCAN 和 ZSCAN 的游标只能是 0，应用会自动继续，可以用 MATCH 筛选。超过 \
             1,000 个元素的键不能一次读完。",
        )
    }
}

/// Reads the one command in the script, if it is allowed.
fn one(script: &str) -> Result<Vec<String>> {
    let mut commands = parse_commands(script)?;
    let command = commands.pop().context(tr("请写一条 Redis 命令"))?;
    ensure!(commands.is_empty(), tr("每次只能执行一条命令"));
    allow(&command)?;
    Ok(command)
}

fn name(command: &[String]) -> String {
    let name = command.first().map(String::as_str);
    name.unwrap_or_default().to_ascii_uppercase()
}

fn argument(command: &[String], index: usize) -> &str {
    command.get(index).map(String::as_str).unwrap_or_default()
}

fn integer(command: &[String], index: usize) -> Result<i64> {
    let text = argument(command, index);
    text.parse()
        .with_context(|| tf!("“{text}”应该是整数", "“{text}” has to be an integer"))
}

fn allow(command: &[String]) -> Result<()> {
    let name = name(command);
    let known = ARGUMENTS.iter().chain(&ALSO).find(|known| known.0 == name);
    let Some((_, least, most)) = known else {
        bail!(tf!(
            "不能执行 {name}：它不在 Agent 可用的读取命令中",
            "Cannot run {name}: it is not one of the reading commands that the agent can use"
        ));
    };
    let count = command.len() - 1;
    ensure!(
        (*least..=*most).contains(&count),
        tf!(
            "{name} 的参数数量不对",
            "{name} has the wrong number of arguments"
        )
    );
    ensure!(
        command.iter().all(|part| part.len() <= MAX_KEY),
        tr("参数过长")
    );
    match name.as_str() {
        "MEMORY" => subcommand(command, &["USAGE"]),
        "OBJECT" => subcommand(command, &["ENCODING", "FREQ", "IDLETIME"]),
        "XINFO" => subcommand(command, &["STREAM", "GROUPS"]),
        "GETRANGE" => span(command, MAX_BYTES).map(|_| ()),
        "LRANGE" => span(command, MAX_ENTRIES).map(|_| ()),
        "ZRANGE" => {
            options(command, &["REV", "WITHSCORES"])?;
            span(command, MAX_ENTRIES).map(|_| ())
        }
        "ZREVRANGE" => {
            options(command, &["WITHSCORES"])?;
            span(command, MAX_ENTRIES).map(|_| ())
        }
        "XRANGE" | "XREVRANGE" => {
            let is_count = argument(command, 4).eq_ignore_ascii_case("COUNT");
            let count = integer(command, 5);
            ensure!(
                is_count && count.is_ok_and(|count| (1..=MAX_ENTRIES).contains(&count)),
                tf!(
                    "{name} 需要 COUNT，最多 {MAX_ENTRIES}",
                    "{name} needs a COUNT of at most {MAX_ENTRIES}"
                )
            );
            Ok(())
        }
        "HSCAN" | "SSCAN" | "ZSCAN" => {
            ensure!(
                argument(command, 2) == "0",
                tr("游标只能是 0，应用会自动读取后面的内容")
            );
            pattern(command).map(|_| ())
        }
        _ => Ok(()),
    }
}

fn subcommand(command: &[String], allowed: &[&str]) -> Result<()> {
    let asked = argument(command, 1);
    ensure!(
        allowed.iter().any(|name| asked.eq_ignore_ascii_case(name)),
        tf!(
            "{} 只能使用 {}",
            "{} can only be used with {}",
            name(command),
            allowed.join(", ")
        )
    );
    Ok(())
}

fn options(command: &[String], allowed: &[&str]) -> Result<()> {
    for option in command.iter().skip(4) {
        ensure!(
            allowed.iter().any(|name| option.eq_ignore_ascii_case(name)),
            tf!(
                "{} 不能使用 {option}",
                "{} cannot be used with {option}",
                name(command)
            )
        );
    }
    Ok(())
}

/// How many entries a range can have. A range from the start to the end of a key has no limit
/// that is known before.
fn span(command: &[String], most: i64) -> Result<i64> {
    let (start, stop) = (integer(command, 2)?, integer(command, 3)?);
    let length = ((start < 0) == (stop < 0))
        .then(|| stop.checked_sub(start)?.checked_add(1))
        .flatten();
    length.filter(|length| *length <= most).with_context(|| {
        tf!(
            "范围最多 {most} 个，例如 0 {}",
            "A range can have up to {most} entries, such as 0 {}",
            most - 1
        )
    })
}

/// The pattern of a scan. `COUNT` is accepted and has no effect, because the app chooses it.
fn pattern(command: &[String]) -> Result<Option<&str>> {
    let mut found = None;
    let options = command.get(3..).unwrap_or_default();
    ensure!(options.len() % 2 == 0, tr("扫描选项需要成对的名称和值"));
    for pair in options.chunks(2) {
        match pair {
            [name, value] if name.eq_ignore_ascii_case("MATCH") => found = Some(value.as_str()),
            [name, _] if name.eq_ignore_ascii_case("COUNT") => {}
            _ => bail!(tr("扫描只能使用 MATCH 和 COUNT")),
        }
    }
    Ok(found)
}

/// A value as JSON, for replies with several levels.
fn plain(value: Value) -> serde_json::Value {
    match value {
        Value::Array(values) | Value::Set(values) => values.into_iter().map(plain).collect(),
        Value::Map(pairs) => pairs
            .into_iter()
            .map(|(key, value)| json!([plain(key), plain(value)]))
            .collect(),
        value => match value_cell(value) {
            DbValue::Null => serde_json::Value::Null,
            DbValue::Bool(value) => json!(value),
            DbValue::Int(value) => json!(value),
            DbValue::Float(value) => json!(value),
            DbValue::Bytes(bytes) => {
                json!(tf!("（二进制，{} 字节）", "({} bytes)", bytes.len()))
            }
            DbValue::Text(text) | DbValue::Json(text) | DbValue::DateTime(text) => json!(text),
        },
    }
}

fn cell(value: Value) -> DbValue {
    match value {
        Value::Array(_) | Value::Set(_) | Value::Map(_) => DbValue::Json(plain(value).to_string()),
        value => value_cell(value),
    }
}

/// Finds keys whatever is around the text, unless it has signs of its own.
fn glob(filter: &str) -> String {
    if filter.contains(['*', '?', '[']) {
        filter.to_owned()
    } else {
        format!("*{}*", filter.replace('\\', "\\\\"))
    }
}

impl RedisDriver {
    async fn number(&self, parts: &[&str]) -> Result<i64> {
        let parts = parts.iter().map(|part| (*part).to_owned());
        let parts = parts.collect::<Vec<_>>();
        // A key that does not exist has no size.
        let number: Option<i64> = self.command_typed(&parts).await?;
        Ok(number.unwrap_or_default())
    }

    /// Refuses a command whose reply would be too large, as far as the server can tell.
    async fn check_size(&self, command: &[String]) -> Result<()> {
        let (key, name) = (argument(command, 1), name(command));
        let entries = match name.as_str() {
            "GET" => {
                let bytes = self.number(&["STRLEN", key]).await?;
                ensure!(
                    bytes <= MAX_BYTES,
                    tf!(
                        "值有 {bytes} 字节，请用 GETRANGE 读取一部分",
                        "The value has {bytes} bytes. Read a part of it with GETRANGE"
                    )
                );
                return Ok(());
            }
            "HGET" | "HMGET" => {
                let mut bytes = 0_i64;
                for field in command.iter().skip(2) {
                    let more = self.number(&["HSTRLEN", key, field]).await?;
                    bytes = bytes.saturating_add(more);
                }
                return small(bytes);
            }
            "HGETALL" | "HKEYS" | "HVALS" => whole(self.number(&["HLEN", key]).await?, "HSCAN")?,
            "SMEMBERS" => whole(self.number(&["SCARD", key]).await?, "SSCAN")?,
            "LRANGE" | "ZRANGE" | "ZREVRANGE" => span(command, MAX_ENTRIES)?,
            "XRANGE" | "XREVRANGE" => integer(command, 5)?,
            "LINDEX" => 1,
            "HSCAN" | "SSCAN" | "ZSCAN" => MAX_ENTRIES,
            // The first and the last entry are part of the reply.
            "XINFO" => 2,
            _ => return Ok(()),
        };
        let length = match self.kind_of(key).await?.as_str() {
            "hash" => "HLEN",
            "list" => "LLEN",
            "set" => "SCARD",
            "zset" => "ZCARD",
            "stream" => "XLEN",
            // The server explains what is wrong with the key.
            _ => return Ok(()),
        };
        let length = self.number(&[length, key]).await?.max(1);
        let bytes = self.number(&["MEMORY", "USAGE", key]).await?;
        small((bytes / length).saturating_mul(entries.min(length)))
    }

    async fn kind_of(&self, key: &str) -> Result<String> {
        self.command_typed(&["TYPE".to_owned(), key.to_owned()])
            .await
    }

    /// Runs one command from the list and returns its first rows and whether there are more.
    pub(super) async fn read_command(
        &self,
        script: &str,
        limit: usize,
    ) -> Result<(QueryResultSet, bool)> {
        let command = one(script)?;
        self.check_size(&command).await?;
        let name = name(&command);
        if name.ends_with("SCAN") {
            return self.scan_entries(&command, limit).await;
        }
        let value = self.command_typed::<Value>(&command).await?;
        let has_scores = command.iter().skip(4);
        let has_scores = has_scores
            .into_iter()
            .any(|v| v.eq_ignore_ascii_case("WITHSCORES"));
        let set = match (name.as_str(), value) {
            ("HGETALL", value) => pair_result(value, "Field", "Value"),
            ("ZRANGE" | "ZREVRANGE", value) if has_scores => pair_result(value, "Member", "Score"),
            ("XRANGE" | "XREVRANGE", Value::Array(entries)) => {
                let rows = entries.into_iter().map(|entry| match entry {
                    Value::Array(parts) => parts.into_iter().map(cell).collect(),
                    other => vec![cell(other), DbValue::Null],
                });
                result_set(&["ID", "Fields"], rows.collect())
            }
            (_, Value::Array(values) | Value::Set(values)) => {
                let rows = values.into_iter().map(|value| vec![cell(value)]);
                result_set(&["Result"], rows.collect())
            }
            (_, Value::Map(pairs)) => pair_result(Value::Map(pairs), "Name", "Value"),
            (_, value) => list_result(Value::Array(vec![value]), "Result"),
        };
        Ok(first(set, limit))
    }

    /// Goes on with a scan until there is enough, the key ends or it takes too long.
    async fn scan_entries(
        &self,
        command: &[String],
        limit: usize,
    ) -> Result<(QueryResultSet, bool)> {
        let (key, kind) = (argument(command, 1), name(command));
        let pattern = pattern(command)?;
        let is_pairs = kind != "SSCAN";
        let columns: &[&str] = match kind.as_str() {
            "HSCAN" => &["Field", "Value"],
            "ZSCAN" => &["Member", "Score"],
            _ => &["Member"],
        };
        let (mut cursor, mut rows, mut ended) = (0_u64, Vec::new(), false);
        for _ in 0..MAX_ROUNDS {
            let mut parts = vec![kind.clone(), key.to_owned(), cursor.to_string()];
            if let Some(pattern) = pattern {
                parts.extend(["MATCH".to_owned(), pattern.to_owned()]);
            }
            parts.extend(["COUNT".to_owned(), MAX_ENTRIES.to_string()]);
            let (next, values): (u64, Vec<Value>) = self.command_typed(&parts).await?;
            for entry in values.chunks(if is_pairs { 2 } else { 1 }) {
                rows.push(entry.iter().cloned().map(cell).collect::<Vec<_>>());
            }
            cursor = next;
            ended = cursor == 0;
            if ended || rows.len() > limit {
                break;
            }
        }
        let (set, more) = first(result_set(columns, rows), limit);
        Ok((set, more || !ended))
    }

    /// Finds keys by a part of their name or by a pattern.
    pub(super) async fn find_keys(&self, filter: &str) -> Result<Entries> {
        ensure!(filter.len() <= MAX_KEY, tr("参数过长"));
        let pattern = glob(filter);
        let nodes = self.primaries().await?;
        let (mut names, mut rounds, mut is_whole) = (Vec::new(), 0, true);
        let mut total = 0_u64;
        for node in &nodes.nodes {
            let mut connection = node.connection.clone();
            total += redis::cmd("DBSIZE")
                .query_async::<u64>(&mut connection)
                .await?;
            let mut cursor = 0_u64;
            loop {
                if rounds >= MAX_ROUNDS || names.len() >= MAX_FOUND {
                    is_whole = false;
                    break;
                }
                rounds += 1;
                let (next, batch): (u64, Vec<Vec<u8>>) = redis::cmd("SCAN")
                    .arg(cursor)
                    .arg("MATCH")
                    .arg(&pattern)
                    .arg("COUNT")
                    .arg(ROUND)
                    .query_async(&mut connection)
                    .await?;
                names.extend(
                    batch
                        .into_iter()
                        .filter_map(|key| String::from_utf8(key).ok()),
                );
                cursor = next;
                if cursor == 0 {
                    break;
                }
            }
        }
        names.sort();
        // A scan can return a key twice.
        names.dedup();
        Ok(Entries {
            names,
            total,
            is_whole,
        })
    }

    /// What a key is, without its content.
    pub(super) async fn key_facts(&self, key: &str) -> Result<Option<String>> {
        let kind = self.kind_of(key).await?;
        let length = match kind.as_str() {
            "none" => return Ok(None),
            "string" => "STRLEN",
            "hash" => "HLEN",
            "list" => "LLEN",
            "set" => "SCARD",
            "zset" => "ZCARD",
            "stream" => "XLEN",
            _ => "",
        };
        let mut facts = tf!("类型 {kind}", "type {kind}");
        if !length.is_empty() {
            let count = self.number(&[length, key]).await?;
            facts.push_str(&if kind == "string" {
                tf!("，{count} 字节", ", {count} bytes")
            } else {
                tf!("，{count} 个元素", ", {count} entries")
            });
        }
        let left = self.number(&["PTTL", key]).await?;
        facts.push_str(&if left < 0 {
            tr("，不过期").to_owned()
        } else {
            tf!("，{} 秒后过期", ", expires in {} seconds", left / 1_000)
        });
        // Some hosted servers do not offer these two.
        if let Ok(encoding) = self
            .command_typed::<String>(&["OBJECT".into(), "ENCODING".into(), key.to_owned()])
            .await
        {
            facts.push_str(&tf!("，编码 {encoding}", ", encoding {encoding}"));
        }
        if let Ok(bytes) = self.number(&["MEMORY", "USAGE", key]).await {
            facts.push_str(&tf!(
                "，约占 {bytes} 字节内存",
                ", about {bytes} bytes of memory"
            ));
        }
        Ok(Some(facts))
    }
}

fn whole(entries: i64, instead: &str) -> Result<i64> {
    ensure!(
        entries <= MAX_WHOLE,
        tf!(
            "这个键有 {entries} 个元素，不能一次读完。请用 {instead}",
            "This key has {entries} entries, which is too much for one command. Use {instead}"
        )
    );
    Ok(entries)
}

fn small(bytes: i64) -> Result<()> {
    ensure!(
        bytes <= MAX_BYTES,
        tf!(
            "结果大约有 {bytes} 字节，最多 {MAX_BYTES} 字节。请缩小范围",
            "The result has about {bytes} bytes. The limit is {MAX_BYTES}. Ask for less"
        )
    );
    Ok(())
}

fn first(mut set: QueryResultSet, limit: usize) -> (QueryResultSet, bool) {
    let more = set.rows.len() > limit;
    if more {
        set.rows = Arc::new(set.rows.iter().take(limit).cloned().collect());
    }
    (set, more)
}

#[cfg(test)]
mod tests;
