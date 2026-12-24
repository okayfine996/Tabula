//! Oracle through one of three backends:
//!
//! 1. **Native** (`mode=native`, the default for `oracle://` listeners): Oracle's own pure-Rust
//!    thin driver. No Instant Client is needed.
//! 2. **ORDS** (`mode=ords`): the REST-enabled SQL endpoint `/ords/<schema>/_/sql`.
//! 3. **ODBC** (`dsn=<registered_dsn>`): a system data source with the Oracle catalog queries
//!    below.
use std::{
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;
pub(crate) use native::Dedicated;
use native::{Native, Settings, UnsupportedColumn};
use oracledb::{AUTH_MODE_DEFAULT, AUTH_MODE_SYSDBA, AUTH_MODE_SYSOPER, Config};
use reqwest::header;
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use url::Url;

use crate::{
    config::connection::{ConnectionConfig, DatabaseKind},
    db::{
        Column, DatabaseDriver, PageQueryRequest, QueryResultSet, ServerInfo, Transaction,
        proxy::route_http, quote_identifier, schema::TableSchema, sql_splitter, value::DbValue,
    },
    engine::odbc::driver::OdbcDriver,
    i18n::{tf, tr},
    local_file::read_pem,
    state::RawQueryLogger,
};

mod catalog;
#[cfg(test)]
mod feature_tests;
pub(crate) mod literal;
mod native;
#[cfg(test)]
mod tests;
mod values;

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_QUERY_TIMEOUT: Duration = Duration::from_secs(120);

enum Backend {
    Native {
        sessions: Native,
        _ssh_tunnel: Option<crate::db::ssh_tunnel::SshTunnel>,
    },
    Ords {
        client: reqwest::Client,
        endpoint: Url,
        username: Option<String>,
        password: Option<SecretString>,
        _ssh_tunnel: Option<Arc<crate::db::ssh_tunnel::SshTunnel>>,
    },
    Odbc(OdbcDriver),
}

/// Oracle database driver exposing unified catalog metadata across ORDS and ODBC backends.
pub struct OracleDriver {
    backend: Backend,
    schema: String,
    logger: Option<RawQueryLogger>,
}

impl std::fmt::Debug for OracleDriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OracleDriver")
            .field("schema", &self.schema)
            .field(
                "mode",
                &match self.backend {
                    Backend::Native { .. } => "native",
                    Backend::Ords { .. } => "ords",
                    Backend::Odbc(_) => "odbc",
                },
            )
            .finish_non_exhaustive()
    }
}

fn oracle_uri_option(raw: Option<&str>, key: &str) -> Option<String> {
    let query = raw?;
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.into_owned())
        .filter(|v| !v.trim().is_empty())
}

/// Whether the profile reaches Oracle over HTTP, where the HTTP client handles proxies itself.
///
/// Profiles saved before the native backend existed have no `mode`. The ones that worked used an
/// HTTPS scheme or an HTTP port.
pub fn uses_ords(config: &ConnectionConfig) -> bool {
    let options = config.uri_options.as_deref();
    match oracle_uri_option(options, "mode").as_deref() {
        Some(mode) if mode.eq_ignore_ascii_case("ords") => true,
        Some(_) => false,
        None => {
            oracle_uri_option(options, "dsn").is_none()
                && (config.uri_scheme.as_deref() == Some("oracles")
                    || matches!(config.port, Some(443 | 8080 | 8443)))
        }
    }
}

/// Builds the address in Oracle's descriptor syntax.
///
/// Every value comes from the profile, so characters with a meaning in the syntax are refused.
fn connect_descriptor(config: &ConnectionConfig, address: Option<SocketAddr>) -> Result<String> {
    let options = config.uri_options.as_deref();
    let checked = |label: &str, value: &str| -> Result<String> {
        let value = value.trim();
        ensure!(
            !value.is_empty()
                && value.len() <= 512
                && value.bytes().all(|byte| byte.is_ascii_alphanumeric()
                    || matches!(byte, b'.' | b'-' | b'_' | b'$' | b'#' | b':' | b'[' | b']')),
            tf!(
                "{label}为空或包含无效字符",
                "{label} is empty or has invalid characters"
            )
        );
        Ok(value.trim_matches(['[', ']']).to_owned())
    };
    let tls = match config.ssl_mode.to_ascii_lowercase().as_str() {
        "disable" | "disabled" | "allow" | "prefer" | "preferred" => false,
        "no-verify" | "insecure" => {
            bail!(tr(
                "Oracle 直连始终验证服务器证书，不能使用跳过验证的 TLS 模式"
            ))
        }
        _ => true,
    };
    ensure!(
        !(tls && address.is_some()),
        tr("经过隧道或代理时，Oracle 直连无法核对服务器证书的主机名。请关闭 TLS，由 SSH 加密传输")
    );
    let (host, port) = match address {
        Some(address) => (address.ip().to_string(), address.port()),
        None => (
            checked(
                tr("Oracle 主机名"),
                config.host.as_deref().unwrap_or_default(),
            )?,
            config.port.unwrap_or(if tls { 2484 } else { 1521 }),
        ),
    };
    let database = config.database.as_deref().unwrap_or_default();
    let target = if let Some(sid) = oracle_uri_option(options, "sid") {
        format!("(SID={})", checked("SID", &sid)?)
    } else {
        format!("(SERVICE_NAME={})", checked(tr("服务名"), database)?)
    };
    let protocol = if tls { "TCPS" } else { "TCP" };
    Ok(format!(
        "(DESCRIPTION=(ADDRESS=(PROTOCOL={protocol})(HOST={host})(PORT={port}))(CONNECT_DATA={target}))"
    ))
}

/// Writes the configured certificates in the wallet layout that the driver reads.
async fn wallet(config: &ConnectionConfig) -> Result<Option<tempfile::TempDir>> {
    let mut pem = zeroize::Zeroizing::new(Vec::new());
    for path in [&config.ssl_key, &config.ssl_cert, &config.ssl_ca]
        .into_iter()
        .flatten()
    {
        pem.extend_from_slice(
            &read_pem(path)
                .await
                .context(tr("读取 Oracle TLS 证书失败"))?,
        );
        pem.push(b'\n');
    }
    ensure!(
        config.ssl_cert.is_some() == config.ssl_key.is_some(),
        tr("Oracle 双向 TLS 需要同时指定客户端证书和私钥")
    );
    if pem.is_empty() {
        return Ok(None);
    }
    // A temporary directory is readable by its owner only.
    let directory = tempfile::tempdir()?;
    tokio::fs::write(directory.path().join("ewallet.pem"), &pem).await?;
    Ok(Some(directory))
}

fn build_ords_endpoint(config: &ConnectionConfig) -> Result<Url> {
    let host = config
        .host
        .as_deref()
        .context(tr("请填写 Oracle ORDS 主机名"))?;
    let secure = config.uri_scheme.as_deref() == Some("oracles")
        || matches!(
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
    let scheme = if secure { "https" } else { "http" };
    let port = config.port.unwrap_or(if secure { 443 } else { 8080 });
    let schema = config
        .schema
        .as_deref()
        .or(config.username.as_deref())
        .unwrap_or("")
        .trim();
    let path = if schema.is_empty() {
        "/ords/_/sql".to_owned()
    } else {
        format!("/ords/{}/_/sql", schema.to_ascii_lowercase())
    };
    let mut url = Url::parse(&format!("{scheme}://localhost{path}"))
        .context(tr("初始化 Oracle ORDS 端点失败"))?;
    url.set_host(Some(host)).context(tr("Oracle 主机名无效"))?;
    url.set_port(Some(port))
        .map_err(|()| anyhow::anyhow!(tr("Oracle 端口无效")))?;
    Ok(url)
}

impl OracleDriver {
    /// Attach a raw query logger.
    #[must_use]
    pub fn with_query_logger(mut self, logger: RawQueryLogger) -> Self {
        self.logger = Some(logger);
        self
    }

    /// Connect to Oracle using ORDS REST SQL or a system ODBC DSN specified via `dsn=...`.
    ///
    /// # Errors
    /// Returns an error if options, TLS certificates, tunnel, proxy, or connection setup fails.
    pub async fn connect(
        config: &ConnectionConfig,
        password: Option<&str>,
        ssh_secret: Option<&SecretString>,
        proxy_password: Option<&SecretString>,
        tunnel_override: Option<SocketAddr>,
    ) -> Result<Self> {
        let schema = config
            .schema
            .clone()
            .or_else(|| config.username.clone())
            .unwrap_or_default()
            .to_ascii_uppercase();

        if let Some(dsn) = oracle_uri_option(config.uri_options.as_deref(), "dsn") {
            let mut odbc_cfg = config.clone();
            odbc_cfg.kind = DatabaseKind::Odbc;
            odbc_cfg.database = Some(dsn);
            odbc_cfg.ssh_tunnel = None;
            odbc_cfg.proxy = None;
            odbc_cfg.http_tunnel = None;
            odbc_cfg.host = None;
            odbc_cfg.port = None;
            odbc_cfg.uri_options = None;
            let odbc = OdbcDriver::connect(&odbc_cfg, password).await?;
            return Ok(Self {
                backend: Backend::Odbc(odbc),
                schema,
                logger: None,
            });
        }

        if !uses_ords(config) {
            return Self::connect_native(config, password, ssh_secret, tunnel_override).await;
        }

        let host = config
            .host
            .as_deref()
            .context(tr("请填写 Oracle 主机名（或设置 dsn= 系统数据源）"))?;
        let endpoint = build_ords_endpoint(config)?;
        let connect_timeout = config
            .connect_timeout_secs
            .map_or(DEFAULT_CONNECT_TIMEOUT, |s| {
                Duration::from_secs(u64::from(s))
            });
        let query_timeout = config
            .query_timeout_secs
            .map_or(DEFAULT_QUERY_TIMEOUT, |s| Duration::from_secs(u64::from(s)));
        let port = endpoint
            .port_or_known_default()
            .context(tr("Oracle 端口无效"))?;
        let insecure = matches!(
            config.ssl_mode.to_ascii_lowercase().as_str(),
            "no-verify" | "insecure"
        );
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
                .context(tr("读取 Oracle TLS CA 证书失败"))?;
            builder = builder.add_root_certificate(
                reqwest::Certificate::from_pem(&ca).context(tr("解析 Oracle TLS CA 证书失败"))?,
            );
        }
        if let (Some(cert_path), Some(key_path)) = (&config.ssl_cert, &config.ssl_key) {
            let mut identity = read_pem(cert_path)
                .await
                .context(tr("读取 Oracle 客户端证书失败"))?;
            identity.push(b'\n');
            identity.extend_from_slice(
                &read_pem(key_path)
                    .await
                    .context(tr("读取 Oracle 客户端私钥失败"))?,
            );
            builder = builder.identity(
                reqwest::Identity::from_pem(&identity).context(tr("解析 Oracle 客户端身份失败"))?,
            );
        } else if config.ssl_cert.is_some() || config.ssl_key.is_some() {
            bail!(tr("Oracle 双向 TLS 需要同时指定客户端证书和私钥"));
        }
        let client = builder.build().context(tr("创建 Oracle ORDS 客户端失败"))?;
        Ok(Self {
            backend: Backend::Ords {
                client,
                endpoint,
                username: config.username.clone(),
                password: password.map(|p| SecretString::from(p.to_owned())),
                _ssh_tunnel: ssh_tunnel,
            },
            schema,
            logger: None,
        })
    }

    async fn connect_native(
        config: &ConnectionConfig,
        password: Option<&str>,
        ssh_secret: Option<&SecretString>,
        tunnel_override: Option<SocketAddr>,
    ) -> Result<Self> {
        let timeout = config
            .connect_timeout_secs
            .map_or(DEFAULT_CONNECT_TIMEOUT, |s| {
                Duration::from_secs(u64::from(s))
            });
        let host = config.host.as_deref().context(tr("请填写 Oracle 主机名"))?;
        let ssh_tunnel = if let Some(ssh) = &config.ssh_tunnel {
            let opening = crate::db::ssh_tunnel::SshTunnel::open(
                ssh,
                ssh_secret,
                host,
                config.port.unwrap_or(1521),
            );
            Some(
                tokio::time::timeout(timeout, opening)
                    .await
                    .context(tr("SSH 隧道连接超时"))??,
            )
        } else {
            None
        };
        let address = tunnel_override.or_else(|| ssh_tunnel.as_ref().map(|t| t.local_addr()));
        let role = oracle_uri_option(config.uri_options.as_deref(), "role");
        let role = match role.as_deref().map(str::to_ascii_lowercase).as_deref() {
            None | Some("default" | "normal") => AUTH_MODE_DEFAULT,
            Some("sysdba") => AUTH_MODE_SYSDBA,
            Some("sysoper") => AUTH_MODE_SYSOPER,
            Some(other) => bail!(tf!(
                "不支持的 Oracle 登录角色「{other}」",
                "Unsupported Oracle sign-in role \"{other}\""
            )),
        };
        let mut options = Config::default()
            .set_credentials(
                config
                    .username
                    .as_deref()
                    .context(tr("请填写 Oracle 用户名"))?,
                password.unwrap_or_default(),
            )
            .set_auth_mode(role)
            .set_transport_connect_timeout(Some(timeout))
            .set_program("Tabula")?
            .set_connect_string(&connect_descriptor(config, address)?)
            .context(tr("Oracle 连接地址无效"))?;
        let wallet = wallet(config).await?;
        if let Some(directory) = &wallet {
            options = options.set_wallet_location(directory.path().to_string_lossy());
        }
        let open = |schema: Option<String>| Settings {
            config: options.clone(),
            schema,
            init_sql: config.init_sql.clone(),
            query_timeout: config
                .query_timeout_secs
                .map(|s| Duration::from_secs(u64::from(s))),
            read_only: config.read_only,
            wallet: None,
        };
        let requested = config
            .schema
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        // The catalog stores unquoted names in upper case. Accept what the user typed.
        let schema = if let Some(name) = requested {
            let probe = Native::connect(open(None)).await?;
            let found = probe
                .read(
                    &format!(
                        "SELECT USERNAME FROM ALL_USERS WHERE USERNAME IN ({}, {}) ORDER BY CASE \
                         WHEN USERNAME = {} THEN 0 ELSE 1 END",
                        ora_lit(name),
                        ora_lit(&name.to_uppercase()),
                        ora_lit(name)
                    ),
                    None,
                )
                .await?;
            Some(
                single_col_list(&found)
                    .into_iter()
                    .next()
                    .with_context(|| {
                        tf!(
                            "Oracle 中没有模式「{name}」",
                            "Oracle has no schema \"{name}\""
                        )
                    })?,
            )
        } else {
            None
        };
        let mut settings = open(schema);
        settings.wallet = wallet;
        let mut driver = Self {
            backend: Backend::Native {
                sessions: Native::connect(settings).await?,
                _ssh_tunnel: ssh_tunnel,
            },
            schema: String::new(),
            logger: None,
        };
        driver.schema = driver
            .current_schema()
            .await?
            .context(tr("无法读取当前 Oracle 模式"))?;
        Ok(driver)
    }

    /// The owner to use in catalog queries. Callers pass names as the catalog stores them, except
    /// for the schema typed in the connection form.
    fn owner<'a>(&'a self, requested: &'a str) -> &'a str {
        if requested.is_empty() || requested.eq_ignore_ascii_case(&self.schema) {
            &self.schema
        } else {
            requested
        }
    }

    /// Whether this connection has Oracle sessions of its own. ORDS and ODBC do not.
    pub(crate) fn has_native_sessions(&self) -> bool {
        matches!(self.backend, Backend::Native { .. })
    }

    fn sessions(&self) -> Result<&Native> {
        match &self.backend {
            Backend::Native { sessions, .. } => Ok(sessions),
            Backend::Ords { .. } | Backend::Odbc(_) => bail!(tr("此功能需要 Oracle 直连")),
        }
    }

    pub(crate) fn is_read_only(&self) -> Result<bool> {
        Ok(self.sessions()?.read_only())
    }

    /// Opens a session that no other feature uses.
    pub(crate) async fn dedicated(&self, timeout: Option<Duration>) -> Result<Dedicated> {
        self.sessions()?.dedicated(timeout).await
    }

    /// Reads the catalog without touching the editor session.
    pub(crate) async fn catalog_rows(&self, sql: &str) -> Result<QueryResultSet> {
        self.run_one(sql).await
    }

    fn record_log(&self, sql: &str, started: Instant, rows: u64, error: Option<String>) {
        if let Some(logger) = &self.logger {
            logger.record(sql, started.elapsed().as_millis() as u64, rows, error);
        }
    }

    async fn run_one(&self, sql: &str) -> Result<QueryResultSet> {
        let started = Instant::now();
        let result = match &self.backend {
            Backend::Native { sessions, .. } => {
                return sessions.read(sql, self.logger.clone()).await;
            }
            Backend::Odbc(driver) => driver
                .execute_sql(sql)
                .await?
                .into_iter()
                .next()
                .ok_or_else(|| anyhow::anyhow!(tr("Oracle 查询没有返回结果"))),
            Backend::Ords {
                client,
                endpoint,
                username,
                password,
                ..
            } => {
                let mut req = client
                    .post(endpoint.clone())
                    .header(header::CONTENT_TYPE, "application/sql")
                    .header(header::ACCEPT, "application/json")
                    .body(sql.to_owned());
                if let Some(user) = username.as_deref().filter(|u| !u.is_empty()) {
                    req = req.basic_auth(user, password.as_ref().map(ExposeSecret::expose_secret));
                } else if let Some(token) = password {
                    req = req.bearer_auth(token.expose_secret());
                }
                let resp = req.send().await.context(tr("Oracle ORDS 请求失败"))?;
                let status = resp.status();
                let body: Value = resp.json().await.context(tr("解析 Oracle ORDS 响应失败"))?;
                if !status.is_success() {
                    let msg = body
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or(tr("Oracle ORDS 执行失败"));
                    bail!(tf!(
                        "Oracle 错误 ({status}): {msg}",
                        "Oracle error ({status}): {msg}"
                    ));
                }
                decode_ords_response(&body)
            }
        };
        match &result {
            Ok(set) => self.record_log(sql, started, set.reported_rows(), None),
            Err(err) => self.record_log(sql, started, 0, Some(err.to_string())),
        }
        result
    }
}

fn decode_ords_response(body: &Value) -> Result<QueryResultSet> {
    let items = body
        .get("items")
        .and_then(Value::as_array)
        .context(tr("Oracle ORDS 响应缺少 items"))?;
    let Some(first) = items.first() else {
        return Ok(QueryResultSet {
            columns: Vec::new(),
            rows: Arc::new(Vec::new()),
            affected_rows: 0,
        });
    };
    if let Some(err_code) = first.get("errorCode").and_then(Value::as_i64)
        && err_code != 0
    {
        let details = first
            .get("errorDetails")
            .and_then(Value::as_str)
            .unwrap_or(tr("Oracle SQL 错误"));
        bail!("ORA-{err_code:05}: {details}");
    }
    let Some(result_set) = first.get("resultSet") else {
        let affected = first
            .get("response")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(Value::as_str)
            .and_then(|s| s.split_whitespace().next())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        return Ok(QueryResultSet {
            columns: Vec::new(),
            rows: Arc::new(Vec::new()),
            affected_rows: affected,
        });
    };
    let metadata = result_set
        .get("metadata")
        .and_then(Value::as_array)
        .context(tr("Oracle ORDS 结果集缺少 metadata"))?;
    let columns: Vec<Column> = metadata
        .iter()
        .map(|col| Column {
            name: col
                .get("columnName")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        })
        .collect();
    let mut rows = Vec::new();
    if let Some(data_items) = result_set.get("items").and_then(Value::as_array) {
        for obj in data_items {
            let row = columns
                .iter()
                .map(|c| {
                    let key = c.name.to_ascii_lowercase();
                    let val = obj.get(&c.name).or_else(|| obj.get(&key));
                    match val {
                        None | Some(Value::Null) => DbValue::Null,
                        Some(Value::Bool(b)) => DbValue::Bool(*b),
                        Some(Value::Number(n)) => {
                            if let Some(i) = n.as_i64() {
                                DbValue::Int(i)
                            } else {
                                n.as_f64().map_or(DbValue::Null, DbValue::Float)
                            }
                        }
                        Some(Value::String(s)) => DbValue::Text(s.clone()),
                        Some(other) => DbValue::Json(other.to_string()),
                    }
                })
                .collect();
            rows.push(row);
        }
    }
    Ok(QueryResultSet {
        columns,
        rows: Arc::new(rows),
        affected_rows: 0,
    })
}

fn ora_lit(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn count(value: &DbValue) -> Option<u64> {
    match value {
        DbValue::Int(n) => u64::try_from(*n).ok(),
        DbValue::Float(f) if f.is_finite() && *f >= 0.0 => Some(*f as u64),
        DbValue::Text(s) => s.parse::<u64>().ok(),
        _ => None,
    }
}

fn single_col_list(set: &QueryResultSet) -> Vec<String> {
    set.rows
        .iter()
        .filter_map(|r| r.first())
        .filter_map(|v| match v {
            DbValue::Text(s) if !s.is_empty() => Some(s.clone()),
            _ => None,
        })
        .collect()
}

#[async_trait]
impl DatabaseDriver for OracleDriver {
    async fn ping(&self) -> Result<ServerInfo> {
        let sql = "SELECT BANNER FROM V$VERSION FETCH FIRST 1 ROWS ONLY";
        let version = match self.run_one(sql).await {
            Ok(set) => set
                .rows
                .first()
                .and_then(|r| r.first())
                .map_or_else(|| "Oracle".into(), DbValue::display),
            Err(_) => {
                let _ = self.run_one("SELECT 1 FROM DUAL").await?;
                "Oracle".into()
            }
        };
        Ok(ServerInfo { version })
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        self.list_schemas().await
    }

    async fn list_schemas(&self) -> Result<Vec<String>> {
        let set = self
            .run_one("SELECT USERNAME FROM ALL_USERS ORDER BY USERNAME")
            .await?;
        Ok(single_col_list(&set))
    }

    async fn current_schema(&self) -> Result<Option<String>> {
        let set = self
            .run_one("SELECT SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') FROM DUAL")
            .await?;
        Ok(set
            .rows
            .first()
            .and_then(|r| r.first())
            .and_then(|v| match v {
                DbValue::Text(s) if !s.is_empty() => Some(s.clone()),
                _ => None,
            }))
    }

    async fn list_tables(&self, owner: &str) -> Result<Vec<String>> {
        // Leave out the storage tables behind other objects and dropped tables.
        let set = self
            .run_one(&format!(
                "SELECT t.TABLE_NAME FROM ALL_TABLES t WHERE t.OWNER = {0} AND t.DROPPED = 'NO' \
                 AND t.NESTED = 'NO' AND t.SECONDARY = 'N' AND (t.IOT_TYPE IS NULL OR t.IOT_TYPE \
                 = 'IOT') AND NOT EXISTS (SELECT 1 FROM ALL_MVIEWS m WHERE m.OWNER = {0} AND \
                 m.CONTAINER_NAME = t.TABLE_NAME) ORDER BY t.TABLE_NAME",
                ora_lit(self.owner(owner))
            ))
            .await?;
        Ok(single_col_list(&set))
    }

    async fn list_views(&self, owner: &str) -> Result<Vec<String>> {
        let owner = self.owner(owner);
        let sql = if owner.is_empty() {
            "SELECT VIEW_NAME FROM USER_VIEWS ORDER BY VIEW_NAME".to_owned()
        } else {
            format!(
                "SELECT VIEW_NAME FROM ALL_VIEWS WHERE OWNER = {} ORDER BY VIEW_NAME",
                ora_lit(owner)
            )
        };
        Ok(single_col_list(&self.run_one(&sql).await?))
    }

    async fn list_indexes(&self, owner: &str) -> Result<Vec<String>> {
        let owner = self.owner(owner);
        let sql = if owner.is_empty() {
            "SELECT INDEX_NAME FROM USER_INDEXES ORDER BY INDEX_NAME".to_owned()
        } else {
            format!(
                "SELECT INDEX_NAME FROM ALL_INDEXES WHERE OWNER = {} ORDER BY INDEX_NAME",
                ora_lit(owner)
            )
        };
        Ok(single_col_list(&self.run_one(&sql).await?))
    }

    async fn list_functions(&self, owner: &str) -> Result<Vec<String>> {
        let owner = self.owner(owner);
        let sql = if owner.is_empty() {
            "SELECT OBJECT_NAME FROM USER_OBJECTS WHERE OBJECT_TYPE IN ('FUNCTION', 'PROCEDURE') \
             ORDER BY OBJECT_NAME"
                .to_owned()
        } else {
            format!(
                "SELECT OBJECT_NAME FROM ALL_OBJECTS WHERE OWNER = {} AND OBJECT_TYPE IN \
                 ('FUNCTION', 'PROCEDURE') ORDER BY OBJECT_NAME",
                ora_lit(owner)
            )
        };
        Ok(single_col_list(&self.run_one(&sql).await?))
    }

    async fn describe_table(&self, schema: &str, table: &str) -> Result<TableSchema> {
        self.describe(schema, table, false).await
    }

    async fn describe_for_dump(
        &self,
        namespace: &str,
        table: &str,
        _include_data: bool,
    ) -> Result<(TableSchema, Vec<String>)> {
        let schema = self.describe(namespace, table, true).await?;
        let constraints = self.foreign_key_ddl(self.owner(namespace), table).await?;
        Ok((schema, constraints))
    }

    async fn estimate_rows(&self, table: &str) -> Result<Option<u64>> {
        let set = self
            .run_one(&format!(
                "SELECT NUM_ROWS FROM ALL_TABLES WHERE OWNER = {} AND TABLE_NAME = {}",
                ora_lit(&self.schema),
                ora_lit(table)
            ))
            .await?;
        Ok(set.rows.first().and_then(|row| row.first()).and_then(count))
    }

    async fn describe_view(&self, schema: &str, view: &str) -> Result<String> {
        self.view_ddl(self.owner(schema), view).await
    }

    fn oracle(&self) -> Option<&OracleDriver> {
        Some(self)
    }

    fn editor_transaction(&self) -> Transaction {
        match &self.backend {
            Backend::Native { sessions, .. } => sessions.transaction(),
            Backend::Ords { .. } | Backend::Odbc(_) => Transaction::Idle,
        }
    }

    /// ORDS commits each request, and generic ODBC sessions do not expose transactions.
    fn supports_transactions(&self) -> bool {
        matches!(self.backend, Backend::Native { .. })
    }

    async fn execute_object_sql(&self, sql: &str) -> Result<Vec<QueryResultSet>> {
        ensure!(
            !self.editor_transaction().is_open(),
            tr("Oracle 的结构变更可能等待未提交的事务，请先提交或回滚")
        );
        self.execute_sql(sql).await
    }

    async fn execute_sql(&self, sql: &str) -> Result<Vec<QueryResultSet>> {
        if let Backend::Native { sessions, .. } = &self.backend {
            return sessions.script(sql, self.logger.clone()).await;
        }
        let statements = sql_splitter::split_sql_with_kind(sql, Some(&DatabaseKind::Oracle));
        let mut results = Vec::with_capacity(statements.len());
        let total = statements.len();
        for (i, stmt) in statements.into_iter().enumerate() {
            let res = crate::db::batch_step(self.run_one(&stmt).await, i, total)?;
            results.push(res);
        }
        Ok(results)
    }

    async fn execute_transaction(&self, statements: &[String]) -> Result<u64> {
        match &self.backend {
            Backend::Odbc(_) => bail!(tr("ODBC 后端的 Oracle 连接暂不支持原子事务写入")),
            Backend::Ords { .. } => {
                bail!(tr(
                    "ORDS 逐条提交请求，无法保证原子写入。请改用 Oracle 直连后再编辑数据"
                ))
            }
            Backend::Native { sessions, .. } => {
                sessions.apply(statements, self.logger.clone()).await
            }
        }
    }

    async fn query_page(&self, req: PageQueryRequest) -> Result<QueryResultSet> {
        let mut req = req;
        if req.schema.is_none() && !self.schema.is_empty() {
            req.schema = Some(self.schema.clone());
        }
        let sql = crate::db::page_query_sql(&DatabaseKind::Oracle, &req);
        let page = match self.run_one(&sql).await {
            Err(error) if error.downcast_ref::<UnsupportedColumn>().is_some() => {
                self.readable_page(&req, &sql).await?
            }
            result => result?,
        };
        match self.backend {
            Backend::Native { .. } => self.restore_empty_lobs(&req, &sql, page).await,
            Backend::Ords { .. } | Backend::Odbc(_) => Ok(page),
        }
    }

    async fn count_rows(&self, table: &str, where_clause: Option<&str>) -> Result<u64> {
        let target = if self.schema.is_empty() {
            quote_identifier(&DatabaseKind::Oracle, table)
        } else {
            format!(
                "{}.{}",
                quote_identifier(&DatabaseKind::Oracle, &self.schema),
                quote_identifier(&DatabaseKind::Oracle, table)
            )
        };
        let filter = where_clause
            .filter(|c| !c.trim().is_empty())
            .map(|c| format!(" WHERE {c}"))
            .unwrap_or_default();
        let sql = format!("SELECT COUNT(*) FROM {target}{filter}");
        let set = self.run_one(&sql).await?;
        set.rows
            .first()
            .and_then(|r| r.first())
            .and_then(count)
            .context(tr("无法读取 Oracle 行数"))
    }

    async fn cancel_running_query(&self) -> Result<()> {
        match &self.backend {
            Backend::Odbc(driver) => driver.cancel_running_query().await,
            Backend::Native { sessions, .. } => sessions.cancel().await,
            Backend::Ords { .. } => Ok(()),
        }
    }
}
