use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result};
use chrono::Utc;
use parking_lot::Mutex;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::{
    dirs::project_dirs,
    http_tunnel::HttpTunnelConfig,
    proxy::ProxyConfig,
    ssh::{SshTunnelConfig, is_ssh_option},
};
use crate::{
    engine::{DataModel, Namespace, Transport},
    i18n::tr,
    local_file::{MIB, read_text, write_limited},
};

const MAX_PROFILE_FILE: u64 = 16 * MIB;
const MAX_CONNECTIONS: usize = 4096;

static CONNECTION_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static CONNECTION_SYNC_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

/// The default is only used where nothing is connected yet.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum DatabaseKind {
    #[default]
    Sqlite,
    Postgres,
    Mysql,
    MariaDb,
    Clickhouse,
    Redis,
    SqlServer,
    Oracle,
    Snowflake,
    MongoDb,
    Odbc,
}

impl DatabaseKind {
    /// Return whether this engine speaks the MySQL wire protocol.
    #[cfg(test)]
    pub fn is_mysql_family(&self) -> bool {
        matches!(self, Self::Mysql | Self::MariaDb)
    }

    /// Return whether this engine supports standard relational table workflows.
    pub fn is_relational(&self) -> bool {
        self.info().model == DataModel::Relational
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConnectionConfig {
    pub id: String,
    pub name: String,
    pub kind: DatabaseKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sqlite_path: Option<String>,
    pub environment: String,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// The connection that this one is another profile of. A profile is a complete connection
    /// with its own credentials, listed below the connection it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_of: Option<String>,
    pub read_only: bool,
    /// Ask at connection time instead of reading or saving a database password.
    #[serde(default)]
    pub prompt_password: bool,
    #[serde(default = "default_true")]
    pub safe_mode: bool,
    #[serde(default)]
    pub is_demo: bool,
    #[serde(default = "default_ssl_mode")]
    pub ssl_mode: String,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssl_ca: Option<String>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssl_cert: Option<String>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssl_key: Option<String>,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_tunnel: Option<SshTunnelConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri_scheme: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri_options: Option<String>,
    /// Optional custom display color in `#RRGGBB` format.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Optional TCP/driver connection timeout in seconds (`1..=300`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect_timeout_secs: Option<u16>,
    /// Optional query execution timeout in seconds (`1..=3600`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_timeout_secs: Option<u16>,
    /// Optional keepalive interval in seconds (`0..=600`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keepalive_secs: Option<u16>,
    /// Optional client charset override (`^[a-zA-Z0-9_-]{1,64}$`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charset: Option<String>,
    /// Optional SQL statement(s) executed after connecting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub init_sql: Option<String>,
    /// Optional HTTP/HTTPS CONNECT tunnel configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_tunnel: Option<HttpTunnelConfig>,
    /// Optional outbound HTTP/SOCKS5 proxy configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<ProxyConfig>,
}
/// Short-lived credentials are kept outside the serializable settings.
#[derive(Debug)]
pub(crate) struct ConnectionInput {
    pub(crate) config: ConnectionConfig,
    pub(crate) password: Option<SecretString>,
    pub(crate) ssh_secret: Option<SecretString>,
}

#[derive(Serialize, Deserialize)]
struct ConnectionFile {
    connections: Vec<ConnectionConfig>,
}
fn default_true() -> bool {
    true
}
fn default_ssl_mode() -> String {
    "prefer".into()
}
pub fn validate_dsn(name: &str) -> Result<()> {
    anyhow::ensure!(
        !name.trim().is_empty()
            && name.trim() == name
            && name.chars().count() <= 32
            && !name
                .chars()
                .any(|ch| ch.is_control() || "[]{}(),;?*=!@\\/".contains(ch)),
        tr("请输入已注册的数据源名称（DSN），不支持连接字符串或文件路径")
    );
    Ok(())
}

impl ConnectionConfig {
    /// Database selection can change within the same authenticated endpoint.
    /// DSNs, topology, and SSH routing determine where a saved secret is sent.
    pub(crate) fn same_login(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.host == other.host
            && self.port == other.port
            && self.username == other.username
            && self.ssh_tunnel == other.ssh_tunnel
            && self.http_tunnel == other.http_tunnel
            && self.proxy == other.proxy
            && self.uri_scheme == other.uri_scheme
            && self.login_options() == other.login_options()
            && (self.kind.info().transport != Transport::Dsn || self.database == other.database)
    }

    /// URI options in a fixed order, without the default schema.
    fn login_options(&self) -> Vec<(String, String)> {
        let query = self.uri_options.as_deref().unwrap_or_default();
        let mut options = url::form_urlencoded::parse(query.as_bytes())
            .filter(|(key, _)| !key.eq_ignore_ascii_case("schema"))
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect::<Vec<_>>();
        options.sort();
        options
    }

    /// Namespace used by metadata and paging APIs. PostgreSQL resolves an
    /// unspecified schema through the driver's search path.
    pub fn catalog_namespace(&self) -> &str {
        match self.kind.info().namespace {
            Namespace::Fixed(name) => name,
            Namespace::Schema { .. } => self.schema.as_deref().unwrap_or_default(),
            Namespace::Database(fallback) => self.database.as_deref().unwrap_or(fallback),
        }
    }

    /// Names the database of this connection. With schemas, the name of the schema alone would be
    /// the same in every database.
    pub fn target_name(&self) -> String {
        let namespace = self.catalog_namespace();
        match (self.kind.info().namespace, self.database.as_deref()) {
            (Namespace::Schema { .. }, Some(database)) if !database.is_empty() => {
                if namespace.is_empty() {
                    database.to_owned()
                } else {
                    format!("{database}.{namespace}")
                }
            }
            _ => namespace.to_owned(),
        }
    }

    /// Whether both reach the same database as the same user. A connection keeps its id when the
    /// user switches to another database or edits the address.
    pub fn is_same_target(&self, other: &Self) -> bool {
        self.id == other.id
            && self.kind == other.kind
            && self.host == other.host
            && self.port == other.port
            && self.username == other.username
            && self.sqlite_path == other.sqlite_path
            && self.database == other.database
            && self.catalog_namespace() == other.catalog_namespace()
    }

    pub fn from_uri(name: impl Into<String>, uri: &str) -> Result<Self> {
        Ok(Self::parse_input(name.into(), uri)?.config)
    }

    pub(crate) fn parse_input(name: String, uri: &str) -> Result<ConnectionInput> {
        anyhow::ensure!(
            uri.len() <= 64 * 1024 && name.len() <= 1024,
            tr("连接名或地址过长")
        );
        anyhow::ensure!(
            !uri.chars().any(char::is_control),
            tr("连接地址不能包含控制字符")
        );
        if let Some(path) = file_path(uri) {
            return Ok(ConnectionInput {
                password: None,
                ssh_secret: None,
                config: Self {
                    sqlite_path: Some(path),
                    environment: "Local".into(),
                    ..Self::new(name, DatabaseKind::Sqlite)
                },
            });
        }
        let u = url::Url::parse(uri).context("invalid database URI")?;
        anyhow::ensure!(
            u.query_pairs().take(129).count() <= 128 && u.port() != Some(0),
            tr("连接选项过多或端口无效")
        );
        let password = u
            .password()
            .map(|encoded| -> Result<SecretString> {
                let value = percent_encoding::percent_decode_str(encoded)
                    .decode_utf8()
                    .context(tr("数据库密码编码无效"))?;
                anyhow::ensure!(
                    value.len() <= 4096 && !value.contains(char::from(0)),
                    tr("数据库密码过长或包含空字符")
                );
                Ok(SecretString::from(value.into_owned()))
            })
            .transpose()?;
        let (kind, scheme) =
            DatabaseKind::from_scheme(u.scheme()).context("unsupported database URI scheme")?;
        let engine = kind.engine();
        let (database, path_schema) = engine.split_path(
            percent_encoding::percent_decode_str(u.path().trim_start_matches('/'))
                .decode_utf8_lossy()
                .into_owned(),
        );
        let ssl_mode = u
            .query_pairs()
            .find(|(key, _)| matches!(key.as_ref(), "sslmode" | "ssl-mode"))
            .map_or_else(
                || engine.implied_ssl_mode(&u, scheme).to_owned(),
                |(_, value)| value.into_owned(),
            );
        let ssl_ca = u
            .query_pairs()
            .find(|(key, _)| {
                matches!(
                    key.as_ref(),
                    "sslrootcert" | "ssl-root-cert" | "sslca" | "ssl-ca"
                )
            })
            .map(|(_, value)| value.into_owned());
        let ssl_cert = u
            .query_pairs()
            .find(|(key, _)| matches!(key.as_ref(), "sslcert" | "ssl-cert"))
            .map(|(_, value)| value.into_owned());
        let ssl_key = u
            .query_pairs()
            .find(|(key, _)| matches!(key.as_ref(), "sslkey" | "ssl-key"))
            .map(|(_, value)| value.into_owned());
        let query_value = |keys: &[&str]| {
            u.query_pairs()
                .find(|(key, _)| keys.contains(&key.as_ref()))
                .map(|(_, value)| value.into_owned())
        };
        let schema = query_value(&["schema", "search_path", "currentSchema"]).or(path_schema);
        let (ssh_tunnel, ssh_secret) = SshTunnelConfig::parse(&u)?;
        let secure = matches!(
            ssl_mode.to_ascii_lowercase().as_str(),
            "require"
                | "required"
                | "verify-ca"
                | "verify_ca"
                | "verify-full"
                | "verify_identity"
                | "no-verify"
                | "insecure"
        );
        let uri_options = engine.uri_options(&u, &database, ssh_tunnel.is_some())?;
        let port = u
            .port()
            .or_else(|| engine.stored_port(scheme, secure, uri_options.as_deref()));
        let uri_scheme = engine
            .info()
            .keeps_uri_options
            .then(|| u.scheme().to_owned());
        let config = Self {
            host: u.host_str().map(str::to_owned),
            port,
            username: (!u.username().is_empty()).then(|| {
                percent_encoding::percent_decode_str(u.username())
                    .decode_utf8_lossy()
                    .into_owned()
            }),
            database: (!database.is_empty()).then_some(database),
            schema,
            ssl_mode,
            ssl_ca,
            ssl_cert,
            ssl_key,
            ssh_tunnel,
            uri_scheme,
            uri_options,
            ..Self::new(name, kind)
        };
        validate_persistable_connection(&config)?;
        Ok(ConnectionInput {
            config,
            password,
            ssh_secret,
        })
    }
    pub fn demo() -> Self {
        Self {
            id: "demo-sqlite".into(),
            sqlite_path: Some(":memory:".into()),
            environment: "Local".into(),
            is_demo: true,
            ..Self::new(tr("示例商店").into(), DatabaseKind::Sqlite)
        }
    }

    /// Whether this is the sample store in the current language of the interface.
    pub fn is_current_demo(&self) -> bool {
        self.is_demo && self.name == Self::demo().name
    }

    /// Whether the connection has a database of its own that ends with it.
    pub fn is_in_memory(&self) -> bool {
        self.kind.info().transport == Transport::File
            && self.sqlite_path.as_deref() == Some(":memory:")
    }

    /// Whether the connection needs a file that is not there. A database in memory has none.
    pub fn lacks_file(&self) -> bool {
        self.kind.info().transport == Transport::File
            && !self
                .sqlite_path
                .as_ref()
                .is_some_and(|path| Path::new(path).is_file())
    }

    /// A connection with default settings and no address.
    fn new(name: String, kind: DatabaseKind) -> Self {
        Self {
            id: name.clone(),
            name,
            kind,
            host: None,
            port: None,
            username: None,
            database: None,
            schema: None,
            sqlite_path: None,
            environment: "Development".into(),
            folder: None,
            profile_of: None,
            read_only: false,
            prompt_password: false,
            safe_mode: true,
            is_demo: false,
            ssl_mode: default_ssl_mode(),
            ssl_ca: None,
            ssl_cert: None,
            ssl_key: None,
            ssh_tunnel: None,
            uri_scheme: None,
            uri_options: None,
            color: None,
            connect_timeout_secs: None,
            query_timeout_secs: None,
            keepalive_secs: None,
            charset: None,
            init_sql: None,
            http_tunnel: None,
            proxy: None,
        }
    }
}

/// The path in `:memory:` or `sqlite:path`.
fn file_path(uri: &str) -> Option<String> {
    let raw = if uri == ":memory:" {
        uri
    } else {
        let rest = uri.strip_prefix("sqlite:")?;
        rest.strip_prefix("//").unwrap_or(rest)
    };
    let path = percent_encoding::percent_decode_str(raw)
        .decode_utf8_lossy()
        .into_owned();
    Some(if path.is_empty() || path == "/:memory:" {
        ":memory:".into()
    } else {
        path
    })
}

/// The options of an address that go to the driver. Secrets are refused, because the options are
/// stored in the connection file.
pub(crate) fn driver_options(url: &url::Url) -> Result<Option<String>> {
    let options = url
        .query_pairs()
        .filter(|(key, _)| !is_ssh_option(key))
        .collect::<Vec<_>>();
    anyhow::ensure!(
        !options.iter().any(|(key, _)| is_sensitive_uri_option(key)),
        "Sensitive URI query options cannot be stored in the connection file; use Keychain \
         credentials instead"
    );
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(options)
        .finish();
    Ok((!query.is_empty()).then_some(query))
}

pub fn config_path() -> Result<PathBuf> {
    Ok(project_dirs()
        .context("no config directory")?
        .config_dir()
        .join("connections.toml"))
}
fn publish_connections(items: &[ConnectionConfig]) {
    let _guard = CONNECTION_SYNC_WRITE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock();
    let latest = load_connections().unwrap_or_else(|_| items.to_vec());
    if super::sync::publish_configured_locked(&latest).is_err() {
        warn!("无法更新加密的连接配置包");
    }
}

pub(crate) fn merge_synced_connections(
    imported: &[ConnectionConfig],
) -> Result<(Vec<ConnectionConfig>, bool)> {
    // The sync importer holds keyring::credential_write_lock() through this
    // merge so the encrypted publish sees a consistent credential state.
    let changed;
    let merged;
    {
        let _guard = CONNECTION_WRITE_LOCK.get_or_init(|| Mutex::new(())).lock();
        let existing = load_connections()?;
        let mut updated = existing.clone();
        for incoming in imported {
            if let Some(current) = updated.iter_mut().find(|item| item.id == incoming.id) {
                *current = incoming.clone();
            } else {
                updated.push(incoming.clone());
            }
        }
        changed = updated != existing;
        if changed {
            replace_connections(&config_path()?, &updated)?;
        }
        merged = updated;
    }
    if changed {
        publish_connections(&merged);
    }
    Ok((merged, changed))
}

pub fn save_connections_if_current(
    items: &[ConnectionConfig],
    revision: u64,
    latest_revision: &Arc<AtomicU64>,
) -> Result<bool> {
    let _credential_guard = super::keyring::credential_write_lock();
    save_connections_if_current_locked(items, revision, latest_revision)
}

/// Persist and publish while the caller already holds the credential transaction lock.
pub(crate) fn save_connections_if_current_locked(
    items: &[ConnectionConfig],
    revision: u64,
    latest_revision: &Arc<AtomicU64>,
) -> Result<bool> {
    {
        let _guard = CONNECTION_WRITE_LOCK.get_or_init(|| Mutex::new(())).lock();
        if latest_revision.load(Ordering::Relaxed) != revision {
            return Ok(false);
        }
        replace_connections(&config_path()?, items)?;
    }
    publish_connections(items);
    Ok(true)
}
/// Saves the connections of the app. A file that this version cannot read, such as one from a
/// newer version, is copied first, because the app started without its connections.
fn replace_connections(path: &Path, items: &[ConnectionConfig]) -> Result<()> {
    if load_connections_from(path).is_err() {
        let copy = path.with_file_name(format!(
            "connections.unreadable-{}.toml",
            Utc::now().format("%Y%m%d-%H%M%S%3f")
        ));
        let contents = read_text(path, MAX_PROFILE_FILE)
            .context(tr("无法备份原来的连接文件，因此没有保存"))?;
        write_limited(&copy, contents.as_bytes(), MAX_PROFILE_FILE)
            .context(tr("无法备份原来的连接文件，因此没有保存"))?;
    }
    save_connections_to(path, items)
}
pub fn save_connections_to(path: &std::path::Path, items: &[ConnectionConfig]) -> Result<()> {
    for item in items {
        validate_persistable_connection(item)?;
    }
    anyhow::ensure!(items.len() <= MAX_CONNECTIONS, tr("连接配置过多"));
    let document = ConnectionFile {
        connections: items.to_vec(),
    };
    write_limited(
        path,
        toml::to_string_pretty(&document)?.as_bytes(),
        MAX_PROFILE_FILE,
    )
}

pub(super) fn validate_persistable_connection(config: &ConnectionConfig) -> Result<()> {
    if let Some(color) = &config.color {
        anyhow::ensure!(
            color.len() == 7
                && color.starts_with('#')
                && color.bytes().skip(1).all(|b| b.is_ascii_hexdigit()),
            tr("连接颜色须为 #RRGGBB 十六进制格式")
        );
    }
    if let Some(timeout) = config.connect_timeout_secs {
        anyhow::ensure!(
            (1..=300).contains(&timeout),
            tr("连接超时须在 1 到 300 秒之间")
        );
    }
    if let Some(timeout) = config.query_timeout_secs {
        anyhow::ensure!(
            (1..=3600).contains(&timeout),
            tr("查询超时须在 1 到 3600 秒之间")
        );
    }
    if let Some(keepalive) = config.keepalive_secs {
        anyhow::ensure!(keepalive <= 600, tr("保活间隔须在 0 到 600 秒之间"));
    }
    if let Some(charset) = &config.charset {
        anyhow::ensure!(
            !charset.is_empty()
                && charset.len() <= 64
                && charset
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
            tr("字符集名称格式无效")
        );
    }
    if let Some(init_sql) = &config.init_sql {
        anyhow::ensure!(
            init_sql.len() <= 8192 && !init_sql.contains('\0'),
            tr("初始化 SQL 不能超过 8192 字节或包含空字符")
        );
    }
    let info = config.kind.info();
    if let Some(tunnel) = &config.http_tunnel {
        tunnel.check()?;
        anyhow::ensure!(info.is_networked(), tr("该连接不支持 HTTP 隧道"));
    }
    if let Some(proxy) = &config.proxy {
        proxy.check()?;
        anyhow::ensure!(info.is_networked(), tr("该连接不支持代理"));
    }
    if let Some(ssh) = &config.ssh_tunnel {
        ssh.check()?;
        anyhow::ensure!(info.is_networked(), tr("该连接不支持 SSH 隧道"));
        anyhow::ensure!(
            config.uri_scheme.as_deref() != Some("mongodb+srv"),
            tr("MongoDB SRV 发现无法通过单个 SSH 隧道连接")
        );
    }
    if info.transport == Transport::Dsn {
        validate_dsn(config.database.as_deref().unwrap_or(""))?;
        anyhow::ensure!(
            config.uri_options.is_none()
                && config.ssh_tunnel.is_none()
                && config.port.is_none()
                && matches!(config.host.as_deref(), None | Some("localhost")),
            tr("ODBC 数据源的网络和认证选项请在系统 DSN 中配置")
        );
    }
    if !info.keeps_uri_options {
        return Ok(());
    }
    for (key, _) in
        url::form_urlencoded::parse(config.uri_options.as_deref().unwrap_or_default().as_bytes())
    {
        if is_sensitive_uri_option(&key) || is_ssh_option(&key) {
            anyhow::bail!(
                "Sensitive URI query options cannot be stored in the connection file; use \
                 Keychain credentials instead"
            );
        }
    }
    Ok(())
}

fn is_sensitive_uri_option(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "password",
        "passphrase",
        "token",
        "secret",
        "credential",
        "authmechanismproperties",
    ]
    .iter()
    .any(|sensitive| key.contains(sensitive))
}

pub fn load_connections() -> Result<Vec<ConnectionConfig>> {
    load_connections_from(&config_path()?)
}
pub fn load_connections_from(path: &std::path::Path) -> Result<Vec<ConnectionConfig>> {
    if !path.try_exists()? {
        return Ok(vec![]);
    }
    let document: ConnectionFile = toml::from_str(&read_text(path, MAX_PROFILE_FILE)?)
        .map_err(|_| anyhow::anyhow!(tr("连接文件格式无效")))?;
    anyhow::ensure!(
        document.connections.len() <= MAX_CONNECTIONS,
        tr("连接配置过多")
    );
    for item in &document.connections {
        validate_persistable_connection(item)?;
    }
    Ok(document.connections)
}

#[cfg(test)]
mod tests {
    use super::{ConnectionConfig, DatabaseKind};

    /// Switching to another database of the same server keeps the id and often the schema.
    #[test]
    fn test_should_tell_databases_of_one_connection_apart() -> anyhow::Result<()> {
        let mut production = ConnectionConfig::from_uri("shop", "postgres://app@db.test/prod")?;
        production.schema = Some("public".into());
        let staging = ConnectionConfig {
            database: Some("staging".into()),
            ..production.clone()
        };
        let moved = ConnectionConfig {
            host: Some("other.test".into()),
            ..production.clone()
        };
        let renamed = ConnectionConfig {
            name: "Shop".into(),
            ..production.clone()
        };
        assert!(!production.is_same_target(&staging) && !production.is_same_target(&moved));
        assert!(production.is_same_target(&renamed));
        assert_eq!(staging.target_name(), "staging.public");
        Ok(())
    }

    #[test]
    fn test_should_keep_a_connections_file_that_it_cannot_read() -> anyhow::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("connections.toml");
        let copies = || -> anyhow::Result<Vec<std::path::PathBuf>> {
            let mut copies = Vec::new();
            for entry in folder.path().read_dir()? {
                let file = entry?.path();
                if file != path {
                    copies.push(file);
                }
            }
            Ok(copies)
        };
        let config = ConnectionConfig::from_uri("local", "postgres://user@localhost/shop")?;
        super::replace_connections(&path, std::slice::from_ref(&config))?;
        super::replace_connections(&path, std::slice::from_ref(&config))?;
        assert!(copies()?.is_empty());

        // A newer version may know a database that this one does not.
        let newer = crate::local_file::read_text(&path, super::MAX_PROFILE_FILE)?
            .replace("Postgres", "FutureDb");
        crate::local_file::write_atomic(&path, newer.as_bytes())?;
        assert!(super::load_connections_from(&path).is_err());
        super::replace_connections(&path, &[config])?;
        assert_eq!(super::load_connections_from(&path)?.len(), 1);
        let copies = copies()?;
        assert_eq!(copies.len(), 1);
        assert_eq!(
            crate::local_file::read_text(&copies[0], super::MAX_PROFILE_FILE)?,
            newer
        );
        Ok(())
    }

    #[test]
    fn metadata_uses_the_engine_namespace() {
        let mut config = ConnectionConfig::from_uri("local", ":memory:").unwrap();
        for (kind, expected) in [
            (DatabaseKind::Sqlite, "main"),
            (DatabaseKind::Redis, "0"),
            (DatabaseKind::MongoDb, "test"),
            (DatabaseKind::SqlServer, "master"),
            (DatabaseKind::Clickhouse, "default"),
        ] {
            config.kind = kind;
            assert_eq!(config.catalog_namespace(), expected);
        }
        config.kind = DatabaseKind::Postgres;
        config.database = Some("shop".into());
        assert_eq!(config.catalog_namespace(), "");
        config.schema = Some("catalog".into());
        assert_eq!(config.catalog_namespace(), "catalog");
        config.kind = DatabaseKind::Mysql;
        assert_eq!(config.catalog_namespace(), "shop");
    }

    #[test]
    fn postgres_uri_decodes_connection_fields_and_tls_options() {
        let config = ConnectionConfig::from_uri(
            "staging",
            "postgres://db%20user:p%40ss@db.example:5433/app%20db?sslmode=verify-full&\
             sslrootcert=%2Ftmp%2Fca.pem",
        )
        .expect("valid PostgreSQL URI");

        assert_eq!(config.kind, DatabaseKind::Postgres);
        assert_eq!(config.host.as_deref(), Some("db.example"));
        assert_eq!(config.port, Some(5433));
        assert_eq!(config.username.as_deref(), Some("db user"));
        assert_eq!(config.database.as_deref(), Some("app db"));
        assert_eq!(config.ssl_mode, "verify-full");
        assert_eq!(config.ssl_ca.as_deref(), Some("/tmp/ca.pem"));
    }

    #[test]
    fn mysql_uri_parses_host_port_user_database_and_tls_mode() {
        let config = ConnectionConfig::from_uri(
            "analytics",
            "mysql://reporter:secret@mysql.example:3307/warehouse?ssl-mode=verify_identity",
        )
        .expect("valid MySQL URI");

        assert_eq!(config.kind, DatabaseKind::Mysql);
        assert_eq!(config.host.as_deref(), Some("mysql.example"));
        assert_eq!(config.port, Some(3307));
        assert_eq!(config.username.as_deref(), Some("reporter"));
        assert_eq!(config.database.as_deref(), Some("warehouse"));
        assert_eq!(config.ssl_mode, "verify_identity");
    }

    #[test]
    fn mariadb_uri_selects_the_mariadb_kind() {
        let config = ConnectionConfig::from_uri(
            "maria",
            "mariadb://app:secret@maria.example:3308/warehouse",
        )
        .expect("valid MariaDB URI");

        assert_eq!(config.kind, DatabaseKind::MariaDb);
        assert!(config.kind.is_mysql_family());
        assert!(config.kind.is_relational());
        assert_eq!(config.host.as_deref(), Some("maria.example"));
        assert_eq!(config.port, Some(3308));
        assert_eq!(config.database.as_deref(), Some("warehouse"));
    }

    #[test]
    fn oracle_and_snowflake_uris_parse_defaults_and_options() {
        let ora = ConnectionConfig::from_uri(
            "ora",
            "oracles://scott:tiger@db.oracle.example/FREEPDB1?mode=ords&schema=APP",
        )
        .expect("valid Oracle ORDS URI");
        assert_eq!(ora.kind, DatabaseKind::Oracle);
        assert_eq!(ora.port, Some(443));
        assert_eq!(ora.ssl_mode, "require");
        assert_eq!(ora.schema.as_deref(), Some("APP"));
        assert_eq!(ora.uri_options.as_deref(), Some("mode=ords&schema=APP"));

        let sf = ConnectionConfig::from_uri(
            "sf",
            "snowflake://analyst:pat-secret@acct.snowflakecomputing.com/ANALYTICS/PUBLIC?\
             warehouse=COMPUTE_WH&role=ANALYST",
        )
        .expect("valid Snowflake URI");
        assert_eq!(sf.kind, DatabaseKind::Snowflake);
        assert_eq!(sf.port, Some(443));
        assert_eq!(sf.ssl_mode, "require");
        assert_eq!(sf.database.as_deref(), Some("ANALYTICS"));
        assert_eq!(sf.schema.as_deref(), Some("PUBLIC"));
        assert!(
            sf.uri_options
                .as_deref()
                .is_some_and(|q| q.contains("warehouse=COMPUTE_WH"))
        );
        assert!(
            ConnectionConfig::from_uri(
                "bad",
                "snowflake://acct.snowflakecomputing.com/DB?token=leak"
            )
            .is_err()
        );
    }

    #[test]
    fn connection_tuning_and_color_validation_enforces_bounds() {
        let mut config = ConnectionConfig::from_uri("c", ":memory:").expect("sqlite");
        config.color = Some("#00AAFF".into());
        config.connect_timeout_secs = Some(15);
        config.query_timeout_secs = Some(120);
        config.keepalive_secs = Some(30);
        config.charset = Some("utf8mb4".into());
        config.init_sql = Some("PRAGMA foreign_keys = ON;".into());
        assert!(super::validate_persistable_connection(&config).is_ok());

        config.color = Some("red".into());
        assert!(super::validate_persistable_connection(&config).is_err());
        config.color = Some("#00AAFF".into());
        config.connect_timeout_secs = Some(0);
        assert!(super::validate_persistable_connection(&config).is_err());
    }

    #[test]
    fn persisted_connection_metadata_does_not_contain_uri_secrets() {
        let config = ConnectionConfig::from_uri(
            "private",
            "postgres://user:database-secret@db.example/app?sshhost=bastion&sshuser=web&\
             sshauth=password&sshpassword=ssh-secret",
        )
        .expect("valid PostgreSQL URI");
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profile.toml");
        super::save_connections_to(&path, &[config]).expect("save connection metadata");
        let serialized =
            super::read_text(&path, super::MAX_PROFILE_FILE).expect("read connection metadata");
        let loaded = super::load_connections_from(&path).expect("load connection metadata");

        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "private");
        assert!(!serialized.contains("database-secret"));
        assert!(!serialized.contains("ssh-secret"));
        assert!(!serialized.contains("key-secret"));
        assert!(serialized.contains("bastion"));
    }
}
