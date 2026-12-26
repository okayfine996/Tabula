//! Keep stateful commands on one private connection for the lifetime of
//! the editor batch. In particular SELECT, MULTI, AUTH, WATCH and CLIENT
//! must never affect the object tree, table pages or a different editor.
use std::time::Instant;

use anyhow::ensure;

use super::*;
use crate::i18n::tr;

fn verb(parts: &[String]) -> String {
    parts
        .first()
        .map_or_else(String::new, |s| s.to_ascii_uppercase())
}

/// This hint avoids routing the common case through a wrong primary.
/// Module commands and custom key layouts can still be resolved by MOVED.
fn first_key(parts: &[String]) -> Option<&[u8]> {
    let index = match verb(parts).as_str() {
        "PING" | "ECHO" | "INFO" | "CONFIG" | "SCAN" | "KEYS" | "CLIENT" | "HELLO" | "ACL"
        | "COMMAND" | "DEBUG" | "PUBSUB" | "PUBLISH" | "SELECT" | "AUTH" | "SLOWLOG"
        | "CLUSTER" | "SENTINEL" | "SCRIPT" | "FUNCTION" | "TIME" | "WAIT" | "WAITAOF"
        | "REPLICAOF" | "SLAVEOF" | "SWAPDB" | "FLUSHDB" | "FLUSHALL" | "MODULE" | "LATENCY"
        | "SAVE" | "BGSAVE" | "DBSIZE" => return None,
        "MEMORY" | "OBJECT" | "XGROUP" | "XINFO" | "LMPOP" | "ZMPOP" | "ZINTER" | "ZUNION"
        | "ZDIFF" | "SINTERCARD" | "ZINTERCARD" => 2,
        "EVAL" | "EVALSHA" | "EVAL_RO" | "EVALSHA_RO" | "FCALL" | "FCALL_RO" | "BLMPOP"
        | "BZMPOP" => 3,
        "XREAD" | "XREADGROUP" => {
            parts
                .iter()
                .position(|s| s.eq_ignore_ascii_case("streams"))?
                + 1
        }
        _ => 1,
    };
    parts.get(index).map(|s| s.as_bytes())
}
fn isolated(parts: &[String]) -> bool {
    matches!(
        verb(parts).as_str(),
        "CLIENT"
            | "RESET"
            | "AUTH"
            | "HELLO"
            | "SELECT"
            | "MULTI"
            | "WATCH"
            | "UNWATCH"
            | "DISCARD"
            | "EXEC"
            | "READONLY"
            | "READWRITE"
            | "ASKING"
            | "BLPOP"
            | "BRPOP"
            | "BRPOPLPUSH"
            | "BLMOVE"
            | "BZPOPMIN"
            | "BZPOPMAX"
            | "BLMPOP"
            | "BZMPOP"
            | "XREAD"
            | "XREADGROUP"
            | "WAIT"
            | "WAITAOF"
            | "QUIT"
    )
}

fn sensitive(parts: &[String]) -> bool {
    let command = verb(parts);
    matches!(
        command.as_str(),
        "HELLO" | "AUTH" | "ACL" | "MIGRATE" | "SENTINEL"
    ) || (command == "CONFIG" && parts.get(1).is_some_and(|v| v.eq_ignore_ascii_case("SET")))
}

/// Avoid saving the rest of a credential-bearing batch with its history
/// entry either. Error messages can contain fragments of the command.
pub fn contains_credentials(input: &str) -> bool {
    parse_commands(input).map_or(true, |commands| commands.iter().any(|p| sensitive(p)))
}

/// A query tab can survive connection switches. Check command heads without
/// making arbitrary SQL (including incomplete quotes) pass a Redis parser.
pub fn draft_has_credentials(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim_start();
        if line.starts_with('#') {
            return false;
        }
        let Some(head) = line.split_ascii_whitespace().next() else {
            return false;
        };
        let Ok(parts) = tokenize_command(head) else {
            return false;
        };
        if !matches!(
            verb(&parts).as_str(),
            "AUTH" | "HELLO" | "MIGRATE" | "SENTINEL" | "ACL" | "CONFIG"
        ) {
            return false;
        }
        tokenize_command(line).map_or(true, |parts| sensitive(&parts))
    })
}

#[test]
fn drafts_omit_authentication_even_when_incomplete() {
    assert!(draft_has_credentials("PING\n 'AUTH' demo 'partial"));
    assert!(draft_has_credentials("CONFIG SET requirepass secret"));
    assert!(draft_has_credentials("HELLO 3 AUTH user password"));
    assert!(!draft_has_credentials("SELECT 'AUTH hello',\n'partial"));
    assert!(!draft_has_credentials("CONFIG GET timeout"));
}

impl RedisDriver {
    fn trace(&self, parts: &[String], start: Instant, err: Option<&redis::RedisError>) {
        if let Some(logger) = &self.logger {
            let command = verb(parts);
            let line = if sensitive(parts) {
                format!("{command} …")
            } else {
                parts.join(" ")
            };
            logger.record(
                &line,
                start.elapsed().as_millis() as u64,
                0,
                err.map(|e| {
                    if sensitive(parts) {
                        tr("命令执行失败").into()
                    } else {
                        e.to_string()
                    }
                }),
            );
        }
    }

    pub(in crate::engine::redis) async fn command_typed<T: redis::FromRedisValue>(
        &self,
        parts: &[String],
    ) -> Result<T> {
        let name = parts.first().context("Redis command is empty")?;
        let nodes = self.primaries().await?;
        let node = if self.is_cluster() {
            first_key(parts).map_or_else(|| nodes.primary(), |key| nodes.for_key(key))
        } else {
            nodes.primary()
        };
        let mut conn = node.connection.clone();
        let start = Instant::now();
        let mut command = redis::cmd(name);
        command.arg(&parts[1..]);
        let mut result = command.query_async::<T>(&mut conn).await;
        if let Err(e) = &result {
            // Only retry definitive redirections. An I/O error may have
            // occurred after the write reached the server.
            if self.is_cluster()
                && e.code() == Some("MOVED")
                && let Some((_, slot)) = e.redirect_node()
            {
                let fresh = self.topology.current(true).await?;
                let mut conn = fresh.by_slot(slot).connection.clone();
                result = command.query_async(&mut conn).await;
            } else if matches!(self.topology.mode, Mode::Sentinel { .. })
                && e.code() == Some("READONLY")
            {
                let fresh = self.topology.current(true).await?;
                let mut conn = fresh.primary().connection.clone();
                result = command.query_async(&mut conn).await;
            }
        }
        self.trace(parts, start, result.as_ref().err());
        result.context(tr("执行 Redis 命令"))
    }

    pub(super) async fn execute_batch(
        &self,
        commands: &[Vec<String>],
    ) -> Result<Vec<QueryResultSet>> {
        for parts in commands {
            let name = verb(parts);
            ensure!(
                !matches!(
                    name.as_str(),
                    "SUBSCRIBE"
                        | "PSUBSCRIBE"
                        | "SSUBSCRIBE"
                        | "UNSUBSCRIBE"
                        | "PUNSUBSCRIBE"
                        | "SUNSUBSCRIBE"
                ),
                tr("订阅需要独立会话，请使用工具中的「发布与订阅」")
            );
            ensure!(
                !matches!(name.as_str(), "MONITOR" | "SYNC" | "PSYNC" | "REPLCONF")
                    && !(name == "CLIENT"
                        && parts
                            .get(1)
                            .is_some_and(|v| v.eq_ignore_ascii_case("reply"))),
                tr("查询窗口不支持持续流或关闭回复模式")
            );
        }
        let mut dedicated = if commands.iter().any(|parts| isolated(parts)) {
            let nodes = self.primaries().await?;
            let key = commands.iter().find_map(|c| first_key(c));
            let node = key.map_or_else(|| nodes.primary(), |key| nodes.for_key(key));
            Some(node.client.get_multiplexed_async_connection().await?)
        } else {
            None
        };
        let mut results = Vec::with_capacity(commands.len());
        for (i, parts) in commands.iter().enumerate() {
            let result = if let Some(c) = dedicated.as_mut() {
                let start = Instant::now();
                let value = redis::cmd(&parts[0]).arg(&parts[1..]).query_async(c).await;
                self.trace(parts, start, value.as_ref().err());
                value.context(tr("执行 Redis 会话命令"))
            } else {
                self.command(parts).await
            };
            results.push(crate::db::batch_step(
                result.and_then(|v| Self::convert_result(parts, v)),
                i,
                commands.len(),
            )?);
        }
        Ok(results)
    }
}
