//! The commands that the agent may run. Redis has no session that refuses writes, so everything
//! that is not listed here is refused.
//!
//! That a command only reads is not enough: Redis runs one command at a time, and a command that
//! walks through a large key stops everyone else. So the list also limits how much a command can
//! ask for, and [`RedisDriver::read_command`] reads the entries of a key in small steps until it
//! has enough. The average size of the entries says nothing about the largest one.
//! `docs/research/spike-nosql-reading.md` has the measurements.
use std::collections::HashSet;

use anyhow::{Context, Result, bail, ensure};
use redis::Value;
use serde_json::json;

use super::driver::{RedisDriver, parse_commands, result_set, value_cell};
use crate::{
    db::{Entries, QueryResultSet, Rest, value::DbValue},
    engine::ReadCommands,
    i18n::{tf, tr},
};

/// The most entries of a key that one command can ask for.
const MAX_ENTRIES: i64 = 100;
/// The most fields or members that a command can name.
const MAX_NAMED: usize = 51;
/// Reading ends when the entries together have more bytes.
const MAX_BYTES: i64 = 1024 * 1024;
/// How many entries one step reads. The bytes are counted after each step.
const STEP: i64 = 10;
/// Old servers need exponential time for a pattern with many of them.
const MAX_STARS: usize = 4;
const MAX_PATTERN: usize = 128;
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
             ZRANK、ZCOUNT、ZCARD、ZSCAN；XRANGE、XREVRANGE、XLEN、XINFO \
             GROUPS；GEOPOS、GEODIST。范围最多 100 个元素，例如 LRANGE key 0 99；XRANGE 必须有 \
             COUNT。大的键只返回前一部分。HSCAN、SSCAN 和 ZSCAN 的游标只能是 \
             0，应用会自动继续，可以用 MATCH 筛选。模式最多 128 个字符和 4 个 \
             *。键名中的控制字符写成 \\xHH。",
        )
    }
}

/// Reads the one command in the script, if it is allowed.
fn one(script: &str) -> Result<Vec<String>> {
    let mut commands = parse_commands(script)?;
    let command = commands.pop().context(tr("请写一条 Redis 命令"))?;
    ensure!(commands.is_empty(), tr("每次只能执行一条命令"));
    // The names of keys are shown as JSON, which has escapes that Redis does not know. It would
    // look for another key without saying so.
    ensure!(!script.contains("\\u"), tr("请把 \\u 写成 \\xHH"));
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
        "XINFO" => subcommand(command, &["GROUPS"]),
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
            pattern(command)?.map_or(Ok(()), |pattern| cheap(pattern).map(|_| ()))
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
fn glob(filter: &str) -> Result<String> {
    if filter.contains(['*', '?', '[']) {
        cheap(filter)
    } else {
        cheap(&format!("*{}*", filter.replace('\\', "\\\\")))
    }
}

/// A pattern that no server needs long for.
fn cheap(pattern: &str) -> Result<String> {
    let mut short = String::with_capacity(pattern.len());
    for sign in pattern.chars() {
        // Two stars mean the same as one.
        if sign != '*' || !short.ends_with('*') {
            short.push(sign);
        }
    }
    ensure!(
        short.len() <= MAX_PATTERN && short.matches('*').count() <= MAX_STARS,
        tf!(
            "模式最多 {MAX_PATTERN} 个字符和 {MAX_STARS} 个 *",
            "A pattern can have up to {MAX_PATTERN} characters and {MAX_STARS} *"
        )
    );
    Ok(short)
}

/// How many bytes of data are in a reply.
fn bytes(value: &Value) -> i64 {
    match value {
        Value::BulkString(text) => i64::try_from(text.len()).unwrap_or(i64::MAX),
        Value::Array(values) | Value::Set(values) => values.iter().map(bytes).sum(),
        Value::Map(pairs) => pairs.iter().map(|(a, b)| bytes(a) + bytes(b)).sum(),
        _ => 8,
    }
}

/// The id of a stream entry next to this one.
fn neighbor(id: &str, forward: bool) -> Option<String> {
    let (time, number) = id.split_once('-')?;
    let (time, number) = (time.parse::<u64>().ok()?, number.parse::<u64>().ok()?);
    let (time, number) = match (forward, number.checked_add(1), number.checked_sub(1)) {
        (true, Some(next), _) => (time, next),
        (true, None, _) => (time.checked_add(1)?, 0),
        (false, _, Some(last)) => (time, last),
        (false, _, None) => (time.checked_sub(1)?, u64::MAX),
    };
    Some(format!("{time}-{number}"))
}

/// Rows that are read in steps.
struct Rows {
    columns: &'static [&'static str],
    rows: Vec<Vec<DbValue>>,
    bytes: i64,
    limit: usize,
}

impl Rows {
    fn new(columns: &'static [&'static str], limit: usize) -> Self {
        Self {
            columns,
            rows: Vec::new(),
            bytes: 0,
            limit,
        }
    }

    fn push(&mut self, entry: Vec<Value>) {
        self.bytes += entry.iter().map(bytes).sum::<i64>();
        self.rows.push(entry.into_iter().map(cell).collect());
    }

    /// One more than asked for shows that there are more.
    fn is_enough(&self) -> bool {
        self.rows.len() > self.limit || self.bytes > MAX_BYTES
    }

    fn finish(mut self, rest: Rest) -> (QueryResultSet, Rest) {
        let more = self.rows.len() > self.limit;
        self.rows.truncate(self.limit);
        let rest = if more { Rest::Rows } else { rest };
        (result_set(self.columns, self.rows), rest)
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

    /// Refuses a value that is too large. The server knows the size of these exactly.
    async fn check_size(&self, command: &[String]) -> Result<()> {
        let key = argument(command, 1);
        let mut bytes = 0_i64;
        match name(command).as_str() {
            "GET" => bytes = self.number(&["STRLEN", key]).await?,
            "HGET" | "HMGET" => {
                for field in command.iter().skip(2) {
                    let more = self.number(&["HSTRLEN", key, field]).await?;
                    bytes = bytes.saturating_add(more);
                }
            }
            _ => {}
        }
        ensure!(
            bytes <= MAX_BYTES,
            tf!(
                "内容有 {bytes} 字节，最多 {MAX_BYTES} 字节。请用 GETRANGE 或更少的字段读取一部分",
                "The content has {bytes} bytes. The limit is {MAX_BYTES}. Read a part of it with \
                 GETRANGE or with fewer fields"
            )
        );
        Ok(())
    }

    async fn kind_of(&self, key: &str) -> Result<String> {
        self.command_typed(&["TYPE".to_owned(), key.to_owned()])
            .await
    }

    /// Runs one command from the list and returns its first rows and what is left out.
    pub(super) async fn read_command(
        &self,
        script: &str,
        limit: usize,
    ) -> Result<(QueryResultSet, Rest)> {
        let command = one(script)?;
        let key = argument(&command, 1);
        match name(&command).as_str() {
            "HGETALL" => return self.scan("HSCAN", key, None, &[0, 1], limit).await,
            "HKEYS" => return self.scan("HSCAN", key, None, &[0], limit).await,
            "HVALS" => return self.scan("HSCAN", key, None, &[1], limit).await,
            "SMEMBERS" => return self.scan("SSCAN", key, None, &[0], limit).await,
            "SSCAN" => {
                let found = pattern(&command)?.map(cheap).transpose()?;
                return self.scan("SSCAN", key, found, &[0], limit).await;
            }
            scan @ ("HSCAN" | "ZSCAN") => {
                let found = pattern(&command)?.map(cheap).transpose()?;
                return self.scan(scan, key, found, &[0, 1], limit).await;
            }
            "LRANGE" | "ZRANGE" | "ZREVRANGE" => return self.range(&command, limit).await,
            "XRANGE" | "XREVRANGE" => return self.stream(&command, limit).await,
            "DBSIZE" => {
                let total = i64::try_from(self.count_keys().await?)?;
                let set = result_set(&["Result"], vec![vec![DbValue::Int(total)]]);
                return Ok((set, Rest::Nothing));
            }
            _ => {}
        }
        self.check_size(&command).await?;
        let mut rows = Rows::new(&["Result"], limit);
        match self.command_typed::<Value>(&command).await? {
            Value::Array(values) | Value::Set(values) => {
                values.into_iter().for_each(|value| rows.push(vec![value]));
            }
            value => rows.push(vec![value]),
        }
        Ok(rows.finish(Rest::Nothing))
    }

    /// Reads a part of a list or a sorted set.
    async fn range(&self, command: &[String], limit: usize) -> Result<(QueryResultSet, Rest)> {
        span(command, MAX_ENTRIES)?;
        let (mut start, stop) = (integer(command, 2)?, integer(command, 3)?);
        let mut options = command.iter().skip(4);
        let has_scores = options.any(|option| option.eq_ignore_ascii_case("WITHSCORES"));
        let columns: &[&str] = if has_scores {
            &["Member", "Score"]
        } else {
            &["Result"]
        };
        let mut rows = Rows::new(columns, limit);
        while start <= stop {
            let end = stop.min(start + STEP - 1);
            let mut step = command.to_vec();
            step.splice(2..4, [start.to_string(), end.to_string()]);
            let values: Vec<Value> = self.command_typed(&step).await?;
            for entry in values.chunks(columns.len()) {
                rows.push(entry.to_vec());
            }
            start = end + 1;
            if rows.is_enough() {
                let rest = if start <= stop {
                    Rest::Rows
                } else {
                    Rest::Nothing
                };
                return Ok(rows.finish(rest));
            }
        }
        Ok(rows.finish(Rest::Nothing))
    }

    /// Reads a part of a stream.
    async fn stream(&self, command: &[String], limit: usize) -> Result<(QueryResultSet, Rest)> {
        let is_forward = name(command) == "XRANGE";
        let mut left = integer(command, 5)?;
        let mut from = argument(command, 2).to_owned();
        let mut rows = Rows::new(&["ID", "Fields"], limit);
        while left > 0 {
            let count = left.min(STEP);
            let mut step = command.to_vec();
            step.splice(2..3, [from.clone()]);
            step.splice(5..6, [count.to_string()]);
            let entries: Vec<(String, Value)> = self.command_typed(&step).await?;
            let last = entries.last().map(|(id, _)| id.clone());
            let is_end = i64::try_from(entries.len())? < count;
            for (id, fields) in entries {
                rows.push(vec![Value::BulkString(id.into_bytes()), fields]);
            }
            left -= count;
            let next = last.and_then(|last| neighbor(&last, is_forward));
            let Some(next) = next.filter(|_| !is_end) else {
                break;
            };
            if rows.is_enough() {
                return Ok(rows.finish(if left > 0 { Rest::Rows } else { Rest::Nothing }));
            }
            from = next;
        }
        Ok(rows.finish(Rest::Nothing))
    }

    /// Goes through a hash or a set until there is enough, it ends or it takes too long.
    /// `kept` has the parts of an entry that the answer shows.
    async fn scan(
        &self,
        scan: &str,
        key: &str,
        pattern: Option<String>,
        kept: &[usize],
        limit: usize,
    ) -> Result<(QueryResultSet, Rest)> {
        let parts = if scan == "SSCAN" { 1 } else { 2 };
        let columns: &'static [&'static str] = match (scan, kept) {
            ("ZSCAN", _) => &["Member", "Score"],
            ("SSCAN", _) => &["Member"],
            (_, [0]) => &["Field"],
            (_, [1]) => &["Value"],
            _ => &["Field", "Value"],
        };
        let mut rows = Rows::new(columns, limit);
        // The server can return an entry twice while the key grows.
        let mut seen = HashSet::new();
        let (mut cursor, mut count) = (0_u64, STEP);
        for _ in 0..MAX_ROUNDS {
            let mut step = vec![scan.to_owned(), key.to_owned(), cursor.to_string()];
            if let Some(pattern) = &pattern {
                step.extend(["MATCH".to_owned(), pattern.clone()]);
            }
            step.extend(["COUNT".to_owned(), count.to_string()]);
            let (next, values): (u64, Vec<Value>) = self.command_typed(&step).await?;
            for entry in values.chunks(parts) {
                let is_new = entry.first().is_some_and(|name| {
                    let name = match name {
                        Value::BulkString(name) => name.clone(),
                        other => format!("{other:?}").into_bytes(),
                    };
                    seen.insert(name)
                });
                if is_new {
                    rows.push(
                        kept.iter()
                            .filter_map(|part| entry.get(*part).cloned())
                            .collect(),
                    );
                }
            }
            cursor = next;
            if cursor == 0 {
                return Ok(rows.finish(Rest::Nothing));
            }
            if rows.is_enough() {
                return Ok(rows.finish(Rest::Rows));
            }
            count = (count * 2).min(MAX_ENTRIES);
        }
        let rest = if pattern.is_some() {
            Rest::Unknown
        } else {
            Rest::Rows
        };
        Ok(rows.finish(rest))
    }

    /// The keys of all nodes. One node of a cluster only knows its own.
    async fn count_keys(&self) -> Result<u64> {
        let mut total = 0_u64;
        for node in &self.primaries().await?.nodes {
            let mut connection = node.connection.clone();
            total += redis::cmd("DBSIZE")
                .query_async::<u64>(&mut connection)
                .await?;
        }
        Ok(total)
    }

    /// Finds keys by a part of their name or by a pattern.
    pub(super) async fn find_keys(&self, filter: &str) -> Result<Entries> {
        ensure!(filter.len() <= MAX_KEY, tr("参数过长"));
        let pattern = glob(filter)?;
        let total = self.count_keys().await?;
        let mut unreadable = 0;
        let nodes = self.primaries().await?;
        let (mut names, mut rounds, mut is_whole) = (Vec::new(), 0, true);
        for node in &nodes.nodes {
            let mut connection = node.connection.clone();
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
                for key in batch {
                    match String::from_utf8(key) {
                        Ok(name) => names.push(name),
                        Err(_) => unreadable += 1,
                    }
                }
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
            unreadable,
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

#[cfg(test)]
mod tests;
