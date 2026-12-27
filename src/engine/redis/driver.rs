use std::{collections::BTreeSet, net::SocketAddr, sync::Arc};

use anyhow::{Context, Result};
use async_trait::async_trait;
use redis::{ClientTlsConfig, TlsCertificates, Value, aio::ConnectionManager};
use secrecy::SecretString;

use crate::{
    config::{
        connection::ConnectionConfig,
        redis::{Mode, Options},
    },
    db::{
        Column, DatabaseDriver, Entries, Facts, PageQueryRequest, QueryResultSet, Rest, ServerInfo,
        schema::{TableColumn, TableSchema},
        value::DbValue,
    },
    i18n::{tf, tr},
    local_file::read_pem,
    state::RawQueryLogger,
};
mod session;
pub use session::{contains_credentials, draft_has_credentials};
mod topology;
pub(crate) use topology::Primaries;
use topology::Topology;

const MAX_CATALOG_KEYS: usize = 5_000;
pub(crate) const JSON_VIEW_LIMIT: usize = 4 * 1024 * 1024;

pub struct RedisDriver {
    topology: Topology,
    database: u8,
    _ssh_tunnel: Option<Arc<crate::db::ssh_tunnel::SshTunnel>>,
    logger: Option<RawQueryLogger>,
}

impl RedisDriver {
    pub async fn connect(
        config: &ConnectionConfig,
        password: Option<&str>,
        ssh_secret: Option<&SecretString>,
        forward: Option<SocketAddr>,
    ) -> Result<Self> {
        let host = config.host.as_deref().context("missing Redis host")?;
        let options = Options::parse(config.uri_options.as_deref())?;
        options.validate(
            config.database.as_deref().unwrap_or_default(),
            config.ssh_tunnel.is_some() || forward.is_some(),
        )?;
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
                    crate::db::ssh_tunnel::SshTunnel::open(
                        ssh,
                        ssh_secret,
                        host,
                        config.port.unwrap_or(6379),
                    ),
                )
                .await
                .context(tr("SSH 隧道连接超时"))??,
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
        let local = forward.or_else(|| ssh_tunnel.as_ref().map(|t| t.local_addr()));
        let target_host = local.map_or_else(|| host.to_owned(), |addr| addr.ip().to_string());
        url.set_host(Some(&target_host))
            .context("invalid Redis host")?;
        let port = local.map_or(config.port.unwrap_or(6379), |addr| addr.port());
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
        let client = if secure && (custom_tls || local.is_some()) {
            let root_cert = match &config.ssl_ca {
                Some(path) => Some(
                    read_pem(path)
                        .await
                        .context("read Redis TLS CA certificate")?
                        .to_vec(),
                ),
                None => None,
            };
            let client_tls = match (&config.ssl_cert, &config.ssl_key) {
                (Some(cert_path), Some(key_path)) => Some(ClientTlsConfig {
                    client_cert: read_pem(cert_path)
                        .await
                        .context("read Redis TLS client certificate")?
                        .to_vec(),
                    client_key: read_pem(key_path)
                        .await
                        .context("read Redis TLS client key")?
                        .to_vec(),
                }),
                (None, None) => None,
                _ => anyhow::bail!(tr("Redis 客户端证书与私钥必须同时指定")),
            };
            let certificates = TlsCertificates {
                client_tls,
                root_cert,
            };
            if local.is_some() {
                redis::Client::build_with_tls_server_name(url.as_str(), certificates, host)
                    .context("configure Redis TLS with the remote server name")?
            } else {
                redis::Client::build_with_tls(url.as_str(), certificates)
                    .context("configure Redis TLS certificates")?
            }
        } else {
            redis::Client::open(url.as_str()).context("parse Redis connection URL")?
        };
        let topology = Topology::open(client, options).await?;
        Ok(Self {
            topology,
            database,
            _ssh_tunnel: ssh_tunnel,
            logger: None,
        })
    }

    pub(crate) async fn primaries(&self) -> Result<Arc<Primaries>> {
        self.topology.current(false).await
    }
    pub(crate) async fn connection(&self) -> Result<ConnectionManager> {
        Ok(self.primaries().await?.primary().connection.clone())
    }
    pub(crate) fn is_cluster(&self) -> bool {
        self.topology.mode == Mode::Cluster
    }
    pub fn with_query_logger(mut self, logger: RawQueryLogger) -> Self {
        self.logger = Some(logger);
        self
    }

    async fn command(&self, parts: &[String]) -> Result<Value> {
        self.command_typed(parts).await
    }

    async fn key_type(&self, key: &str) -> Result<String> {
        let value = self.command(&["TYPE".into(), key.to_owned()]).await?;
        Ok(value_text(value))
    }

    async fn scan_page(
        &self,
        key: &str,
        hash: bool,
        mut offset: u64,
        limit: u32,
    ) -> Result<QueryResultSet> {
        let command = if hash { "HSCAN" } else { "SSCAN" };
        let mut cursor = 0_u64;
        let mut rows = Vec::new();
        // SSCAN returns one value per member. HSCAN returns field/value
        // pairs. Keep the server's count hint constant across all pages.
        while rows.len() < limit as usize {
            let (next, values): (u64, Vec<Vec<u8>>) = self
                .command_typed(&[
                    command.into(),
                    key.into(),
                    cursor.to_string(),
                    "COUNT".into(),
                    "256".into(),
                ])
                .await?;
            if hash {
                anyhow::ensure!(values.len() % 2 == 0, tr("无效的 HSCAN 响应"));
            }
            let mut iter = values.into_iter();
            while let Some(value) = iter.next() {
                let other = if hash { iter.next() } else { None };
                if offset > 0 {
                    offset -= 1;
                    continue;
                }
                let mut row = vec![value_cell(Value::BulkString(value))];
                if let Some(v) = other {
                    row.push(value_cell(Value::BulkString(v)))
                }
                rows.push(row);
                if rows.len() == limit as usize {
                    break;
                }
            }
            if next == 0 {
                break;
            }
            cursor = next;
        }
        Ok(result_set(
            if hash {
                &["Field", "Value"]
            } else {
                &["Member"]
            },
            rows,
        ))
    }
    async fn scan_keys(&self) -> Result<Vec<String>> {
        let mut keys = BTreeSet::new();
        for node in &self.primaries().await?.nodes {
            let mut connection = node.connection.clone();
            let mut cursor = 0_u64;
            loop {
                let (next, batch): (u64, Vec<Vec<u8>>) = redis::cmd("SCAN")
                    .arg(cursor)
                    .arg("COUNT")
                    .arg(500)
                    .query_async(&mut connection)
                    .await
                    .context("scan Redis keys")?;
                keys.extend(
                    batch
                        .into_iter()
                        .filter_map(|key| String::from_utf8(key).ok()),
                );
                if next == 0 || keys.len() >= MAX_CATALOG_KEYS {
                    break;
                }
                cursor = next;
            }
            if keys.len() >= MAX_CATALOG_KEYS {
                break;
            }
        }
        Ok(keys.into_iter().take(MAX_CATALOG_KEYS).collect())
    }

    fn convert_result(parts: &[String], value: Value) -> Result<QueryResultSet> {
        let command = parts[0].to_ascii_uppercase();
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
    let mut buf = Vec::new();
    let mut delimiter = None;
    let mut started = false;
    let mut it = line.as_bytes().iter().copied().peekable();
    let finish = |bytes: &mut Vec<u8>| {
        String::from_utf8(std::mem::take(bytes))
            .context(tr("命令中的值不是 UTF-8，请使用键编辑器的十六进制模式"))
    };
    while let Some(c) = it.next() {
        if delimiter.is_none() && c.is_ascii_whitespace() {
            if started {
                parts.push(finish(&mut buf)?);
                started = false;
            }
            continue;
        }
        started = true;
        if Some(c) == delimiter {
            delimiter = None;
            continue;
        }
        if delimiter.is_none() && matches!(c, b'\'' | b'"') {
            delimiter = Some(c);
            continue;
        }
        if c != b'\\' {
            buf.push(c);
            continue;
        }
        let Some(next) = it.next() else {
            buf.push(b'\\');
            break;
        };
        if delimiter == Some(b'\'') && !matches!(next, b'\'' | b'\\') {
            buf.extend([c, next]);
        } else if delimiter == Some(b'"') {
            buf.push(match next {
                b'n' => b'\n',
                b'r' => b'\r',
                b't' => b'\t',
                b'b' => 8,
                b'a' => 7,
                b'x' => {
                    let high = it
                        .next()
                        .and_then(|n| (n as char).to_digit(16))
                        .context(tr("需要两位十六进制数"))?;
                    let low = it
                        .next()
                        .and_then(|n| (n as char).to_digit(16))
                        .context(tr("需要两位十六进制数"))?;
                    (high * 16 + low) as u8
                }
                v => v,
            });
        } else {
            buf.push(next)
        }
    }
    anyhow::ensure!(delimiter.is_none(), tr("Redis 参数引号未闭合"));
    if started {
        parts.push(finish(&mut buf)?);
    }
    anyhow::ensure!(
        parts.first().is_none_or(|s| !s.is_empty()),
        tr("Redis 命令名不能为空")
    );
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
            | "BITFIELD_RO"
            | "PFCOUNT"
            | "JSON.GET"
            | "JSON.MGET"
            | "JSON.TYPE"
            | "JSON.ARRLEN"
            | "JSON.ARRINDEX"
            | "JSON.OBJLEN"
            | "JSON.OBJKEYS"
            | "JSON.STRLEN"
            | "JSON.RESP"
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
            | "PUBSUB"
            | "HSTRLEN"
            | "HRANDFIELD"
            | "ZRANDMEMBER"
            | "GEOHASH"
            | "GEODIST"
            | "GEOPOS"
            | "GEOSEARCH"
            | "EXPIRETIME"
            | "PEXPIRETIME"
            | "XREAD"
            | "XPENDING"
    ) && !matches!(
        (command.as_str(), subcommand.as_str()),
        ("MEMORY", "USAGE") | ("SLOWLOG", "GET" | "LEN" | "HELP")
    )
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
                | "GETDEL"
                | "XDEL"
                | "JSON.DEL"
                | "JSON.FORGET"
                | "JSON.CLEAR"
                | "JSON.ARRTRIM"
                | "XTRIM"
                | "LTRIM"
                | "ZREMRANGEBYRANK"
                | "ZREMRANGEBYSCORE"
                | "HDEL"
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
        (Some("XGROUP"), Some("DESTROY" | "DELCONSUMER" | "SETID"))
            | (Some("SLOWLOG"), Some("RESET"))
            | (Some("CONFIG"), Some("SET"))
            | (Some("CONFIG"), Some("REWRITE"))
            | (Some("SCRIPT"), Some("FLUSH"))
            | (Some("SCRIPT" | "CLIENT"), Some("KILL"))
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

pub(crate) fn display_text(text: &str) -> bool {
    text.chars()
        .all(|c| matches!(c, '\n' | '\r' | '\t') || !c.is_control())
}

pub(super) fn value_cell(value: Value) -> DbValue {
    match value {
        Value::Nil => DbValue::Null,
        Value::Int(value) => DbValue::Int(value),
        Value::BulkString(value) => match String::from_utf8(value) {
            Ok(value) if display_text(&value) => DbValue::Text(value),
            Ok(value) => DbValue::Bytes(value.into_bytes()),
            Err(error) => DbValue::Bytes(error.into_bytes()),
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

pub(super) fn result_set(columns: &[&str], rows: Vec<Vec<DbValue>>) -> QueryResultSet {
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
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[key, value]| (key.clone(), value.clone()))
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
    fn redis(&self) -> Option<&RedisDriver> {
        Some(self)
    }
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
        let version = match &self.topology.mode {
            Mode::Direct => version,
            Mode::Cluster => tf!(
                "{version} · Cluster · {} 主节点",
                "{version} · Cluster · {} primaries",
                self.primaries().await?.nodes.len()
            ),
            Mode::Sentinel { service, .. } => format!("{version} · Sentinel · {service}"),
        };
        Ok(ServerInfo { version })
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        if self.is_cluster() {
            return Ok(vec!["0".into()]);
        }
        if let Ok(info) = self.command(&["INFO".into(), "cluster".into()]).await
            && value_text(info)
                .lines()
                .any(|line| line.trim() == "cluster_enabled:1")
        {
            return Ok(vec!["0".into()]);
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
        self.execute_batch(&commands).await
    }

    async fn find_entries(&self, filter: &str) -> Result<Option<Entries>> {
        self.find_keys(filter).await.map(Some)
    }

    async fn describe_entry(&self, _database: &str, name: &str) -> Result<Facts> {
        Ok(self
            .key_facts(name)
            .await?
            .map_or(Facts::Missing, Facts::Text))
    }

    async fn read_only_query(&self, sql: &str, limit: usize) -> Result<(QueryResultSet, bool)> {
        let (set, rest) = self.read_command(sql, limit).await?;
        Ok((set, rest != Rest::Nothing))
    }

    async fn read_for_agent(&self, query: &str, limit: usize) -> Result<(QueryResultSet, Rest)> {
        self.read_command(query, limit).await
    }

    async fn execute_transaction(&self, _statements: &[String]) -> Result<u64> {
        anyhow::bail!(tr("请在 Redis 键管理中编辑数据或使用命令文件"))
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
            "ReJSON-RL" => {
                if start > 0 {
                    return Ok(result_set(&["Key", "Type", "JSON"], Vec::new()));
                }
                let bytes: u64 = self
                    .command_typed(&["MEMORY".into(), "USAGE".into(), key.clone()])
                    .await
                    .context(tr("无法检查 Redis JSON 键大小"))?;
                anyhow::ensure!(
                    bytes <= JSON_VIEW_LIMIT as u64,
                    tr("JSON 预览上限为 4 MiB，请使用命令按路径读取")
                );
                let raw: String = self
                    .command_typed(&["JSON.GET".to_owned(), key.clone()])
                    .await?;
                anyhow::ensure!(raw.len() <= JSON_VIEW_LIMIT, tr("JSON 结果超过 4 MiB"));
                Ok(result_set(
                    &["Key", "Type", "JSON"],
                    vec![vec![
                        DbValue::Text(key),
                        DbValue::Text("JSON".to_owned()),
                        DbValue::Json(raw),
                    ]],
                ))
            }
            "hash" | "set" => {
                self.scan_page(&key, key_type == "hash", start, request.limit)
                    .await
            }
            "list" => {
                let values: Vec<Vec<u8>> = self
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
                                value_cell(Value::BulkString(value)),
                            ]
                        })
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
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|[member, raw_score]| {
                            let score = value_text(raw_score.clone())
                                .parse::<f64>()
                                .unwrap_or_default();
                            vec![value_cell(member.clone()), DbValue::Float(score)]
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
        let driver = RedisDriver::connect(&config, password.as_deref(), None, None)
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
#[cfg(test)]
mod regression;
