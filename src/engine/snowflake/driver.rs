//! Pure-Rust Snowflake driver backed by the SQL REST API v2 (`/api/v2/statements`).
//!
//! Authentication uses a Personal Access Token (PAT), OAuth token, or pre-signed
//! JWT key-pair token supplied through the OS keyring or prompt-password dialog.
//! No secrets are written into connection profiles or query logs.
use std::{
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use parking_lot::Mutex;
use reqwest::{StatusCode, header};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use url::Url;

use crate::{
    config::connection::{ConnectionConfig, DatabaseKind},
    db::{
        Column, DatabaseDriver, PageQueryRequest, QueryResultSet, ServerInfo,
        proxy::route_http,
        quote_identifier,
        schema::{ForeignKeySchema, IndexSchema, TableColumn, TableSchema},
        sql_splitter, string_literal,
        value::DbValue,
    },
    i18n::{tf, tr},
    local_file::read_pem,
    state::RawQueryLogger,
};

const MAX_PARTITIONS: usize = 64;
const MAX_POLL_STEPS: usize = 300;
const POLL_INTERVAL: Duration = Duration::from_millis(500);
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_QUERY_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Default)]
struct SnowflakeOptions {
    warehouse: Option<String>,
    role: Option<String>,
    token_type: Option<String>,
}

impl SnowflakeOptions {
    fn parse(raw: Option<&str>) -> Self {
        let mut opts = Self::default();
        if let Some(query) = raw {
            for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
                let value = v.trim();
                if value.is_empty() {
                    continue;
                }
                match k.to_ascii_lowercase().as_str() {
                    "warehouse" => opts.warehouse = Some(value.to_owned()),
                    "role" => opts.role = Some(value.to_owned()),
                    "auth" | "tokentype" | "token_type" => {
                        opts.token_type = match value.to_ascii_uppercase().as_str() {
                            "OAUTH" => Some("OAUTH".into()),
                            "PAT" | "PROGRAMMATIC_ACCESS_TOKEN" => {
                                Some("PROGRAMMATIC_ACCESS_TOKEN".into())
                            }
                            "JWT" | "KEYPAIR_JWT" => Some("KEYPAIR_JWT".into()),
                            _ => None,
                        };
                    }
                    _ => {}
                }
            }
        }
        opts
    }
}

/// Active Snowflake SQL REST API v2 session.
pub struct SnowflakeDriver {
    client: reqwest::Client,
    endpoint: Url,
    token: SecretString,
    token_type: Option<String>,
    database: Option<String>,
    schema: Option<String>,
    warehouse: Option<String>,
    role: Option<String>,
    query_timeout: Duration,
    active_handle: Arc<Mutex<Option<String>>>,
    _ssh_tunnel: Option<Arc<crate::db::ssh_tunnel::SshTunnel>>,
    logger: Option<RawQueryLogger>,
}

impl std::fmt::Debug for SnowflakeDriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SnowflakeDriver")
            .field("endpoint", &self.endpoint.as_str())
            .field("database", &self.database)
            .field("schema", &self.schema)
            .field("warehouse", &self.warehouse)
            .field("role", &self.role)
            .finish_non_exhaustive()
    }
}

impl SnowflakeDriver {
    /// Attach a raw query logger for audit visibility.
    #[must_use]
    pub fn with_query_logger(mut self, logger: RawQueryLogger) -> Self {
        self.logger = Some(logger);
        self
    }

    /// Connect to Snowflake SQL REST API v2 using settings from `config`.
    ///
    /// # Errors
    /// Returns an error if host, TLS certificates, tunnel, proxy, or HTTP client setup fails.
    pub async fn connect(
        config: &ConnectionConfig,
        password: Option<&str>,
        ssh_secret: Option<&SecretString>,
        proxy_password: Option<&SecretString>,
        tunnel_override: Option<SocketAddr>,
    ) -> Result<Self> {
        let host = config
            .host
            .as_deref()
            .context(tr("请填写 Snowflake 账户主机名"))?;
        let token = password
            .filter(|p| !p.trim().is_empty())
            .context(tr("请提供 Snowflake 访问令牌（PAT / OAuth / JWT）"))?;
        let opts = SnowflakeOptions::parse(config.uri_options.as_deref());
        let connect_timeout = config
            .connect_timeout_secs
            .map_or(DEFAULT_CONNECT_TIMEOUT, |s| {
                Duration::from_secs(u64::from(s))
            });
        let query_timeout = config
            .query_timeout_secs
            .map_or(DEFAULT_QUERY_TIMEOUT, |s| Duration::from_secs(u64::from(s)));
        let port = config.port.unwrap_or(443);
        let insecure = matches!(
            config.ssl_mode.to_ascii_lowercase().as_str(),
            "no-verify" | "insecure"
        );
        let scheme = if matches!(
            config.ssl_mode.to_ascii_lowercase().as_str(),
            "disable" | "disabled"
        ) {
            "http"
        } else {
            "https"
        };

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

        let endpoint = build_endpoint(scheme, host, port)?;
        let mut builder = reqwest::Client::builder()
            .connect_timeout(connect_timeout)
            .timeout(query_timeout)
            .redirect(reqwest::redirect::Policy::none());
        if insecure {
            builder = builder.danger_accept_invalid_certs(true);
        }
        builder = route_http(
            builder,
            host,
            tunnel_override.or_else(|| ssh_tunnel.as_ref().map(|t| t.local_addr())),
            config.proxy.as_ref(),
            proxy_password,
        )?;
        if let Some(ca_path) = &config.ssl_ca {
            let ca = read_pem(ca_path)
                .await
                .context(tr("读取 Snowflake TLS CA 证书失败"))?;
            builder = builder.add_root_certificate(
                reqwest::Certificate::from_pem(&ca)
                    .context(tr("解析 Snowflake TLS CA 证书失败"))?,
            );
        }
        if let (Some(cert_path), Some(key_path)) = (&config.ssl_cert, &config.ssl_key) {
            let mut identity = read_pem(cert_path)
                .await
                .context(tr("读取 Snowflake 客户端证书失败"))?;
            identity.push(b'\n');
            identity.extend_from_slice(
                &read_pem(key_path)
                    .await
                    .context(tr("读取 Snowflake 客户端私钥失败"))?,
            );
            builder = builder.identity(
                reqwest::Identity::from_pem(&identity)
                    .context(tr("解析 Snowflake 客户端身份失败"))?,
            );
        } else if config.ssl_cert.is_some() || config.ssl_key.is_some() {
            bail!(tr("Snowflake 双向 TLS 需要同时指定客户端证书和私钥"));
        }

        let client = builder
            .build()
            .context(tr("创建 Snowflake HTTP 客户端失败"))?;
        Ok(Self {
            client,
            endpoint,
            token: SecretString::from(token.to_owned()),
            token_type: opts.token_type,
            database: config.database.clone().filter(|d| !d.is_empty()),
            schema: config.schema.clone().filter(|s| !s.is_empty()),
            warehouse: opts.warehouse,
            role: opts.role,
            query_timeout,
            active_handle: Arc::new(Mutex::new(None)),
            _ssh_tunnel: ssh_tunnel,
            logger: None,
        })
    }

    fn apply_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let mut req = req
            .bearer_auth(self.token.expose_secret())
            .header(header::ACCEPT, "application/json")
            .header(header::USER_AGENT, "Tabula/0.1");
        if let Some(kind) = &self.token_type {
            req = req.header("X-Snowflake-Authorization-Token-Type", kind);
        }
        req
    }

    fn record_log(&self, sql: &str, started: Instant, rows: u64, error: Option<String>) {
        if let Some(logger) = &self.logger {
            logger.record(sql, started.elapsed().as_millis() as u64, rows, error);
        }
    }

    async fn run_statement(&self, sql: &str) -> Result<QueryResultSet> {
        let started = Instant::now();
        let mut payload = json!({
            "statement": sql,
            "timeout": self.query_timeout.as_secs().max(1),
        });
        if let Some(db) = &self.database {
            payload["database"] = Value::String(db.clone());
        }
        if let Some(schema) = &self.schema {
            payload["schema"] = Value::String(schema.clone());
        }
        if let Some(wh) = &self.warehouse {
            payload["warehouse"] = Value::String(wh.clone());
        }
        if let Some(role) = &self.role {
            payload["role"] = Value::String(role.clone());
        }

        let response = self
            .apply_auth(self.client.post(self.endpoint.clone()))
            .json(&payload)
            .send()
            .await
            .context(tr("Snowflake SQL 请求失败"));
        let response = match response {
            Ok(resp) => resp,
            Err(err) => {
                self.record_log(sql, started, 0, Some(err.to_string()));
                return Err(err);
            }
        };
        let status = response.status();
        let body: Value = response
            .json()
            .await
            .context(tr("解析 Snowflake SQL 响应失败"))?;
        if let Some(handle) = body.get("statementHandle").and_then(Value::as_str) {
            *self.active_handle.lock() = Some(handle.to_owned());
        }

        let result = if status == StatusCode::ACCEPTED {
            let handle = body
                .get("statementHandle")
                .and_then(Value::as_str)
                .context(tr("Snowflake 异步响应缺少 statementHandle"))?
                .to_owned();
            self.poll_and_fetch(&handle).await
        } else if status.is_success() {
            self.collect_partitions(&body).await
        } else {
            Err(format_error(status, &body))
        };

        *self.active_handle.lock() = None;
        match &result {
            Ok(set) => self.record_log(sql, started, set.reported_rows(), None),
            Err(err) => self.record_log(sql, started, 0, Some(err.to_string())),
        }
        result
    }

    async fn poll_and_fetch(&self, handle: &str) -> Result<QueryResultSet> {
        let mut url = self.endpoint.clone();
        url.set_path(&format!("/api/v2/statements/{handle}"));
        for _ in 0..MAX_POLL_STEPS {
            tokio::time::sleep(POLL_INTERVAL).await;
            let resp = self
                .apply_auth(self.client.get(url.clone()))
                .send()
                .await
                .context(tr("轮询 Snowflake 语句状态失败"))?;
            let status = resp.status();
            let body: Value = resp
                .json()
                .await
                .context(tr("解析 Snowflake 轮询响应失败"))?;
            if status == StatusCode::ACCEPTED {
                continue;
            }
            if status.is_success() {
                return self.collect_partitions(&body).await;
            }
            return Err(format_error(status, &body));
        }
        bail!(tr("Snowflake 查询等待超时"))
    }

    async fn collect_partitions(&self, body: &Value) -> Result<QueryResultSet> {
        let mut set = decode_statement_response(body)?;
        let partition_count = body
            .pointer("/resultSetMetaData/partitionInfo")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        if partition_count <= 1 {
            return Ok(set);
        }
        let handle = body
            .get("statementHandle")
            .and_then(Value::as_str)
            .context(tr("Snowflake 分区响应缺少 statementHandle"))?;
        let types: Vec<String> = body
            .pointer("/resultSetMetaData/rowType")
            .and_then(Value::as_array)
            .map(|cols| {
                cols.iter()
                    .map(|c| {
                        c.get("type")
                            .and_then(Value::as_str)
                            .unwrap_or("text")
                            .to_ascii_lowercase()
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut rows = Arc::try_unwrap(set.rows).unwrap_or_else(|shared| (*shared).clone());
        let cap = partition_count.min(MAX_PARTITIONS);
        for part in 1..cap {
            let mut url = self.endpoint.clone();
            url.set_path(&format!("/api/v2/statements/{handle}"));
            url.set_query(Some(&format!("partition={part}")));
            let resp = self
                .apply_auth(self.client.get(url))
                .send()
                .await
                .context(tr("读取 Snowflake 分区结果失败"))?;
            let status = resp.status();
            let part_body: Value = resp
                .json()
                .await
                .context(tr("解析 Snowflake 分区 JSON 失败"))?;
            if !status.is_success() {
                return Err(format_error(status, &part_body));
            }
            append_rows(&part_body, &types, &mut rows);
        }
        set.rows = Arc::new(rows);
        Ok(set)
    }

    fn qualified_table(&self, schema: &str, table: &str) -> String {
        let q = |id: &str| quote_identifier(&DatabaseKind::Snowflake, id);
        if !schema.is_empty() {
            format!("{}.{}", q(schema), q(table))
        } else if let Some(default_schema) = &self.schema {
            format!("{}.{}", q(default_schema), q(table))
        } else {
            q(table)
        }
    }
}

fn build_endpoint(scheme: &str, host: &str, port: u16) -> Result<Url> {
    let mut url = Url::parse(&format!("{scheme}://localhost/api/v2/statements"))
        .context(tr("初始化 Snowflake 端点失败"))?;
    url.set_host(Some(host))
        .context(tr("Snowflake 主机名无效"))?;
    url.set_port(Some(port))
        .map_err(|()| anyhow::anyhow!(tr("Snowflake 端口无效")))?;
    Ok(url)
}

fn format_error(status: StatusCode, body: &Value) -> anyhow::Error {
    let code = body
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let message = body
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or(tr("Snowflake 请求失败"));
    anyhow::anyhow!(tf!(
        "Snowflake 错误 ({status} / {code}): {message}",
        "Snowflake error ({status} / {code}): {message}"
    ))
}

fn decode_statement_response(body: &Value) -> Result<QueryResultSet> {
    let meta = body.get("resultSetMetaData");
    let row_type = meta
        .and_then(|m| m.get("rowType"))
        .and_then(Value::as_array);
    let Some(row_type) = row_type else {
        let affected = body
            .pointer("/stats/numRowsInserted")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .saturating_add(
                body.pointer("/stats/numRowsUpdated")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            )
            .saturating_add(
                body.pointer("/stats/numRowsDeleted")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            );
        return Ok(QueryResultSet {
            columns: Vec::new(),
            rows: Arc::new(Vec::new()),
            affected_rows: affected,
        });
    };
    let columns: Vec<Column> = row_type
        .iter()
        .map(|col| Column {
            name: col
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        })
        .collect();
    let types: Vec<String> = row_type
        .iter()
        .map(|col| {
            col.get("type")
                .and_then(Value::as_str)
                .unwrap_or("text")
                .to_ascii_lowercase()
        })
        .collect();
    let mut rows = Vec::new();
    append_rows(body, &types, &mut rows);
    let affected_rows = body
        .pointer("/stats/numRowsInserted")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .saturating_add(
            body.pointer("/stats/numRowsUpdated")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        )
        .saturating_add(
            body.pointer("/stats/numRowsDeleted")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        );
    Ok(QueryResultSet {
        columns,
        rows: Arc::new(rows),
        affected_rows,
    })
}

fn append_rows(body: &Value, types: &[String], out: &mut Vec<Vec<DbValue>>) {
    let Some(data) = body.get("data").and_then(Value::as_array) else {
        return;
    };
    for raw_row in data {
        let Some(cells) = raw_row.as_array() else {
            continue;
        };
        let row = cells
            .iter()
            .enumerate()
            .map(|(i, cell)| {
                let ty = types.get(i).map_or("text", String::as_str);
                decode_cell(cell, ty)
            })
            .collect();
        out.push(row);
    }
}

fn decode_cell(cell: &Value, ty: &str) -> DbValue {
    let Some(text) = cell.as_str() else {
        return match cell {
            Value::Null => DbValue::Null,
            Value::Bool(b) => DbValue::Bool(*b),
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    DbValue::Int(i)
                } else {
                    n.as_f64().map_or(DbValue::Null, DbValue::Float)
                }
            }
            other => DbValue::Json(other.to_string()),
        };
    };
    match ty {
        "fixed" => {
            if let Ok(i) = text.parse::<i64>() {
                DbValue::Int(i)
            } else if let Ok(f) = text.parse::<f64>() {
                DbValue::Float(f)
            } else {
                DbValue::Text(text.to_owned())
            }
        }
        "real" | "float" | "double" => text
            .parse::<f64>()
            .map_or_else(|_| DbValue::Text(text.to_owned()), DbValue::Float),
        "boolean" => DbValue::Bool(text.eq_ignore_ascii_case("true") || text == "1"),
        "date" | "time" | "timestamp_ntz" | "timestamp_ltz" | "timestamp_tz" => {
            DbValue::DateTime(text.to_owned())
        }
        "variant" | "object" | "array" => DbValue::Json(text.to_owned()),
        "binary" => STANDARD
            .decode(text)
            .map_or_else(|_| DbValue::Text(text.to_owned()), DbValue::Bytes),
        _ => DbValue::Text(text.to_owned()),
    }
}

fn sql_str(value: &str) -> String {
    string_literal(&DatabaseKind::Snowflake, value)
}

fn first_col_names(set: &QueryResultSet, target_header: &str) -> Vec<String> {
    let idx = set
        .columns
        .iter()
        .position(|c| c.name.eq_ignore_ascii_case(target_header))
        .unwrap_or(0);
    set.rows
        .iter()
        .filter_map(|r| r.get(idx))
        .filter_map(|v| match v {
            DbValue::Text(s) if !s.is_empty() => Some(s.clone()),
            _ => None,
        })
        .collect()
}

#[async_trait]
impl DatabaseDriver for SnowflakeDriver {
    async fn ping(&self) -> Result<ServerInfo> {
        let set = self.run_statement("SELECT CURRENT_VERSION()").await?;
        let version = set
            .rows
            .first()
            .and_then(|r| r.first())
            .map_or_else(|| "Snowflake".into(), DbValue::display);
        Ok(ServerInfo {
            version: format!("Snowflake {version}"),
        })
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        let set = self.run_statement("SHOW DATABASES").await?;
        Ok(first_col_names(&set, "name"))
    }

    async fn list_schemas(&self) -> Result<Vec<String>> {
        let set = self.run_statement("SHOW SCHEMAS").await?;
        Ok(first_col_names(&set, "name"))
    }

    async fn current_schema(&self) -> Result<Option<String>> {
        let set = self.run_statement("SELECT CURRENT_SCHEMA()").await?;
        Ok(set
            .rows
            .first()
            .and_then(|r| r.first())
            .and_then(|v| match v {
                DbValue::Text(s) if !s.is_empty() => Some(s.clone()),
                _ => None,
            }))
    }

    async fn list_tables(&self, database: &str) -> Result<Vec<String>> {
        let sql = if database.is_empty() {
            "SHOW TABLES".to_owned()
        } else {
            format!(
                "SHOW TABLES IN SCHEMA {}",
                quote_identifier(&DatabaseKind::Snowflake, database)
            )
        };
        let set = self.run_statement(&sql).await?;
        Ok(first_col_names(&set, "name"))
    }

    async fn list_views(&self, database: &str) -> Result<Vec<String>> {
        let sql = if database.is_empty() {
            "SHOW VIEWS".to_owned()
        } else {
            format!(
                "SHOW VIEWS IN SCHEMA {}",
                quote_identifier(&DatabaseKind::Snowflake, database)
            )
        };
        let set = self.run_statement(&sql).await?;
        Ok(first_col_names(&set, "name"))
    }

    async fn list_functions(&self, _database: &str) -> Result<Vec<String>> {
        let set = self.run_statement("SHOW USER FUNCTIONS").await?;
        Ok(first_col_names(&set, "name"))
    }

    async fn describe_table(&self, schema: &str, table: &str) -> Result<TableSchema> {
        let target_schema = if schema.is_empty() {
            self.schema.as_deref().unwrap_or("PUBLIC")
        } else {
            schema
        };
        let col_sql = format!(
            "SELECT COLUMN_NAME, DATA_TYPE, IS_NULLABLE, COLUMN_DEFAULT, COMMENT FROM \
             INFORMATION_SCHEMA.COLUMNS WHERE TABLE_SCHEMA = {} AND TABLE_NAME = {} ORDER BY \
             ORDINAL_POSITION",
            sql_str(target_schema),
            sql_str(table)
        );
        let cols_set = self.run_statement(&col_sql).await?;
        let qualified = self.qualified_table(target_schema, table);

        let mut pk_cols = Vec::new();
        if let Ok(pk_set) = self
            .run_statement(&format!("SHOW PRIMARY KEYS IN TABLE {qualified}"))
            .await
        {
            pk_cols = first_col_names(&pk_set, "column_name");
        }
        let columns: Vec<TableColumn> = cols_set
            .rows
            .iter()
            .filter_map(|r| {
                let name = r.first()?.display();
                let data_type = r.get(1).map_or_else(|| "VARCHAR".into(), DbValue::display);
                let nullable = r
                    .get(2)
                    .is_none_or(|v| !v.display().eq_ignore_ascii_case("NO"));
                let default_value = r.get(3).and_then(|v| match v {
                    DbValue::Null => None,
                    other => Some(other.display()),
                });
                let comment = r.get(4).and_then(|v| match v {
                    DbValue::Null => None,
                    other => {
                        let s = other.display();
                        (!s.is_empty()).then_some(s)
                    }
                });
                Some(TableColumn {
                    primary_key: pk_cols.iter().any(|p| p.eq_ignore_ascii_case(&name)),
                    name,
                    data_type,
                    nullable,
                    default_value,
                    extra: String::new(),
                    comment,
                })
            })
            .collect();

        let mut foreign_keys = Vec::new();
        if let Ok(fk_set) = self
            .run_statement(&format!("SHOW IMPORTED KEYS IN TABLE {qualified}"))
            .await
        {
            let col_idx = |name: &str| {
                fk_set
                    .columns
                    .iter()
                    .position(|c| c.name.eq_ignore_ascii_case(name))
            };
            if let (Some(fk_name), Some(fk_col), Some(pk_tbl), Some(pk_col)) = (
                col_idx("fk_name"),
                col_idx("fk_column_name"),
                col_idx("pk_table_name"),
                col_idx("pk_column_name"),
            ) {
                let pk_sch = col_idx("pk_schema_name");
                let upd = col_idx("update_rule");
                let del = col_idx("delete_rule");
                for row in fk_set.rows.iter() {
                    foreign_keys.push(ForeignKeySchema {
                        name: row.get(fk_name).map_or_else(String::new, DbValue::display),
                        column: row.get(fk_col).map_or_else(String::new, DbValue::display),
                        referenced_table: row
                            .get(pk_tbl)
                            .map_or_else(String::new, DbValue::display),
                        referenced_schema: pk_sch
                            .and_then(|i| row.get(i))
                            .map(DbValue::display)
                            .filter(|s| !s.is_empty()),
                        referenced_column: row
                            .get(pk_col)
                            .map_or_else(String::new, DbValue::display),
                        on_update: upd
                            .and_then(|i| row.get(i))
                            .map_or_else(|| "NO ACTION".into(), DbValue::display),
                        on_delete: del
                            .and_then(|i| row.get(i))
                            .map_or_else(|| "NO ACTION".into(), DbValue::display),
                    });
                }
            }
        }

        let ddl = self
            .run_statement(&format!("SELECT GET_DDL('TABLE', {})", sql_str(&qualified)))
            .await
            .ok()
            .and_then(|s| s.rows.first().and_then(|r| r.first()).map(DbValue::display))
            .unwrap_or_default();

        Ok(TableSchema {
            name: table.to_owned(),
            columns,
            indexes: Vec::<IndexSchema>::new(),
            foreign_keys,
            ddl,
        })
    }

    async fn describe_view(&self, schema: &str, view: &str) -> Result<String> {
        let qualified = self.qualified_table(schema, view);
        let set = self
            .run_statement(&format!("SELECT GET_DDL('VIEW', {})", sql_str(&qualified)))
            .await?;
        set.rows
            .first()
            .and_then(|r| r.first())
            .map(DbValue::display)
            .context(tr("未找到视图 DDL"))
    }

    async fn execute_sql(&self, sql: &str) -> Result<Vec<QueryResultSet>> {
        let statements = sql_splitter::split_sql_with_kind(sql, Some(&DatabaseKind::Snowflake));
        let mut results = Vec::with_capacity(statements.len());
        let total = statements.len();
        for (i, stmt) in statements.into_iter().enumerate() {
            let res = crate::db::batch_step(self.run_statement(&stmt).await, i, total)?;
            results.push(res);
        }
        Ok(results)
    }

    async fn execute_transaction(&self, statements: &[String]) -> Result<u64> {
        let mut affected = 0u64;
        self.run_statement("BEGIN").await?;
        for stmt in statements {
            match self.run_statement(stmt).await {
                Ok(res) => {
                    affected = affected.saturating_add(res.affected_rows);
                }
                Err(err) => {
                    let _ = self.run_statement("ROLLBACK").await;
                    return Err(err);
                }
            }
        }
        self.run_statement("COMMIT").await?;
        Ok(affected)
    }

    async fn query_page(&self, req: PageQueryRequest) -> Result<QueryResultSet> {
        let sql = crate::db::page_query_sql(&DatabaseKind::Snowflake, &req);
        self.run_statement(&sql).await
    }

    async fn count_rows(&self, table: &str, where_clause: Option<&str>) -> Result<u64> {
        let sql = crate::db::count_query_sql(&DatabaseKind::Snowflake, table, where_clause);
        let set = self.run_statement(&sql).await?;
        set.rows
            .first()
            .and_then(|r| r.first())
            .and_then(|v| match v {
                DbValue::Int(n) => u64::try_from(*n).ok(),
                DbValue::Text(s) => s.parse::<u64>().ok(),
                _ => None,
            })
            .context(tr("无法读取 Snowflake 行数"))
    }

    async fn cancel_running_query(&self) -> Result<()> {
        let handle = self.active_handle.lock().clone();
        let Some(handle) = handle else {
            return Ok(());
        };
        let mut url = self.endpoint.clone();
        url.set_path(&format!("/api/v2/statements/{handle}/cancel"));
        let _ = self.apply_auth(self.client.post(url)).send().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use serde_json::json;

    use super::{SnowflakeOptions, build_endpoint, decode_statement_response};
    use crate::db::value::DbValue;

    #[test]
    fn test_should_parse_snowflake_uri_options_and_endpoint() -> Result<()> {
        let opts = SnowflakeOptions::parse(Some("warehouse=COMPUTE_WH&role=ANALYST&auth=pat"));
        assert_eq!(opts.warehouse.as_deref(), Some("COMPUTE_WH"));
        assert_eq!(opts.role.as_deref(), Some("ANALYST"));
        assert_eq!(
            opts.token_type.as_deref(),
            Some("PROGRAMMATIC_ACCESS_TOKEN")
        );

        let url = build_endpoint("https", "acct.snowflakecomputing.com", 443)?;
        assert_eq!(
            url.as_str(),
            "https://acct.snowflakecomputing.com/api/v2/statements"
        );
        Ok(())
    }

    #[test]
    fn test_should_decode_typed_snowflake_rows_and_nulls() -> Result<()> {
        let body = json!({
            "resultSetMetaData": {
                "rowType": [
                    { "name": "ID", "type": "fixed" },
                    { "name": "SCORE", "type": "real" },
                    { "name": "ACTIVE", "type": "boolean" },
                    { "name": "PAYLOAD", "type": "variant" },
                    { "name": "NOTE", "type": "text" },
                    { "name": "BIN", "type": "binary" }
                ]
            },
            "data": [
                ["42", "3.5", "true", "{\"a\":1}", null, "aGVsbG8="]
            ]
        });
        let set = decode_statement_response(&body)?;
        assert_eq!(set.columns.len(), 6);
        assert_eq!(set.rows.len(), 1);
        let row = &set.rows[0];
        assert!(matches!(row[0], DbValue::Int(42)));
        assert!(matches!(row[1], DbValue::Float(f) if (f - 3.5).abs() < f64::EPSILON));
        assert!(matches!(row[2], DbValue::Bool(true)));
        assert!(matches!(&row[3], DbValue::Json(j) if j == "{\"a\":1}"));
        assert!(matches!(row[4], DbValue::Null));
        assert!(matches!(&row[5], DbValue::Bytes(b) if b == b"hello"));
        Ok(())
    }

    #[test]
    fn test_should_decode_snowflake_dml_affected_counts() -> Result<()> {
        let body = json!({
            "stats": { "numRowsInserted": 3, "numRowsUpdated": 2, "numRowsDeleted": 1 }
        });
        let set = decode_statement_response(&body)?;
        assert!(set.columns.is_empty());
        assert_eq!(set.affected_rows, 6);
        Ok(())
    }
}
