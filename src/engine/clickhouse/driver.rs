use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result};
use async_trait::async_trait;
use parking_lot::Mutex;
use secrecy::SecretString;
use serde_json::Value;

use crate::{
    config::connection::{ConnectionConfig, DatabaseKind},
    db::{
        Column, DatabaseDriver, PageQueryRequest, QueryResultSet, ResultTooLarge, ServerInfo,
        ensure_result_fits,
        proxy::route_http,
        schema::{TableColumn, TableSchema},
        value::DbValue,
    },
    i18n::tr,
    local_file::read_pem,
    state::RawQueryLogger,
};

/// The largest answer that is read into memory.
const MAX_BODY: usize = 512 * 1024 * 1024;

pub struct ClickHouseDriver {
    client: reqwest::Client,
    endpoint: String,
    username: Option<String>,
    password: Option<String>,
    database: String,
    query_sequence: AtomicU64,
    active_query: Arc<Mutex<Option<String>>>,
    _ssh_tunnel: Option<Arc<crate::db::ssh_tunnel::SshTunnel>>,
    logger: Option<RawQueryLogger>,
}

impl ClickHouseDriver {
    #[cfg(test)]
    pub async fn connect(
        config: &ConnectionConfig,
        password: Option<&str>,
        ssh_secret: Option<&SecretString>,
    ) -> Result<Self> {
        Self::connect_with_transport(config, password, ssh_secret, None, None).await
    }

    pub(crate) async fn connect_with_transport(
        config: &ConnectionConfig,
        password: Option<&str>,
        ssh_secret: Option<&SecretString>,
        proxy_password: Option<&SecretString>,
        tunnel_override: Option<SocketAddr>,
    ) -> Result<Self> {
        let host = config.host.as_deref().context("missing ClickHouse host")?;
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
        let scheme = if secure { "https" } else { "http" };
        let port = config.port.unwrap_or(if secure { 8443 } else { 8123 });
        let connect_timeout = config
            .connect_timeout_secs
            .map_or(std::time::Duration::from_secs(5), |s| {
                std::time::Duration::from_secs(u64::from(s))
            });
        let query_timeout = config
            .query_timeout_secs
            .map_or(std::time::Duration::from_secs(60), |s| {
                std::time::Duration::from_secs(u64::from(s))
            });
        let ssh_tunnel = if let Some(ssh) = &config.ssh_tunnel {
            Some(Arc::new(
                tokio::time::timeout(
                    connect_timeout,
                    crate::db::ssh_tunnel::SshTunnel::open(ssh, ssh_secret, host, port),
                )
                .await
                .context(tr("SSH 隧道连接超时"))??,
            ))
        } else {
            None
        };
        let mut endpoint = url::Url::parse(&format!("{scheme}://localhost/"))?;
        endpoint
            .set_host(Some(host))
            .context("invalid ClickHouse host")?;
        endpoint
            .set_port(Some(port))
            .map_err(|_| anyhow::anyhow!("invalid ClickHouse port for this host"))?;
        let mut client_builder = reqwest::Client::builder()
            .connect_timeout(connect_timeout)
            .timeout(query_timeout)
            .redirect(reqwest::redirect::Policy::none());
        if insecure {
            client_builder = client_builder.danger_accept_invalid_certs(true);
        }
        client_builder = route_http(
            client_builder,
            host,
            tunnel_override.or_else(|| ssh_tunnel.as_ref().map(|t| t.local_addr())),
            config.proxy.as_ref(),
            proxy_password,
        )?;
        if let Some(ca_path) = &config.ssl_ca {
            let ca = read_pem(ca_path)
                .await
                .context("read ClickHouse TLS CA certificate")?;
            client_builder = client_builder.add_root_certificate(
                reqwest::Certificate::from_pem(&ca)
                    .context("parse ClickHouse TLS CA certificate")?,
            );
        }
        if let (Some(cert_path), Some(key_path)) = (&config.ssl_cert, &config.ssl_key) {
            let mut identity = read_pem(cert_path)
                .await
                .context("read ClickHouse client certificate")?;
            identity.push(b'\n');
            identity.extend_from_slice(
                &read_pem(key_path)
                    .await
                    .context("read ClickHouse client key")?,
            );
            client_builder = client_builder.identity(
                reqwest::Identity::from_pem(&identity)
                    .context("parse ClickHouse client identity")?,
            );
        } else if config.ssl_cert.is_some() || config.ssl_key.is_some() {
            anyhow::bail!("ClickHouse mutual TLS requires both a client certificate and key");
        }
        let client = client_builder
            .build()
            .context("create ClickHouse HTTP client")?;
        Ok(Self {
            client,
            endpoint: endpoint.to_string(),
            username: config.username.clone(),
            password: password.map(str::to_owned),
            database: config.database.clone().unwrap_or_else(|| "default".into()),
            query_sequence: AtomicU64::new(1),
            active_query: Arc::new(Mutex::new(None)),
            _ssh_tunnel: ssh_tunnel,
            logger: None,
        })
    }

    pub fn with_query_logger(mut self, logger: RawQueryLogger) -> Self {
        self.logger = Some(logger);
        self
    }

    fn query_id(&self) -> String {
        format!(
            "tabula-{}-{}",
            std::process::id(),
            self.query_sequence.fetch_add(1, Ordering::Relaxed)
        )
    }

    fn log_query(&self, sql: &str, started: std::time::Instant, rows: u64, error: Option<String>) {
        if let Some(logger) = &self.logger {
            logger.record(sql, started.elapsed().as_millis() as u64, rows, error);
        }
    }

    async fn request(
        &self,
        sql: &str,
        format_json: bool,
        settings: &[(&str, &str)],
    ) -> Result<(String, u64)> {
        let query_id = self.query_id();
        *self.active_query.lock() = Some(query_id.clone());
        let query = if format_json && !has_format_clause(sql) {
            format!(
                "{}\nFORMAT JSON",
                sql.trim().trim_end_matches(';').trim_end()
            )
        } else {
            sql.to_owned()
        };
        let result = async {
            let mut endpoint = url::Url::parse(&self.endpoint)?;
            endpoint
                .query_pairs_mut()
                .append_pair("database", &self.database)
                .append_pair("query_id", &query_id)
                .extend_pairs(settings);
            let mut request = self.client.post(endpoint).body(query).header(
                "x-clickhouse-user",
                self.username.as_deref().unwrap_or("default"),
            );
            if let Some(password) = self.password.as_deref() {
                request = request.header("x-clickhouse-key", password);
            }
            let response = request
                .send()
                .await
                .context("send ClickHouse HTTP request")?;
            let status = response.status();
            let written_rows = response
                .headers()
                .get("x-clickhouse-summary")
                .and_then(|header| header.to_str().ok())
                .and_then(|summary| serde_json::from_str::<Value>(summary).ok())
                .and_then(|summary| {
                    summary
                        .get("written_rows")
                        .or_else(|| summary.get("result_rows"))
                        .and_then(|rows| {
                            rows.as_str()
                                .and_then(|rows| rows.parse().ok())
                                .or_else(|| rows.as_u64())
                        })
                })
                .unwrap_or(0);
            let body = read_body(response).await?;
            if !status.is_success() {
                anyhow::bail!("ClickHouse returned HTTP {status}: {}", body.trim());
            }
            Ok::<_, anyhow::Error>((body, written_rows))
        }
        .await;
        let mut active = self.active_query.lock();
        if active.as_deref() == Some(query_id.as_str()) {
            *active = None;
        }
        drop(active);
        result
    }

    async fn query_result(&self, sql: &str) -> Result<QueryResultSet> {
        self.query_with(sql, &[]).await
    }

    async fn query_with(&self, sql: &str, settings: &[(&str, &str)]) -> Result<QueryResultSet> {
        let started = std::time::Instant::now();
        let result = async {
            let (body, _) = self.request(sql, true, settings).await?;
            let value: Value = match serde_json::from_str(&body) {
                Ok(value) => value,
                Err(_) => parse_json_each_row(&body)?,
            };
            let (columns, types): (Vec<_>, Vec<_>) = value
                .get("meta")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|column| {
                    let text = |key| column.get(key).and_then(Value::as_str);
                    let name = text("name")?.into();
                    Some((Column { name }, text("type").unwrap_or_default()))
                })
                .unzip();
            let data = value.get("data").and_then(Value::as_array);
            if let Some(last) = data.map(Vec::len).and_then(|rows| rows.checked_sub(1)) {
                ensure_result_fits(last, columns.len())?;
            }
            let rows = data
                .into_iter()
                .flatten()
                .map(|row| {
                    columns
                        .iter()
                        .zip(&types)
                        .map(|(column, data_type)| {
                            row.get(&column.name)
                                .map_or(DbValue::Null, |value| typed_value(value, data_type))
                        })
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>();
            Ok::<_, anyhow::Error>(QueryResultSet {
                columns,
                affected_rows: rows.len() as u64,
                rows: Arc::new(rows),
            })
        }
        .await;
        self.log_query(
            sql,
            started,
            result.as_ref().map_or(0, |result| result.rows.len() as u64),
            result.as_ref().err().map(ToString::to_string),
        );
        result
    }
}

/// Reads the answer up to a limit. Dropping the rest closes the connection, which makes the server
/// stop the query.
async fn read_body(mut response: reqwest::Response) -> Result<String> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.context("read ClickHouse response")? {
        if body.len().saturating_add(chunk.len()) > MAX_BODY {
            return Err(ResultTooLarge.into());
        }
        body.extend_from_slice(&chunk);
    }
    // The server passes through text of any encoding.
    Ok(match String::from_utf8(body) {
        Ok(text) => text,
        Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
    })
}

fn has_format_clause(sql: &str) -> bool {
    sql.to_ascii_lowercase().contains(" format ")
}

fn parse_json_each_row(body: &str) -> Result<Value> {
    let rows = body
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(serde_json::from_str::<Value>)
        .collect::<std::result::Result<Vec<_>, _>>()
        .context("parse ClickHouse JSONEachRow result")?;
    if rows.is_empty() {
        return Ok(serde_json::json!({"meta": [], "data": []}));
    }
    let first = rows.first().and_then(Value::as_object);
    let Some(first) = first else {
        anyhow::bail!("ClickHouse result is not JSON or JSONEachRow")
    };
    let columns = first
        .keys()
        .map(|name| serde_json::json!({"name": name, "type": "Unknown"}))
        .collect::<Vec<_>>();
    Ok(serde_json::json!({"meta": columns, "data": rows}))
}

/// Decodes a value by its type. The server writes 64-bit integers as text, and a decimal can have
/// more digits than a float.
fn typed_value(value: &Value, data_type: &str) -> DbValue {
    let mut data_type = data_type;
    for wrapper in ["LowCardinality(", "Nullable("] {
        data_type = data_type
            .strip_prefix(wrapper)
            .and_then(|inner| inner.strip_suffix(')'))
            .unwrap_or(data_type);
    }
    match value {
        Value::String(text) if matches!(data_type, "Int64" | "UInt64") => text
            .parse()
            .map_or_else(|_| DbValue::Text(text.clone()), DbValue::Int),
        Value::Number(number) if data_type.starts_with("Decimal") => {
            DbValue::Text(number.to_string())
        }
        _ => json_value(value),
    }
}

fn json_value(value: &Value) -> DbValue {
    match value {
        Value::Null => DbValue::Null,
        Value::Bool(value) => DbValue::Bool(*value),
        Value::Number(value) => {
            if let Some(value) = value.as_i64() {
                DbValue::Int(value)
            } else if let Some(value) = value.as_u64() {
                if value <= i64::MAX as u64 {
                    DbValue::Int(value as i64)
                } else {
                    DbValue::Text(value.to_string())
                }
            } else {
                value
                    .as_f64()
                    .map(DbValue::Float)
                    .unwrap_or_else(|| DbValue::Text(value.to_string()))
            }
        }
        Value::String(value) => DbValue::Text(value.clone()),
        Value::Array(_) | Value::Object(_) => DbValue::Json(value.to_string()),
    }
}

fn quote_identifier(identifier: &str) -> String {
    format!("`{}`", identifier.replace('\\', "\\\\").replace('`', "``"))
}

fn literal(value: &str) -> String {
    crate::db::string_literal(&DatabaseKind::Clickhouse, value)
}

fn qualified(database: &str, table: &str) -> String {
    format!("{}.{}", quote_identifier(database), quote_identifier(table))
}

#[async_trait]
impl DatabaseDriver for ClickHouseDriver {
    async fn ping(&self) -> Result<ServerInfo> {
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            self.query_result("SELECT version() AS version"),
        )
        .await
        .context(tr("连接 ClickHouse 超时"))??;
        let version = result
            .rows
            .first()
            .and_then(|row| row.first())
            .map(DbValue::display)
            .context("ClickHouse did not return a server version")?;
        Ok(ServerInfo { version })
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        let result = self.query_result("SHOW DATABASES").await?;
        Ok(result
            .rows
            .iter()
            .filter_map(|row| row.first().map(DbValue::display))
            .collect())
    }

    async fn list_tables(&self, database: &str) -> Result<Vec<String>> {
        let sql = format!(
            "SELECT name FROM system.tables WHERE database = {} AND engine NOT IN ('View', \
             'MaterializedView', 'LiveView', 'WindowView') ORDER BY name",
            literal(database)
        );
        let result = self.query_result(&sql).await?;
        Ok(result
            .rows
            .iter()
            .filter_map(|row| row.first().map(DbValue::display))
            // The server keeps the rows of a materialized view in a table that it names itself.
            .filter(|name| !name.starts_with(".inner"))
            .collect())
    }

    async fn list_views(&self, database: &str) -> Result<Vec<String>> {
        let sql = format!(
            "SELECT name FROM system.tables WHERE database = {} AND engine IN ('View', \
             'MaterializedView', 'LiveView', 'WindowView') ORDER BY name",
            literal(database)
        );
        let result = self.query_result(&sql).await?;
        Ok(result
            .rows
            .iter()
            .filter_map(|row| row.first().map(DbValue::display))
            .collect())
    }

    async fn list_indexes(&self, database: &str) -> Result<Vec<String>> {
        let sql = format!(
            "SELECT concat(table, '.', name) AS index_name FROM system.data_skipping_indices \
             WHERE database = {} ORDER BY table, name",
            literal(database)
        );
        let result = self.query_result(&sql).await?;
        Ok(result
            .rows
            .iter()
            .filter_map(|row| row.first().map(DbValue::display))
            .collect())
    }

    async fn list_functions(&self, _database: &str) -> Result<Vec<String>> {
        let result = self
            .query_result("SELECT name FROM system.functions ORDER BY name")
            .await?;
        Ok(result
            .rows
            .iter()
            .filter_map(|row| row.first().map(DbValue::display))
            .collect())
    }

    async fn describe_view(&self, database: &str, view: &str) -> Result<String> {
        let sql = format!("SHOW CREATE TABLE {}", qualified(database, view));
        self.query_result(&sql)
            .await?
            .rows
            .first()
            .and_then(|row| row.first())
            .map(DbValue::display)
            .context("ClickHouse returned no view DDL")
    }

    async fn describe_table(&self, database: &str, table: &str) -> Result<TableSchema> {
        let sql = format!("DESCRIBE TABLE {}", qualified(database, table));
        let description = self.query_result(&sql).await?;
        let primary_sql = format!(
            "SELECT name FROM system.columns WHERE database = {} AND table = {} AND \
             is_in_primary_key",
            literal(database),
            literal(table)
        );
        let primary_result = self.query_result(&primary_sql).await?;
        let primary_columns = primary_result
            .rows
            .iter()
            .filter_map(|row| row.first().map(DbValue::display))
            .collect::<std::collections::HashSet<_>>();
        let columns = description
            .rows
            .iter()
            .filter_map(|row| {
                Some(TableColumn {
                    name: row.first()?.display(),
                    data_type: row.get(1)?.display(),
                    nullable: row.get(1)?.display().starts_with("Nullable("),
                    default_value: row.get(3).map(DbValue::display).filter(|v| !v.is_empty()),
                    primary_key: primary_columns.contains(&row.first()?.display()),
                    extra: row.get(2).map(DbValue::display).unwrap_or_default(),
                    comment: row.get(4).map(DbValue::display).filter(|v| !v.is_empty()),
                })
            })
            .collect::<Vec<_>>();
        let indexes_sql = format!(
            "SELECT name, type, expr FROM system.data_skipping_indices WHERE database = {} AND \
             table = {} ORDER BY name",
            literal(database),
            literal(table)
        );
        let indexes_result = self.query_result(&indexes_sql).await?;
        let indexes = indexes_result
            .rows
            .iter()
            .filter_map(|row| {
                Some(crate::db::schema::IndexSchema {
                    simple: false,
                    partial: false,
                    name: row.first()?.display(),
                    index_type: row.get(1)?.display(),
                    columns: vec![row.get(2)?.display()],
                    unique: false,
                })
            })
            .collect();
        let ddl_sql = format!("SHOW CREATE TABLE {}", qualified(database, table));
        let ddl = self
            .query_result(&ddl_sql)
            .await?
            .rows
            .first()
            .and_then(|row| row.first())
            .map(DbValue::display)
            .unwrap_or_default();
        Ok(TableSchema {
            name: table.into(),
            columns,
            indexes,
            foreign_keys: Vec::new(),
            ddl,
        })
    }

    async fn execute_sql(&self, sql: &str) -> Result<Vec<QueryResultSet>> {
        let statements = crate::db::sql_splitter::split_sql_with_kind(
            sql,
            Some(&crate::config::connection::DatabaseKind::Clickhouse),
        );
        let mut results = Vec::with_capacity(statements.len());
        for statement in statements {
            if is_result_query(&statement) {
                results.push(self.query_result(&statement).await?);
                continue;
            }

            let started = std::time::Instant::now();
            let request = self.request(&statement, false, &[]).await;
            self.log_query(
                &statement,
                started,
                request.as_ref().map_or(0, |(_, rows)| *rows),
                request.as_ref().err().map(ToString::to_string),
            );
            let (_, affected_rows) = request?;
            results.push(QueryResultSet {
                columns: Vec::new(),
                rows: Arc::new(Vec::new()),
                affected_rows,
            });
        }
        Ok(results)
    }

    async fn read_only_query(&self, sql: &str, limit: usize) -> Result<(QueryResultSet, bool)> {
        // The server applies the settings together, and then refuses to change any of them.
        let rows = limit.saturating_add(1).to_string();
        let settings = [("readonly", "1"), ("limit", rows.as_str())];
        let mut set = match self.query_with(sql, &settings).await {
            // An account that is read-only itself cannot set a limit.
            Err(error) if error.to_string().contains("Code: 164") => {
                self.query_with(sql, &settings[..1]).await?
            }
            result => result?,
        };
        let more = set.rows.len() > limit;
        Arc::make_mut(&mut set.rows).truncate(limit);
        Ok((set, more))
    }

    async fn execute_transaction(&self, _statements: &[String]) -> Result<u64> {
        anyhow::bail!("ClickHouse does not support multi-statement transactions")
    }

    fn supports_transactions(&self) -> bool {
        false
    }

    async fn query_page(&self, request: PageQueryRequest) -> Result<QueryResultSet> {
        let table = if request.table.contains('.') {
            request.table.clone()
        } else {
            qualified(&self.database, &request.table)
        };
        let filter = request
            .where_clause
            .as_deref()
            .filter(|filter| !filter.trim().is_empty())
            .map(|filter| format!(" WHERE {filter}"))
            .unwrap_or_default();
        let order = if request.order_by.is_empty() {
            String::new()
        } else {
            format!(
                " ORDER BY {}",
                request
                    .order_by
                    .iter()
                    .map(|(column, desc)| format!(
                        "{} {}",
                        quote_identifier(column),
                        if *desc { "DESC" } else { "ASC" }
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let sql = format!(
            "SELECT * FROM {table}{filter}{order} LIMIT {} OFFSET {}",
            request.limit, request.offset
        );
        self.query_result(&sql).await
    }

    async fn count_rows(&self, table: &str, where_clause: Option<&str>) -> Result<u64> {
        let table = if table.contains('.') {
            table.to_owned()
        } else {
            qualified(&self.database, table)
        };
        let filter = where_clause
            .filter(|filter| !filter.trim().is_empty())
            .map(|filter| format!(" WHERE {filter}"))
            .unwrap_or_default();
        let result = self
            .query_result(&format!("SELECT count() FROM {table}{filter}"))
            .await?;
        match result.rows.first().and_then(|row| row.first()) {
            Some(DbValue::Int(count)) => Ok((*count).max(0) as u64),
            Some(DbValue::Text(count)) => count.parse().context("parse ClickHouse row count"),
            value => anyhow::bail!("unexpected ClickHouse COUNT result: {value:?}"),
        }
    }

    async fn estimate_rows(&self, table: &str) -> Result<Option<u64>> {
        let sql = format!(
            "SELECT total_rows FROM system.tables WHERE database = {} AND name = {}",
            literal(&self.database),
            literal(table)
        );
        let result = self.query_result(&sql).await?;
        Ok(result
            .rows
            .first()
            .and_then(|row| row.first())
            .and_then(|value| match value {
                DbValue::Int(value) if *value >= 0 => Some(*value as u64),
                DbValue::Text(value) => value.parse().ok(),
                _ => None,
            }))
    }

    async fn cancel_running_query(&self) -> Result<()> {
        let query_id = self.active_query.lock().clone();
        if let Some(query_id) = query_id {
            let sql = format!("KILL QUERY WHERE query_id = {} SYNC", literal(&query_id));
            let started = std::time::Instant::now();
            let result = tokio::time::timeout(
                std::time::Duration::from_millis(800),
                self.request(&sql, false, &[]),
            )
            .await
            .map_err(|_| anyhow::anyhow!("ClickHouse cancellation request timed out after 800 ms"))
            .and_then(|result| result.map(|_| ()));
            self.log_query(
                &sql,
                started,
                0,
                result.as_ref().err().map(ToString::to_string),
            );
            result?;
        }
        Ok(())
    }
}

fn is_result_query(sql: &str) -> bool {
    matches!(
        crate::db::sql_splitter::words(sql)
            .first()
            .map(String::as_str),
        Some("SELECT" | "WITH" | "SHOW" | "DESCRIBE" | "DESC" | "EXPLAIN")
    )
}

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use serde_json::json;

    use super::{ClickHouseDriver, literal, typed_value};
    use crate::{
        config::connection::{ConnectionConfig, DatabaseKind},
        db::{DatabaseDriver, PageQueryRequest, value::DbValue},
    };

    #[test]
    fn test_should_decode_values_by_their_type() {
        for (value, data_type, expected) in [
            (json!("1667"), "UInt64", DbValue::Int(1667)),
            (json!("-5"), "Nullable(Int64)", DbValue::Int(-5)),
            (
                json!("18446744073709551615"),
                "UInt64",
                DbValue::Text("18446744073709551615".into()),
            ),
            (
                json!("7"),
                "LowCardinality(Nullable(String))",
                DbValue::Text("7".into()),
            ),
            (json!(1.5), "Float64", DbValue::Float(1.5)),
            (json!(null), "Nullable(UInt64)", DbValue::Null),
        ] {
            assert_eq!(typed_value(&value, data_type), expected, "{data_type}");
        }
        let decimal = serde_json::from_str("12345678901234567890.123456789").unwrap();
        assert_eq!(
            typed_value(&decimal, "Decimal(38, 9)"),
            DbValue::Text("12345678901234567890.123456789".into())
        );
    }

    #[tokio::test]
    #[ignore = "requires TABULA_TEST_CLICKHOUSE_URI pointing to a disposable ClickHouse database"]
    async fn clickhouse_driver_live_connection_query_and_paging_smoke() {
        let uri = std::env::var("TABULA_TEST_CLICKHOUSE_URI")
            .expect("set TABULA_TEST_CLICKHOUSE_URI for this ignored integration test");
        let parsed_uri = url::Url::parse(&uri).expect("valid ClickHouse URI");
        let password = parsed_uri.password().map(|password| {
            percent_encoding::percent_decode_str(password)
                .decode_utf8_lossy()
                .into_owned()
        });
        let config = ConnectionConfig::from_uri("ClickHouse integration test", &uri)
            .expect("valid ClickHouse connection configuration");
        let driver = ClickHouseDriver::connect(&config, password.as_deref(), None)
            .await
            .expect("connect to ClickHouse");
        let server = driver.ping().await.expect("ping ClickHouse");
        assert!(!server.version.is_empty(), "ClickHouse version is empty");

        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after Unix epoch")
            .as_nanos();
        let table = format!("tabula_it_{}_{}", std::process::id(), suffix);
        driver
            .execute_sql(&format!(
                "CREATE TABLE {table} (id Int32, payload String) ENGINE = Memory; INSERT INTO \
                 {table} VALUES (1, 'alpha'), (2, 'beta')"
            ))
            .await
            .expect("create and seed ClickHouse smoke table");

        let result = async {
            let tables = driver
                .list_tables(&config.database.clone().unwrap_or_else(|| "default".into()))
                .await?;
            anyhow::ensure!(
                tables.contains(&table),
                "ClickHouse table catalog omitted the smoke table"
            );
            let page = driver
                .query_page(PageQueryRequest {
                    table: table.clone(),
                    schema: None,
                    limit: 10,
                    offset: 0,
                    order_by: vec![("id".into(), false)],
                    where_clause: Some("payload = 'beta'".into()),
                })
                .await?;
            anyhow::ensure!(
                page.rows.len() == 1,
                "filtered ClickHouse page returned wrong row count"
            );
            anyhow::ensure!(page.rows[0][0] == DbValue::Int(2));
            anyhow::ensure!(page.rows[0][1] == DbValue::Text("beta".into()));
            anyhow::ensure!(driver.count_rows(&table, Some("payload = 'beta'")).await? == 1);
            driver
                .execute_sql(&format!(
                    "CREATE MATERIALIZED VIEW {table}_view ENGINE = MergeTree ORDER BY id AS \
                     SELECT id FROM {table}"
                ))
                .await?;
            let database = config.database.as_deref().unwrap_or("default");
            anyhow::ensure!(
                driver.list_tables(database).await? == tables,
                "the storage of a materialized view is not a table of the user"
            );
            anyhow::ensure!(
                driver
                    .list_views(database)
                    .await?
                    .contains(&format!("{table}_view"))
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        let cleanup = driver
            .execute_sql(&format!(
                "DROP TABLE IF EXISTS {table}_view; DROP TABLE IF EXISTS {table}"
            ))
            .await;
        result.expect("ClickHouse table catalog and paging smoke test");
        cleanup.expect("drop ClickHouse smoke table");
    }

    #[tokio::test]
    #[ignore = "requires TABULA_TEST_CLICKHOUSE_URI pointing to a disposable ClickHouse database"]
    async fn clickhouse_driver_live_escapes_backslashes_in_values_and_names() -> Result<()> {
        let uri = std::env::var("TABULA_TEST_CLICKHOUSE_URI")?;
        let password = url::Url::parse(&uri)?
            .password()
            .map(|password| {
                percent_encoding::percent_decode_str(password)
                    .decode_utf8()
                    .map(|text| text.into_owned())
            })
            .transpose()?;
        let config = ConnectionConfig::from_uri("ClickHouse escaping test", &uri)?;
        let driver = ClickHouseDriver::connect(&config, password.as_deref(), None).await?;
        let kind = DatabaseKind::Clickhouse;
        let table = format!("tabula_it_\\`\"{}", std::process::id());
        let target = crate::db::quote_identifier(&kind, &table);
        let values = [
            r"\",
            r"\' OR 1=1 --",
            r"a\nb",
            "it's",
            "trailing\\",
            "line\nbreak",
        ];
        driver
            .execute_sql(&format!(
                "CREATE TABLE {target} (payload String) ENGINE = Memory"
            ))
            .await?;
        let result = async {
            for value in values {
                let literal = literal(value);
                driver
                    .execute_sql(&format!("INSERT INTO {target} VALUES ({literal})"))
                    .await?;
                let filter = format!("payload = {literal}");
                let page = driver
                    .query_page(PageQueryRequest {
                        table: table.clone(),
                        schema: None,
                        limit: 10,
                        offset: 0,
                        order_by: Vec::new(),
                        where_clause: Some(filter),
                    })
                    .await?;
                anyhow::ensure!(page.rows.len() == 1, "{value:?} matched {:?}", page.rows);
                anyhow::ensure!(page.rows[0][0] == DbValue::Text(value.into()));
            }
            let schema = driver.describe_table(&driver.database, &table).await?;
            anyhow::ensure!(schema.columns.len() == 1);
            anyhow::ensure!(
                driver.estimate_rows(&table).await? == Some(values.len() as u64),
                "the catalog lookup did not find {table:?}"
            );
            Ok(())
        }
        .await;
        driver.execute_sql(&format!("DROP TABLE {target}")).await?;
        result
    }
}
