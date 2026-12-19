use std::{
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result};
use parking_lot::Mutex;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::ssh::{SshTunnelConfig, is_ssh_option};
use crate::local_file::{MIB, read_text, write_limited};

const MAX_PROFILE_FILE: u64 = 16 * MIB;
const MAX_CONNECTIONS: usize = 4096;

static CONNECTION_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static CONNECTION_SYNC_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum DatabaseKind {
    Sqlite,
    Postgres,
    Mysql,
    Clickhouse,
    Redis,
    SqlServer,
    MongoDb,
    Odbc,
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
        "请输入已注册的数据源名称（DSN），不支持连接字符串或文件路径"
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
            && self.uri_scheme == other.uri_scheme
            && self.uri_options == other.uri_options
            && (self.kind != DatabaseKind::Odbc || self.database == other.database)
    }

    /// Namespace used by metadata and paging APIs. PostgreSQL resolves an
    /// unspecified schema through the driver's search path.
    pub fn catalog_namespace(&self) -> &str {
        let database = self.database.as_deref();
        match self.kind {
            DatabaseKind::Sqlite => "main",
            DatabaseKind::Postgres | DatabaseKind::Odbc => {
                self.schema.as_deref().unwrap_or_default()
            }
            DatabaseKind::Mysql => database.unwrap_or_default(),
            DatabaseKind::Clickhouse => database.unwrap_or("default"),
            DatabaseKind::Redis => database.unwrap_or("0"),
            DatabaseKind::SqlServer => database.unwrap_or("master"),
            DatabaseKind::MongoDb => database.unwrap_or("test"),
        }
    }

    pub fn from_uri(name: impl Into<String>, uri: &str) -> Result<Self> {
        Ok(Self::parse_input(name.into(), uri)?.config)
    }

    pub(crate) fn parse_input(name: String, uri: &str) -> Result<ConnectionInput> {
        anyhow::ensure!(
            uri.len() <= 64 * 1024 && name.len() <= 1024,
            "连接名或地址过长"
        );
        anyhow::ensure!(
            !uri.chars().any(char::is_control),
            "连接地址不能包含控制字符"
        );
        if uri == ":memory:" || uri.starts_with("sqlite:") {
            let raw_path = uri
                .strip_prefix("sqlite://")
                .or_else(|| uri.strip_prefix("sqlite:"))
                .unwrap_or(uri);
            let path = percent_encoding::percent_decode_str(raw_path)
                .decode_utf8_lossy()
                .into_owned();
            let path = if path == "/:memory:" {
                ":memory:".to_string()
            } else {
                path
            };
            return Ok(ConnectionInput {
                password: None,
                ssh_secret: None,
                config: Self {
                    id: name.clone(),
                    name,
                    kind: DatabaseKind::Sqlite,
                    host: None,
                    port: None,
                    username: None,
                    database: None,
                    schema: None,
                    sqlite_path: Some(if path.is_empty() {
                        ":memory:".into()
                    } else {
                        path
                    }),
                    environment: "Local".into(),
                    folder: None,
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
                },
            });
        }
        let u = url::Url::parse(uri).context("invalid database URI")?;
        anyhow::ensure!(
            u.query_pairs().take(129).count() <= 128 && u.port() != Some(0),
            "连接选项过多或端口无效"
        );
        let password = u
            .password()
            .map(|encoded| -> Result<SecretString> {
                let value = percent_encoding::percent_decode_str(encoded)
                    .decode_utf8()
                    .context("数据库密码编码无效")?;
                anyhow::ensure!(
                    value.len() <= 4096 && !value.contains(char::from(0)),
                    "数据库密码过长或包含空字符"
                );
                Ok(SecretString::from(value.into_owned()))
            })
            .transpose()?;
        let kind = match u.scheme() {
            "postgres" | "postgresql" => DatabaseKind::Postgres,
            "mysql" | "mariadb" => DatabaseKind::Mysql,
            "clickhouse" | "clickhouses" => DatabaseKind::Clickhouse,
            "redis" | "rediss" => DatabaseKind::Redis,
            "sqlserver" | "mssql" => DatabaseKind::SqlServer,
            "mongodb" | "mongodb+srv" => DatabaseKind::MongoDb,
            "odbc" => DatabaseKind::Odbc,
            _ => anyhow::bail!("unsupported database URI scheme"),
        };
        let database = percent_encoding::percent_decode_str(u.path().trim_start_matches('/'))
            .decode_utf8_lossy()
            .into_owned();
        if kind == DatabaseKind::Odbc {
            anyhow::ensure!(
                matches!(u.host_str(), None | Some("localhost"))
                    && u.port().is_none()
                    && u.fragment().is_none()
                    && u.query_pairs().all(|(key, _)| key == "schema"),
                "ODBC 请使用 odbc://用户名@localhost/数据源名?schema=模式，主机和 TLS 在系统 DSN \
                 中配置"
            );
            validate_dsn(&database)?;
        }
        let ssl_mode = u
            .query_pairs()
            .find(|(key, _)| matches!(key.as_ref(), "sslmode" | "ssl-mode"))
            .map(|(_, value)| value.into_owned())
            .unwrap_or_else(|| {
                if u.scheme() == "rediss" && u.fragment() == Some("insecure")
                    || matches!(u.scheme(), "mongodb" | "mongodb+srv")
                        && u.query_pairs().any(|(key, value)| {
                            key.eq_ignore_ascii_case("tlsInsecure")
                                && value.eq_ignore_ascii_case("true")
                        })
                {
                    "no-verify".into()
                } else if matches!(u.scheme(), "clickhouses" | "rediss" | "mongodb+srv")
                    || (matches!(u.scheme(), "mongodb")
                        && u.query_pairs().any(|(key, value)| {
                            matches!(key.as_ref(), "tls" | "tlsInsecure" | "tlsCAFile")
                                && (value == "true" || key == "tlsCAFile")
                        }))
                {
                    "require".into()
                } else {
                    default_ssl_mode()
                }
            });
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
        let schema = query_value(&["schema", "search_path", "currentSchema"]);
        let (ssh_tunnel, ssh_secret) = SshTunnelConfig::parse(&u)?;
        let clickhouse_secure = matches!(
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
        let redis = if kind == DatabaseKind::Redis {
            let opts = super::redis::Options::parse(u.query())?;
            opts.validate(&database, ssh_tunnel.is_some())?;
            Some(opts)
        } else {
            None
        };
        let port = u.port().or(match &kind {
            DatabaseKind::Clickhouse if clickhouse_secure => Some(8443),
            DatabaseKind::Clickhouse => Some(8123),
            DatabaseKind::Redis
                if matches!(
                    redis.as_ref().map(|o| &o.mode),
                    Some(super::redis::Mode::Sentinel { .. })
                ) =>
            {
                Some(26379)
            }
            DatabaseKind::Redis => Some(6379),
            DatabaseKind::SqlServer => Some(1433),
            DatabaseKind::MongoDb => Some(27017),
            _ => None,
        });
        let (uri_scheme, uri_options) = if kind == DatabaseKind::MongoDb {
            let options = u
                .query_pairs()
                .filter(|(key, _)| !is_ssh_option(key))
                .collect::<Vec<_>>();
            if options.iter().any(|(key, _)| is_sensitive_uri_option(key)) {
                anyhow::bail!(
                    "Sensitive MongoDB URI query options cannot be stored in the connection file; \
                     use Keychain credentials instead"
                );
            }
            let mut serializer = url::form_urlencoded::Serializer::new(String::new());
            serializer.extend_pairs(
                options
                    .iter()
                    .map(|(key, value)| (key.as_ref(), value.as_ref())),
            );
            let query = serializer.finish();
            (
                Some(u.scheme().to_owned()),
                (!query.is_empty()).then_some(query),
            )
        } else {
            (None, redis.and_then(|opts| opts.query()))
        };
        let config = Self {
            id: name.clone(),
            name,
            kind,
            host: u.host_str().map(str::to_owned),
            port,
            username: if u.username().is_empty() {
                None
            } else {
                Some(
                    percent_encoding::percent_decode_str(u.username())
                        .decode_utf8_lossy()
                        .into_owned(),
                )
            },
            database: (!database.is_empty()).then_some(database),
            schema,
            sqlite_path: None,
            environment: "Development".into(),
            folder: None,
            read_only: false,
            prompt_password: false,
            safe_mode: true,
            is_demo: false,
            ssl_mode,
            ssl_ca,
            ssl_cert,
            ssl_key,
            ssh_tunnel,
            uri_scheme,
            uri_options,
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
            name: "示例商店".into(),
            kind: DatabaseKind::Sqlite,
            host: None,
            port: None,
            username: None,
            database: None,
            schema: None,
            sqlite_path: Some(":memory:".into()),
            environment: "Local".into(),
            folder: None,
            read_only: false,
            prompt_password: false,
            safe_mode: true,
            is_demo: true,
            ssl_mode: default_ssl_mode(),
            ssl_ca: None,
            ssl_cert: None,
            ssl_key: None,
            ssh_tunnel: None,
            uri_scheme: None,
            uri_options: None,
        }
    }
}
pub fn config_path() -> Result<PathBuf> {
    Ok(directories::ProjectDirs::from("dev", "Tabula", "Tabula")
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
            save_connections_to(&config_path()?, &updated)?;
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
        save_connections_to(&config_path()?, items)?;
    }
    publish_connections(items);
    Ok(true)
}
pub fn save_connections_to(path: &std::path::Path, items: &[ConnectionConfig]) -> Result<()> {
    for item in items {
        validate_persistable_connection(item)?;
    }
    anyhow::ensure!(items.len() <= MAX_CONNECTIONS, "连接配置过多");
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
    if let Some(ssh) = &config.ssh_tunnel {
        ssh.check()?;
        anyhow::ensure!(
            !matches!(config.kind, DatabaseKind::Odbc | DatabaseKind::Sqlite),
            "该连接不支持 SSH 隧道"
        );
        anyhow::ensure!(
            config.uri_scheme.as_deref() != Some("mongodb+srv"),
            "MongoDB SRV 发现无法通过单个 SSH 隧道连接"
        );
    }
    if config.kind == DatabaseKind::Odbc {
        validate_dsn(config.database.as_deref().unwrap_or(""))?;
        anyhow::ensure!(
            config.uri_options.is_none()
                && config.ssh_tunnel.is_none()
                && config.port.is_none()
                && matches!(config.host.as_deref(), None | Some("localhost")),
            "ODBC 数据源的网络和认证选项请在系统 DSN 中配置"
        );
    }
    if config.kind != DatabaseKind::MongoDb {
        return Ok(());
    }
    for (key, _) in
        url::form_urlencoded::parse(config.uri_options.as_deref().unwrap_or_default().as_bytes())
    {
        if is_sensitive_uri_option(&key) || is_ssh_option(&key) {
            anyhow::bail!(
                "Sensitive MongoDB URI query options cannot be stored in the connection file; use \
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
        .map_err(|_| anyhow::anyhow!("连接文件格式无效"))?;
    anyhow::ensure!(
        document.connections.len() <= MAX_CONNECTIONS,
        "连接配置过多"
    );
    for item in &document.connections {
        validate_persistable_connection(item)?;
    }
    Ok(document.connections)
}

#[cfg(test)]
mod tests {
    use super::{ConnectionConfig, DatabaseKind};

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
    fn mariadb_uri_selects_the_mysql_driver() {
        let config = ConnectionConfig::from_uri(
            "maria",
            "mariadb://app:secret@maria.example:3308/warehouse",
        )
        .expect("valid MariaDB URI");

        assert_eq!(config.kind, DatabaseKind::Mysql);
        assert_eq!(config.host.as_deref(), Some("maria.example"));
        assert_eq!(config.port, Some(3308));
        assert_eq!(config.database.as_deref(), Some("warehouse"));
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
