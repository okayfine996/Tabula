use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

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
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SshTunnelConfig {
    pub host: String,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    pub username: String,
    #[serde(default = "default_ssh_auth")]
    pub auth: String,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub private_key: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct ConnectionFile {
    connections: Vec<ConnectionConfig>,
}
fn default_ssh_port() -> u16 {
    22
}
fn default_ssh_auth() -> String {
    "agent".into()
}
fn default_true() -> bool {
    true
}
fn default_ssl_mode() -> String {
    "prefer".into()
}
impl ConnectionConfig {
    pub fn from_uri(name: impl Into<String>, uri: &str) -> Result<Self> {
        let name = name.into();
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
            return Ok(Self {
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
                safe_mode: true,
                is_demo: false,
                ssl_mode: default_ssl_mode(),
                ssl_ca: None,
                ssl_cert: None,
                ssl_key: None,
                ssh_tunnel: None,
                uri_scheme: None,
                uri_options: None,
            });
        }
        let u = url::Url::parse(uri).context("invalid database URI")?;
        let kind = match u.scheme() {
            "postgres" | "postgresql" => DatabaseKind::Postgres,
            "mysql" | "mariadb" => DatabaseKind::Mysql,
            "clickhouse" | "clickhouses" => DatabaseKind::Clickhouse,
            "redis" | "rediss" => DatabaseKind::Redis,
            "sqlserver" | "mssql" => DatabaseKind::SqlServer,
            "mongodb" | "mongodb+srv" => DatabaseKind::MongoDb,
            _ => anyhow::bail!("unsupported database URI scheme"),
        };
        let database = percent_encoding::percent_decode_str(u.path().trim_start_matches('/'))
            .decode_utf8_lossy()
            .into_owned();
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
        let ssh_host = query_value(&["sshhost", "ssh-host"]);
        let ssh_tunnel = ssh_host.map(|host| SshTunnelConfig {
            host,
            port: query_value(&["sshport", "ssh-port"])
                .and_then(|p| p.parse().ok())
                .unwrap_or_else(default_ssh_port),
            username: query_value(&["sshuser", "ssh-user"]).unwrap_or_else(|| "root".into()),
            auth: query_value(&["sshauth", "ssh-auth"]).unwrap_or_else(default_ssh_auth),
            private_key: query_value(&["sshkey", "ssh-key"]),
        });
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
        let port = u.port().or_else(|| match &kind {
            DatabaseKind::Clickhouse if clickhouse_secure => Some(8443),
            DatabaseKind::Clickhouse => Some(8123),
            DatabaseKind::Redis => Some(6379),
            DatabaseKind::SqlServer => Some(1433),
            DatabaseKind::MongoDb => Some(27017),
            _ => None,
        });
        let (uri_scheme, uri_options) = if kind == DatabaseKind::MongoDb {
            let options = u.query_pairs().collect::<Vec<_>>();
            if options.iter().any(|(key, _)| is_sensitive_uri_option(key)) {
                anyhow::bail!(
                    "Sensitive MongoDB URI query options cannot be stored in the connection file; use Keychain credentials instead"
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
            (None, None)
        };
        Ok(Self {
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
            safe_mode: true,
            is_demo: false,
            ssl_mode,
            ssl_ca,
            ssl_cert,
            ssl_key,
            ssh_tunnel,
            uri_scheme,
            uri_options,
        })
    }
    pub fn demo() -> Self {
        Self {
            id: "demo-sqlite".into(),
            name: "Example SQLite".into(),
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
        .lock()
        .unwrap();
    let latest = load_connections().unwrap_or_else(|_| items.to_vec());
    if let Err(error) = super::sync::publish_configured_locked(&latest) {
        eprintln!("Tabula encrypted sync update failed: {error}");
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
        let _guard = CONNECTION_WRITE_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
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
        let _guard = CONNECTION_WRITE_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap();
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
    let p = path;
    if let Some(parent) = p.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let temp = p.with_extension("toml.tmp");
    let document = ConnectionFile {
        connections: items.to_vec(),
    };
    fs::write(&temp, toml::to_string_pretty(&document)?)?;
    match fs::rename(&temp, p) {
        Ok(()) => {}
        Err(error) if p.exists() => {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let backup = p.with_extension(format!("toml.{}.{}.bak", std::process::id(), nonce));
            fs::rename(p, &backup)
                .with_context(|| format!("preserve {} after {error}", p.display()))?;
            if let Err(replace_error) = fs::rename(&temp, p) {
                return match fs::rename(&backup, p) {
                    Ok(()) => Err(replace_error).with_context(|| {
                        format!(
                            "replace {}; previous configuration was restored",
                            p.display()
                        )
                    }),
                    Err(restore_error) => Err(anyhow::anyhow!(
                        "replace {} failed: {replace_error}; restoring the previous configuration failed: {restore_error}; backup remains at {}",
                        p.display(),
                        backup.display()
                    )),
                };
            }
            let _ = fs::remove_file(backup);
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn validate_persistable_connection(config: &ConnectionConfig) -> Result<()> {
    if config.kind != DatabaseKind::MongoDb {
        return Ok(());
    }
    for (key, _) in
        url::form_urlencoded::parse(config.uri_options.as_deref().unwrap_or_default().as_bytes())
    {
        if is_sensitive_uri_option(&key) {
            anyhow::bail!(
                "Sensitive MongoDB URI query options cannot be stored in the connection file; use Keychain credentials instead"
            );
        }
    }
    Ok(())
}

fn is_sensitive_uri_option(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "password",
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
    let p = path;
    if !p.exists() {
        return Ok(vec![]);
    };
    let document: ConnectionFile = toml::from_str(&fs::read_to_string(p)?)?;
    Ok(document.connections)
}

#[cfg(test)]
mod tests {
    use super::{ConnectionConfig, DatabaseKind};

    #[test]
    fn postgres_uri_decodes_connection_fields_and_tls_options() {
        let config = ConnectionConfig::from_uri(
            "staging",
            "postgres://db%20user:p%40ss@db.example:5433/app%20db?sslmode=verify-full&sslrootcert=%2Ftmp%2Fca.pem",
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
            "postgres://user:database-secret@db.example/app?sshhost=bastion&sshauth=password&sshpassword=ssh-secret&sshpassphrase=key-secret",
        )
        .expect("valid PostgreSQL URI");
        let path = std::env::temp_dir().join(format!(
            "tabula-connection-test-{}-{}.toml",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));

        super::save_connections_to(&path, &[config]).expect("save connection metadata");
        let serialized = std::fs::read_to_string(&path).expect("read connection metadata");
        let loaded = super::load_connections_from(&path).expect("load connection metadata");
        let _ = std::fs::remove_file(&path);

        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "private");
        assert!(!serialized.contains("database-secret"));
        assert!(!serialized.contains("ssh-secret"));
        assert!(!serialized.contains("key-secret"));
        assert!(serialized.contains("bastion"));
    }
}
