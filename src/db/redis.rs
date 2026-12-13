use super::{
    Column, DatabaseDriver, PageQueryRequest, QueryResultSet, ServerInfo,
    schema::{TableColumn, TableSchema},
    value::DbValue,
};
use crate::{config::connection::ConnectionConfig, state::RawQueryLogger};
use anyhow::{Context, Result};
use async_trait::async_trait;
use redis::{ClientTlsConfig, TlsCertificates, Value, aio::ConnectionManager};
use std::{collections::BTreeSet, sync::Arc};

const MAX_CATALOG_KEYS: usize = 5_000;

pub struct RedisDriver {
    connection: ConnectionManager,
    database: u8,
    _ssh_tunnel: Option<Arc<super::ssh_tunnel::SshTunnel>>,
    logger: Option<RawQueryLogger>,
}

impl RedisDriver {
    pub async fn connect(config: &ConnectionConfig, password: Option<&str>) -> Result<Self> {
        let host = config.host.as_deref().context("missing Redis host")?;
        let database = config
            .database
            .as_deref()
            .unwrap_or("0")
            .parse::<u8>()
            .context("Redis database must be an integer from 0 to 255")?;
        let secure = matches!(
            config.ssl_mode.to_ascii_lowercase().as_str(),
            "require"
                | "required"
                | "verify-ca"
                | "verify_ca"
                | "verify-full"
                | "verify_identity"
                | "no-verify"
                | "insecure"
        );
        let insecure = matches!(
            config.ssl_mode.to_ascii_lowercase().as_str(),
            "no-verify" | "insecure"
        );
        if (config.ssl_ca.is_some() || config.ssl_cert.is_some() || config.ssl_key.is_some())
            && !secure
        {
            anyhow::bail!("Redis custom TLS certificates require TLS mode");
        }
        if config.ssl_cert.is_some() != config.ssl_key.is_some() {
            anyhow::bail!("Redis mutual TLS requires both a client certificate and private key");
        }
        let ssh_tunnel = if let Some(ssh) = &config.ssh_tunnel {
            Some(Arc::new(
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    super::ssh_tunnel::SshTunnel::open(
                        ssh,
                        &config.id,
                        host,
                        config.port.unwrap_or(6379),
                    ),
                )
                .await
                .context("SSH tunnel connection timed out after 5 seconds")??,
            ))
        } else {
            None
        };
        let scheme = if secure { "rediss" } else { "redis" };
        let mut url =
            url::Url::parse(&format!("{scheme}://localhost/")).context("create Redis URL")?;
        if insecure {
            url.set_fragment(Some("insecure"));
        }
        let target_host = if ssh_tunnel.is_some() {
            "127.0.0.1"
        } else {
            host
        };
        url.set_host(Some(target_host))
            .context("invalid Redis host")?;
        let port = ssh_tunnel
            .as_ref()
            .map(|tunnel| tunnel.local_addr().port())
            .unwrap_or(config.port.unwrap_or(6379));
        url.set_port(Some(port))
            .map_err(|_| anyhow::anyhow!("invalid Redis port for this host"))?;
        if let Some(username) = config.username.as_deref().filter(|value| !value.is_empty()) {
            url.set_username(username)
                .map_err(|_| anyhow::anyhow!("invalid Redis username"))?;
        }
        if let Some(password) = password.filter(|value| !value.is_empty()) {
            url.set_password(Some(password))
                .map_err(|_| anyhow::anyhow!("invalid Redis password"))?;
        }
        url.set_path(&database.to_string());
        let custom_tls =
            config.ssl_ca.is_some() || config.ssl_cert.is_some() || config.ssl_key.is_some();
        let client = if secure && (custom_tls || ssh_tunnel.is_some()) {
            let root_cert = config
                .ssl_ca
                .as_ref()
                .map(std::fs::read)
                .transpose()
                .context("read Redis TLS CA certificate")?;
            let client_tls = match (&config.ssl_cert, &config.ssl_key) {
                (Some(cert_path), Some(key_path)) => Some(ClientTlsConfig {
                    client_cert: std::fs::read(cert_path)
                        .context("read Redis TLS client certificate")?,
                    client_key: std::fs::read(key_path).context("read Redis TLS client key")?,
                }),
                _ => None,
            };
            let certificates = TlsCertificates {
                client_tls,
                root_cert,
            };
            if ssh_tunnel.is_some() {
                redis::Client::build_with_tls_server_name(url.as_str(), certificates, host)
                    .context("configure Redis TLS with the remote server name")?
            } else {
                redis::Client::build_with_tls(url.as_str(), certificates)
                    .context("configure Redis TLS certificates")?
            }
        } else {
            redis::Client::open(url.as_str()).context("parse Redis connection URL")?
        };
        let connection = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            ConnectionManager::new(client),
        )
        .await
        .context("Redis connection timed out after 5 seconds")??;
        Ok(Self {
            connection,
            database,
            _ssh_tunnel: ssh_tunnel,
            logger: None,
        })
    }

    pub fn with_query_logger(mut self, logger: RawQueryLogger) -> Self {
        self.logger = Some(logger);
        self
    }

    async fn command_typed<T: redis::FromRedisValue>(&self, parts: &[String]) -> Result<T> {
        let Some(name) = parts.first() else {
            anyhow::bail!("Redis command is empty");
        };
        let mut connection = self.connection.clone();
        let started = std::time::Instant::now();
        let mut command = redis::cmd(name);
        command.arg(&parts[1..]);
        let result = command.query_async(&mut connection).await;
        if let Some(logger) = &self.logger {
            logger.record(
                &parts.join(" "),
                started.elapsed().as_millis() as u64,
                0,
                result.as_ref().err().map(ToString::to_string),
            );
        }
        result.context("execute Redis command")
    }

    async fn command(&self, parts: &[String]) -> Result<Value> {
        self.command_typed(parts).await
    }

    async fn key_type(&self, key: &str) -> Result<String> {
        let value = self.command(&["TYPE".into(), key.to_owned()]).await?;
        Ok(value_text(value))
    }

    async fn scan_pairs(
        &self,
        command: &str,
        key: &str,
        cursor: u64,
        count: u32,
    ) -> Result<(u64, Vec<(String, String)>)> {
        let parts = vec![
            command.to_owned(),
            key.to_owned(),
            cursor.to_string(),
            "COUNT".into(),
            count.to_string(),
        ];
        let value = self.command(&parts).await?;
        let Value::Array(mut response) = value else {
            anyhow::bail!("Unexpected Redis {command} response")
        };
        if response.len() != 2 {
            anyhow::bail!("Unexpected Redis {command} response")
        }
        let items = response.pop().unwrap_or(Value::Nil);
        let next = value_text(response.pop().unwrap_or(Value::Nil))
            .parse::<u64>()
            .context("parse Redis scan cursor")?;
        let values = match items {
            Value::Array(values) => values,
            _ => Vec::new(),
        };
        let pairs = values
            .chunks_exact(2)
            .map(|pair| (value_text(pair[0].clone()), value_text(pair[1].clone())))
            .collect();
        Ok((next, pairs))
    }

    async fn scan_keys(&self) -> Result<Vec<String>> {
        let mut cursor = 0_u64;
        let mut keys = BTreeSet::new();
        loop {
            let parts = vec![
                "SCAN".into(),
                cursor.to_string(),
                "COUNT".into(),
                "500".into(),
            ];
            let (next, batch): (u64, Vec<String>) = self
                .command_typed(&parts)
                .await
                .context("scan Redis keys")?;
            keys.extend(batch);
            if next == 0 || keys.len() >= MAX_CATALOG_KEYS {
                break;
            }
            cursor = next;
        }
        Ok(keys.into_iter().take(MAX_CATALOG_KEYS).collect())
    }

    async fn execute_command(&self, parts: &[String]) -> Result<QueryResultSet> {
        let command = parts[0].to_ascii_uppercase();
        let value = self.command(parts).await?;
        match command.as_str() {
            "HGETALL" => Ok(pair_result(value, "Field", "Value")),
            "LRANGE" | "SMEMBERS" | "ZRANGE" | "ZREVRANGE" | "KEYS" | "SCAN" => {
                Ok(list_result(value, &command))
            }
            _ => Ok(scalar_result(value)),
        }
    }
}

pub fn parse_commands(input: &str) -> Result<Vec<Vec<String>>> {
    input
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(tokenize_command)
        .filter_map(|result| match result {
            Ok(parts) if parts.is_empty() => None,
            other => Some(other),
        })
        .collect()
}

fn tokenize_command(line: &str) -> Result<Vec<String>> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut escaped = false;
    for character in line.chars() {
        if escaped {
            current.push(character);
            escaped = false;
            continue;
        }
        if character == '\\' {
            escaped = true;
            continue;
        }
        if let Some(delimiter) = quote {
            if character == delimiter {
                quote = None;
            } else {
                current.push(character);
            }
            continue;
        }
        if matches!(character, '\'' | '"') {
            quote = Some(character);
        } else if character.is_whitespace() {
            if !current.is_empty() {
                parts.push(std::mem::take(&mut current));
            }
        } else {
            current.push(character);
        }
    }
    if escaped {
        current.push('\\');
    }
    if quote.is_some() {
        anyhow::bail!("Redis command contains an unclosed quote");
    }
    if !current.is_empty() {
        parts.push(current);
    }
    Ok(parts)
}

pub fn is_write_command(parts: &[String]) -> bool {
    let command = parts
        .first()
        .map(|value| value.to_ascii_uppercase())
        .unwrap_or_default();
    let subcommand = parts
        .get(1)
        .map(|value| value.to_ascii_uppercase())
        .unwrap_or_default();
    !matches!(
        command.as_str(),
        "PING"
            | "ECHO"
            | "INFO"
            | "DBSIZE"
            | "TIME"
            | "ROLE"
            | "LASTSAVE"
            | "TYPE"
            | "TTL"
            | "PTTL"
            | "EXISTS"
            | "DUMP"
            | "OBJECT"
            | "GET"
            | "MGET"
            | "STRLEN"
            | "GETRANGE"
            | "GETBIT"
            | "BITCOUNT"
            | "BITPOS"
            | "HGET"
            | "HMGET"
            | "HGETALL"
            | "HKEYS"
            | "HVALS"
            | "HLEN"
            | "HEXISTS"
            | "LRANGE"
            | "LLEN"
            | "LINDEX"
            | "LPOS"
            | "SCARD"
            | "SISMEMBER"
            | "SMISMEMBER"
            | "SMEMBERS"
            | "SRANDMEMBER"
            | "ZRANGE"
            | "ZREVRANGE"
            | "ZRANGEBYSCORE"
            | "ZREVRANGEBYSCORE"
            | "ZRANK"
            | "ZREVRANK"
            | "ZSCORE"
            | "ZMSCORE"
            | "ZCARD"
            | "ZCOUNT"
            | "ZLEXCOUNT"
            | "SCAN"
            | "HSCAN"
            | "SSCAN"
            | "ZSCAN"
            | "XINFO"
            | "XRANGE"
            | "XREVRANGE"
            | "XLEN"
            | "COMMAND"
    ) && !(command == "MEMORY" && subcommand == "USAGE")
}

pub fn is_unsafe_command(parts: &[String]) -> bool {
    let command = parts.first().map(|value| value.to_ascii_uppercase());
    let subcommand = parts.get(1).map(|value| value.to_ascii_uppercase());
    matches!(
        command.as_deref(),
        Some(
            "FLUSHDB"
                | "FLUSHALL"
                | "DEL"
                | "UNLINK"
                | "SHUTDOWN"
                | "SWAPDB"
                | "MIGRATE"
                | "RENAME"
                | "RESTORE"
                | "EVAL"
                | "EVALSHA"
                | "FCALL"
                | "REPLICAOF"
                | "SLAVEOF"
        )
    ) || matches!(
        (command.as_deref(), subcommand.as_deref()),
        (Some("CONFIG"), Some("SET"))
            | (Some("CONFIG"), Some("REWRITE"))
            | (Some("SCRIPT"), Some("FLUSH"))
            | (Some("SCRIPT"), Some("KILL"))
            | (Some("FUNCTION"), Some("FLUSH"))
            | (Some("FUNCTION"), Some("DELETE"))
            | (Some("FUNCTION"), Some("LOAD"))
            | (Some("FUNCTION"), Some("RESTORE"))
            | (Some("MODULE"), Some("LOAD"))
            | (Some("MODULE"), Some("UNLOAD"))
            | (Some("ACL"), Some("SETUSER"))
            | (Some("ACL"), Some("DELUSER"))
            | (Some("ACL"), Some("LOAD"))
            | (Some("ACL"), Some("SAVE"))
    )
}

fn value_text(value: Value) -> String {
    match value {
        Value::Nil => String::new(),
        Value::Int(value) => value.to_string(),
        Value::BulkString(value) => String::from_utf8_lossy(&value).into_owned(),
        Value::SimpleString(value) | Value::VerbatimString { text: value, .. } => value,
        Value::Okay => "OK".into(),
        Value::Double(value) => value.to_string(),
        Value::Boolean(value) => value.to_string(),
        value => format!("{value:?}"),
    }
}

fn value_cell(value: Value) -> DbValue {
    match value {
        Value::Nil => DbValue::Null,
        Value::Int(value) => DbValue::Int(value),
        Value::BulkString(value) => match String::from_utf8(value.clone()) {
            Ok(value) => DbValue::Text(value),
            Err(_) => DbValue::Bytes(value),
        },
        Value::SimpleString(value) | Value::VerbatimString { text: value, .. } => {
            DbValue::Text(value)
        }
        Value::Okay => DbValue::Text("OK".into()),
        Value::Double(value) => DbValue::Float(value),
        Value::Boolean(value) => DbValue::Bool(value),
        value => DbValue::Json(format!("{value:?}")),
    }
}

fn result_set(columns: &[&str], rows: Vec<Vec<DbValue>>) -> QueryResultSet {
    QueryResultSet {
        columns: columns
            .iter()
            .map(|name| Column {
                name: (*name).into(),
            })
            .collect(),
        affected_rows: rows.len() as u64,
        rows: Arc::new(rows),
    }
}

fn scalar_result(value: Value) -> QueryResultSet {
    if let Value::Array(values) = value {
        return list_result(Value::Array(values), "Result");
    }
    result_set(&["Result"], vec![vec![value_cell(value)]])
}

fn list_result(value: Value, title: &str) -> QueryResultSet {
    let values = match value {
        Value::Array(values) | Value::Set(values) => values,
        Value::Nil => Vec::new(),
        value => vec![value],
    };
    result_set(
        &[title],
        values
            .into_iter()
            .map(|value| vec![value_cell(value)])
            .collect(),
    )
}

fn pair_result(value: Value, left: &str, right: &str) -> QueryResultSet {
    let pairs = match value {
        Value::Map(pairs) => pairs,
        Value::Array(items) => items
            .chunks_exact(2)
            .map(|pair| (pair[0].clone(), pair[1].clone()))
            .collect(),
        _ => Vec::new(),
    };
    result_set(
        &[left, right],
        pairs
            .into_iter()
            .map(|(key, value)| vec![value_cell(key), value_cell(value)])
            .collect(),
    )
}

#[async_trait]
impl DatabaseDriver for RedisDriver {
    async fn ping(&self) -> Result<ServerInfo> {
        let ping = self.command(&["PING".into()]).await?;
        let info = self.command(&["INFO".into(), "server".into()]).await.ok();
        let version = info
            .map(value_text)
            .unwrap_or_default()
            .lines()
            .find_map(|line| {
                line.strip_prefix("redis_version:")
                    .or_else(|| line.strip_prefix("valkey_version:"))
            })
            .unwrap_or("unknown")
            .to_owned();
        if value_text(ping) != "PONG" {
            anyhow::bail!("Redis did not return PONG");
        }
        Ok(ServerInfo { version })
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        if let Ok(info) = self.command(&["INFO".into(), "cluster".into()]).await {
            if value_text(info)
                .lines()
                .any(|line| line.trim() == "cluster_enabled:1")
            {
                return Ok(vec!["0".into()]);
            }
        }
        let value = self
            .command(&["CONFIG".into(), "GET".into(), "databases".into()])
            .await;
        let count = match value {
            Ok(Value::Array(items)) => items
                .get(1)
                .map(|value| value_text(value.clone()))
                .and_then(|value| value.parse::<u16>().ok())
                .unwrap_or(16),
            _ => 16,
        }
        .clamp(1, 256);
        Ok((0..count).map(|database| database.to_string()).collect())
    }

    async fn current_schema(&self) -> Result<Option<String>> {
        Ok(Some(self.database.to_string()))
    }

    async fn list_tables(&self, _database: &str) -> Result<Vec<String>> {
        self.scan_keys().await
    }

    async fn describe_table(&self, _database: &str, key: &str) -> Result<TableSchema> {
        let key_type = self.key_type(key).await?;
        let ttl: i64 = self
            .command_typed(&["PTTL".into(), key.into()])
            .await
            .context("read Redis key expiration")?;
        let column_names: Vec<String> = match key_type.as_str() {
            "string" => vec!["value".into()],
            "hash" => vec!["field".into(), "value".into()],
            "list" => vec!["index".into(), "value".into()],
            "set" => vec!["member".into()],
            "zset" => vec!["member".into(), "score".into()],
            "stream" => vec!["id".into(), "fields".into()],
            _ => vec!["value".into()],
        };
        let columns = column_names
            .into_iter()
            .map(|name| TableColumn {
                name,
                data_type: "Redis value".into(),
                nullable: true,
                default_value: None,
                primary_key: false,
                extra: String::new(),
                comment: None,
            })
            .collect();
        Ok(TableSchema {
            name: key.into(),
            columns,
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            ddl: format!(
                "Redis key: {key}\nType: {key_type}\nTTL: {ttl} ms (-1 = persistent, -2 = missing)"
            ),
        })
    }

    async fn execute_sql(&self, input: &str) -> Result<Vec<QueryResultSet>> {
        let commands = parse_commands(input)?;
        let mut results = Vec::with_capacity(commands.len());
        for command in commands {
            results.push(self.execute_command(&command).await?);
        }
        Ok(results)
    }

    async fn execute_transaction(&self, _statements: &[String]) -> Result<u64> {
        anyhow::bail!("Redis grid edits and generic file imports are not supported")
    }

    fn supports_transactions(&self) -> bool {
        false
    }

    async fn query_page(&self, request: PageQueryRequest) -> Result<QueryResultSet> {
        if request.where_clause.is_some() || !request.order_by.is_empty() {
            anyhow::bail!("SQL filters and sorting are not available for Redis keys");
        }
        let key = request.table;
        let key_type = self.key_type(&key).await?;
        let start = request.offset;
        let end = start.saturating_add(request.limit as u64).saturating_sub(1);
        match key_type.as_str() {
            "string" => {
                if start > 0 {
                    return Ok(result_set(&["Key", "Type", "Value"], Vec::new()));
                }
                let value = self.command(&["GET".into(), key.clone()]).await?;
                Ok(result_set(
                    &["Key", "Type", "Value"],
                    vec![vec![
                        DbValue::Text(key),
                        DbValue::Text(key_type),
                        value_cell(value),
                    ]],
                ))
            }
            "hash" => {
                let mut cursor = 0_u64;
                let mut pairs = Vec::new();
                while (pairs.len() as u64) < start.saturating_add(request.limit as u64) {
                    let (next, batch) = self
                        .scan_pairs("HSCAN", &key, cursor, request.limit.max(100))
                        .await
                        .context("read Redis hash page")?;
                    pairs.extend(batch);
                    if next == 0 || pairs.len() >= 20_000 {
                        break;
                    }
                    cursor = next;
                }
                let rows = pairs
                    .into_iter()
                    .skip(start as usize)
                    .take(request.limit as usize)
                    .map(|(field, value)| vec![DbValue::Text(field), DbValue::Text(value)])
                    .collect();
                Ok(result_set(&["Field", "Value"], rows))
            }
            "list" => {
                let values: Vec<String> = self
                    .command_typed(&[
                        "LRANGE".into(),
                        key.clone(),
                        (start as i64).to_string(),
                        (end as i64).to_string(),
                    ])
                    .await
                    .context("read Redis list page")?;
                Ok(result_set(
                    &["Index", "Value"],
                    values
                        .into_iter()
                        .enumerate()
                        .map(|(index, value)| {
                            vec![
                                DbValue::Int(start as i64 + index as i64),
                                DbValue::Text(value),
                            ]
                        })
                        .collect(),
                ))
            }
            "set" => {
                let mut cursor = 0_u64;
                let mut values = Vec::new();
                while (values.len() as u64) < start.saturating_add(request.limit as u64) {
                    let (next, batch) = self
                        .scan_pairs("SSCAN", &key, cursor, request.limit.max(100))
                        .await
                        .context("read Redis set page")?;
                    values.extend(batch.into_iter().map(|(member, _)| member));
                    if next == 0 || values.len() >= 20_000 {
                        break;
                    }
                    cursor = next;
                }
                Ok(result_set(
                    &["Member"],
                    values
                        .into_iter()
                        .skip(start as usize)
                        .take(request.limit as usize)
                        .map(|value| vec![DbValue::Text(value)])
                        .collect(),
                ))
            }
            "zset" => {
                let value = self
                    .command(&[
                        "ZRANGE".into(),
                        key.clone(),
                        (start as i64).to_string(),
                        (end as i64).to_string(),
                        "WITHSCORES".into(),
                    ])
                    .await
                    .context("read Redis sorted-set page")?;
                let values = match value {
                    Value::Array(values) => values,
                    Value::Nil => Vec::new(),
                    _ => anyhow::bail!("Unexpected Redis ZRANGE response"),
                };
                Ok(result_set(
                    &["Member", "Score"],
                    values
                        .chunks_exact(2)
                        .map(|pair| {
                            let score = value_text(pair[1].clone())
                                .parse::<f64>()
                                .unwrap_or_default();
                            vec![
                                DbValue::Text(value_text(pair[0].clone())),
                                DbValue::Float(score),
                            ]
                        })
                        .collect(),
                ))
            }
            "stream" => {
                let values: Vec<(String, Vec<(String, String)>)> = self
                    .command_typed(&[
                        "XRANGE".into(),
                        key.clone(),
                        "-".into(),
                        "+".into(),
                        "COUNT".into(),
                        start.saturating_add(request.limit as u64).to_string(),
                    ])
                    .await
                    .context("read Redis stream page")?;
                Ok(result_set(
                    &["ID", "Fields"],
                    values
                        .into_iter()
                        .skip(start as usize)
                        .take(request.limit as usize)
                        .map(|(id, fields)| {
                            vec![
                                DbValue::Text(id),
                                DbValue::Json(serde_json::to_string(&fields).unwrap_or_default()),
                            ]
                        })
                        .collect(),
                ))
            }
            "none" => anyhow::bail!("Redis key was deleted or expired"),
            _ => {
                let value = self.command(&["DUMP".into(), key.clone()]).await?;
                Ok(result_set(
                    &["Key", "Type", "Serialized value"],
                    vec![vec![
                        DbValue::Text(key),
                        DbValue::Text(key_type),
                        value_cell(value),
                    ]],
                ))
            }
        }
    }

    async fn count_rows(&self, key: &str, where_clause: Option<&str>) -> Result<u64> {
        if where_clause.is_some() {
            anyhow::bail!("Redis does not support SQL WHERE filters");
        }
        let command = match self.key_type(key).await?.as_str() {
            "string" => return Ok(1),
            "hash" => "HLEN",
            "list" => "LLEN",
            "set" => "SCARD",
            "zset" => "ZCARD",
            "stream" => "XLEN",
            "none" => return Ok(0),
            _ => return Ok(1),
        };
        let value = self.command(&[command.into(), key.to_owned()]).await?;
        match value {
            Value::Int(value) => Ok(value.max(0) as u64),
            value => value_text(value)
                .parse()
                .context("parse Redis key cardinality"),
        }
    }

    async fn cancel_running_query(&self) -> Result<()> {
        anyhow::bail!("Redis cannot interrupt a command after it has been sent")
    }
}

#[cfg(test)]
mod tests {
    use super::RedisDriver;
    use crate::{
        config::connection::ConnectionConfig,
        db::{DatabaseDriver, PageQueryRequest, value::DbValue},
    };

    #[tokio::test]
    #[ignore = "requires TABULA_TEST_REDIS_URI pointing to a disposable Redis database"]
    async fn redis_driver_live_connection_and_key_paging_smoke() {
        let uri = std::env::var("TABULA_TEST_REDIS_URI")
            .expect("set TABULA_TEST_REDIS_URI for this ignored integration test");
        let parsed_uri = url::Url::parse(&uri).expect("valid Redis URI");
        let password = parsed_uri.password().map(|password| {
            percent_encoding::percent_decode_str(password)
                .decode_utf8_lossy()
                .into_owned()
        });
        let config = ConnectionConfig::from_uri("Redis integration test", &uri)
            .expect("valid Redis connection configuration");
        let driver = RedisDriver::connect(&config, password.as_deref())
            .await
            .expect("connect to Redis");
        let server = driver.ping().await.expect("ping Redis");
        assert!(!server.version.is_empty(), "Redis version is empty");

        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after Unix epoch")
            .as_nanos();
        let key = format!("tabula_it_{}_{}", std::process::id(), suffix);
        driver
            .execute_sql(&format!("SET {key} smoke-value"))
            .await
            .expect("create Redis smoke key");

        let result = async {
            let keys = driver.list_tables("0").await?;
            anyhow::ensure!(
                keys.contains(&key),
                "Redis key catalog omitted the smoke key"
            );
            let page = driver
                .query_page(PageQueryRequest {
                    table: key.clone(),
                    schema: None,
                    limit: 10,
                    offset: 0,
                    order_by: Vec::new(),
                    where_clause: None,
                })
                .await?;
            anyhow::ensure!(
                page.rows.len() == 1,
                "Redis key page returned wrong row count"
            );
            anyhow::ensure!(page.rows[0][0] == DbValue::Text(key.clone()));
            anyhow::ensure!(page.rows[0][1] == DbValue::Text("string".into()));
            anyhow::ensure!(page.rows[0][2] == DbValue::Text("smoke-value".into()));
            anyhow::ensure!(driver.count_rows(&key, None).await? == 1);
            Ok::<_, anyhow::Error>(())
        }
        .await;
        let cleanup = driver.execute_sql(&format!("DEL {key}")).await;
        result.expect("Redis key catalog and paging smoke test");
        cleanup.expect("delete Redis smoke key");
    }
}
