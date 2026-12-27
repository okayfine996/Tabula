use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

use anyhow::{Context, Result};
use async_trait::async_trait;
use futures_util::TryStreamExt;
use mongodb::{
    Client,
    bson::{Bson, Document, doc},
    error::ErrorKind,
    options::{IndexOptions, SelectionCriteria},
};
use parking_lot::Mutex;
use secrecy::SecretString;
use tokio::task::spawn_blocking;

use crate::{
    config::connection::ConnectionConfig,
    db::{
        Column, DatabaseDriver, Facts, PageQueryRequest, QueryResultSet, ServerInfo,
        schema::{IndexSchema, TableColumn, TableSchema},
        value::DbValue,
    },
    engine::refusal::or_refused,
    i18n::tr,
    local_file::read_pem,
    state::RawQueryLogger,
};

/// The server's `CommandNotSupportedOnView`.
const NOT_ON_VIEW: i32 = 166;

pub struct MongoDriver {
    client: Client,
    database: String,
    /// The longest time for a query of the agent, in milliseconds.
    time_limit: i64,
    /// The server, when the driver connects to it directly.
    address: Option<(String, u16)>,
    _ssh_tunnel: Option<Arc<crate::db::ssh_tunnel::SshTunnel>>,
    _tls_cert_file: Option<tempfile::NamedTempFile>,
    logger: Option<RawQueryLogger>,
    next_cursor_query_id: AtomicU64,
    active_cursor_query: Mutex<Option<ActiveCursorQuery>>,
}

struct ActiveCursorQuery {
    id: u64,
    command: String,
    started: Instant,
}

impl MongoDriver {
    pub async fn connect(
        config: &ConnectionConfig,
        password: Option<&str>,
        ssh_secret: Option<&SecretString>,
        forward: Option<SocketAddr>,
    ) -> Result<Self> {
        if config.ssl_cert.is_some() != config.ssl_key.is_some() {
            anyhow::bail!("MongoDB mutual TLS requires both a client certificate and private key");
        }
        let scheme = config
            .uri_scheme
            .as_deref()
            .filter(|scheme| matches!(*scheme, "mongodb" | "mongodb+srv"))
            .unwrap_or("mongodb");
        let host = config.host.as_deref().context("missing MongoDB host")?;
        let database = config
            .database
            .as_deref()
            .filter(|name| !name.is_empty())
            .unwrap_or("test");
        let mut uri = url::Url::parse(&format!("{scheme}://localhost/"))?;
        uri.set_host(Some(host)).context("invalid MongoDB host")?;
        if scheme == "mongodb" {
            uri.set_port(Some(config.port.unwrap_or(27017)))
                .map_err(|_| anyhow::anyhow!("invalid MongoDB port"))?;
        }
        if let Some(username) = config
            .username
            .as_deref()
            .filter(|username| !username.is_empty())
        {
            uri.set_username(username)
                .map_err(|_| anyhow::anyhow!("invalid MongoDB username"))?;
        }
        if let Some(password) = password.filter(|password| !password.is_empty()) {
            uri.set_password(Some(password))
                .map_err(|_| anyhow::anyhow!("invalid MongoDB password"))?;
        }
        uri.set_path(database);
        if let Some(options) = config
            .uri_options
            .as_deref()
            .filter(|options| !options.is_empty())
        {
            uri.set_query(Some(options));
        }
        let custom_tls_files = config.ssl_ca.is_some() || config.ssl_cert.is_some();
        let mut uri_options = uri
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect::<Vec<_>>();
        let tls_disabled = uri_options.iter().any(|(key, value)| {
            matches!(key.to_ascii_lowercase().as_str(), "tls" | "ssl")
                && value.eq_ignore_ascii_case("false")
        });
        if custom_tls_files && tls_disabled {
            anyhow::bail!("MongoDB custom TLS files cannot be used when URI TLS is disabled");
        }
        let ssl_mode = config.ssl_mode.to_ascii_lowercase();
        let tls_required_by_mode = matches!(
            ssl_mode.as_str(),
            "require"
                | "required"
                | "verify-ca"
                | "verify_ca"
                | "verify-full"
                | "verify_identity"
                | "no-verify"
                | "insecure"
        );
        if custom_tls_files || tls_required_by_mode {
            set_mongodb_uri_option(&mut uri_options, "tls", "true");
        }
        if matches!(ssl_mode.as_str(), "no-verify" | "insecure") {
            set_mongodb_uri_option(&mut uri_options, "tlsInsecure", "true");
        }
        if let Some(ca_path) = &config.ssl_ca {
            set_mongodb_uri_option(&mut uri_options, "tlsCAFile", ca_path);
        }
        let mut tls_cert_file = None;
        if let (Some(cert_path), Some(key_path)) = (&config.ssl_cert, &config.ssl_key) {
            let cert = read_pem(cert_path)
                .await
                .context("read MongoDB client certificate")?;
            let key = read_pem(key_path)
                .await
                .context("read MongoDB client key")?;
            let cert_file = spawn_blocking(move || -> Result<_> {
                let mut file = tempfile::NamedTempFile::new()
                    .context("create temporary MongoDB client identity file")?;
                file.write_all(&cert)
                    .context("write MongoDB client certificate")?;
                file.write_all(b"\n")?;
                file.write_all(&key).context("write MongoDB client key")?;
                Ok(file)
            })
            .await
            .context(tr("创建 MongoDB 客户端身份文件失败"))??;
            set_mongodb_uri_option(
                &mut uri_options,
                "tlsCertificateKeyFile",
                cert_file.path().to_string_lossy(),
            );
            tls_cert_file = Some(cert_file);
        }
        uri.set_query(Some(
            &url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(&uri_options)
                .finish(),
        ));
        let mut ssh_tunnel = None;
        let tls_requested = scheme == "mongodb+srv"
            || uri_options.iter().any(|(key, value)| {
                (key.eq_ignore_ascii_case("tls") || key.eq_ignore_ascii_case("ssl"))
                    && value.eq_ignore_ascii_case("true")
                    || key.to_ascii_lowercase().starts_with("tls")
                        && !value.eq_ignore_ascii_case("false")
            });
        if config.ssh_tunnel.is_some() || forward.is_some() {
            if scheme == "mongodb+srv" {
                anyhow::bail!(tr(
                    "MongoDB SRV 发现无法通过单个隧道或代理端点路由，请改用 mongodb://"
                ));
            }
            if uri_options
                .iter()
                .any(|(key, _)| key.eq_ignore_ascii_case("replicaSet"))
            {
                anyhow::bail!(tr("MongoDB 副本集发现无法通过单个隧道或代理端点路由"));
            }
        }
        if let Some(ssh) = &config.ssh_tunnel {
            let tunnel = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                crate::db::ssh_tunnel::SshTunnel::open(
                    ssh,
                    ssh_secret,
                    host,
                    config.port.unwrap_or(27017),
                ),
            )
            .await
            .context(tr("SSH 隧道连接超时"))??;
            ssh_tunnel = Some(Arc::new(tunnel));
        }
        let local = forward.or_else(|| ssh_tunnel.as_ref().map(|t| t.local_addr()));
        if let Some(local) = local {
            uri.set_ip_host(local.ip())
                .map_err(|()| anyhow::anyhow!("invalid MongoDB tunnel host"))?;
            uri.set_port(Some(local.port()))
                .map_err(|()| anyhow::anyhow!("invalid MongoDB tunnel port"))?;
            let mut options = uri
                .query_pairs()
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect::<Vec<_>>();
            if let Some((_, value)) = options
                .iter_mut()
                .find(|(key, _)| key.eq_ignore_ascii_case("directConnection"))
            {
                *value = "true".to_owned();
            } else {
                options.push(("directConnection".to_owned(), "true".to_owned()));
            }
            keep_kerberos_host(&mut options, host);
            uri.set_query(Some(
                &url::form_urlencoded::Serializer::new(String::new())
                    .extend_pairs(options)
                    .finish(),
            ));
        }
        let address = uri
            .host_str()
            .filter(|_| local.is_none() && scheme != "mongodb+srv")
            .map(|host| (host.to_owned(), uri.port().unwrap_or(27017)));
        let client = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let client = if local.is_some() && tls_requested {
                let mut options = mongodb::options::ClientOptions::parse(uri.as_str()).await?;
                match &mut options.tls {
                    Some(mongodb::options::Tls::Enabled(tls)) => {
                        tls.server_name_override = Some(host.to_owned());
                    }
                    _ => anyhow::bail!("MongoDB TLS options were not enabled for the SSH tunnel"),
                }
                Client::with_options(options)?
            } else {
                Client::with_uri_str(uri.as_str()).await?
            };
            Ok::<_, anyhow::Error>(client)
        })
        .await
        .context(tr("连接 MongoDB 超时"))??;
        let driver = Self {
            client,
            database: database.to_owned(),
            time_limit: config
                .query_timeout_secs
                .map_or(30, i64::from)
                .clamp(1, 600)
                * 1_000,
            address,
            _ssh_tunnel: ssh_tunnel,
            _tls_cert_file: tls_cert_file,
            logger: None,
            next_cursor_query_id: AtomicU64::new(1),
            active_cursor_query: Mutex::new(None),
        };
        Ok(driver)
    }

    pub fn with_query_logger(mut self, logger: RawQueryLogger) -> Self {
        self.logger = Some(logger);
        self
    }
    pub(super) fn time_limit(&self) -> i64 {
        self.time_limit
    }
    /// Where the user wants to read. A plain command does not follow it by itself.
    pub(super) fn preference(&self) -> Option<SelectionCriteria> {
        self.client.selection_criteria().cloned()
    }
    pub(super) fn database(&self) -> &str {
        &self.database
    }
    pub(super) fn db(&self, name: &str) -> mongodb::Database {
        self.client.database(if name.is_empty() {
            &self.database
        } else {
            name
        })
    }
    pub(super) async fn collection_catalog(&self, database: &str) -> Result<Vec<Document>> {
        let command = format!("{{ listCollections: 1, nameOnly: false, $db: {database:?} }}");
        let started = Instant::now();
        let result = async {
            let cursor = self
                .db(database)
                .run_cursor_command(doc! {"listCollections": 1, "nameOnly": false})
                .await?;
            cursor.try_collect::<Vec<_>>().await
        }
        .await;
        self.log(
            &command,
            started,
            result.as_ref().map_or(0, |v| v.len() as u64),
            result.as_ref().err().map(ToString::to_string),
        );
        result.context("list MongoDB collections")
    }
    pub(super) fn log(&self, command: &str, started: Instant, rows: u64, error: Option<String>) {
        if let Some(logger) = &self.logger {
            logger.record(command, started.elapsed().as_millis() as u64, rows, error);
        }
    }

    fn begin_cursor_query(&self, command: String, started: Instant) -> u64 {
        let id = self.next_cursor_query_id.fetch_add(1, Ordering::Relaxed);
        *self.active_cursor_query.lock() = Some(ActiveCursorQuery {
            id,
            command,
            started,
        });
        id
    }

    fn finish_cursor_query(&self, id: u64) {
        let mut active = self.active_cursor_query.lock();
        if active.as_ref().is_some_and(|query| query.id == id) {
            *active = None;
        }
    }
}

/// The Kerberos ticket names the real server, not the local end of a tunnel.
fn keep_kerberos_host(options: &mut Vec<(String, String)>, host: &str) {
    const PROPERTIES: &str = "authMechanismProperties";
    if !options.iter().any(|(key, value)| {
        key.eq_ignore_ascii_case("authMechanism") && value.eq_ignore_ascii_case("GSSAPI")
    }) {
        return;
    }
    let service = format!("SERVICE_HOST:{host}");
    match options
        .iter_mut()
        .find(|(key, _)| key.eq_ignore_ascii_case(PROPERTIES))
    {
        Some((_, value)) if value.contains("SERVICE_HOST:") => {}
        Some((_, value)) => {
            value.push(',');
            value.push_str(&service);
        }
        None => options.push((PROPERTIES.to_owned(), service)),
    }
}

mod commands;
mod shell;
pub(crate) use commands::value_json;
pub use commands::{at_cursor, format_commands, parse_commands, parse_document, parse_value};
pub(crate) use shell::syntax_warning;

pub fn explain_command(input: &str, analyze: bool) -> Result<String> {
    let mut commands = parse_commands(input)?;
    if commands.len() != 1 {
        anyhow::bail!("Explain one MongoDB command at a time");
    }
    let mut command = commands.pop().context("MongoDB command is empty")?;
    let (name, _) = command_name(&command).context("MongoDB command is empty")?;
    if !matches!(name.as_str(), "find" | "aggregate") {
        anyhow::bail!("MongoDB explain is available for find and aggregate commands");
    }
    if is_write_command(&command) {
        anyhow::bail!("MongoDB explain is available for read queries only");
    }
    let database = command.remove("$db");
    let mut explain = doc! {
        "explain": command,
        "verbosity": if analyze { "executionStats" } else { "queryPlanner" },
    };
    if let Some(database) = database {
        explain.insert("$db", database);
    }
    Ok(serde_json::to_string(
        &Bson::Document(explain).into_relaxed_extjson(),
    )?)
}

/// Whether a `mapReduce` returns its result instead of writing a collection. Anything but
/// `{inline: …}` alone counts as writing.
fn returns_map_reduce(command: &Document) -> bool {
    command
        .get_document("out")
        .is_ok_and(|out| out.len() == 1 && out.contains_key("inline"))
}

pub fn is_write_command(command: &Document) -> bool {
    let name = command_name(command)
        .map(|(name, _)| name.as_str())
        .unwrap_or_default();
    if name == "aggregate"
        && command.get_array("pipeline").ok().is_some_and(|pipeline| {
            pipeline
                .iter()
                .filter_map(Bson::as_document)
                .any(|stage| stage.contains_key("$out") || stage.contains_key("$merge"))
        })
    {
        return true;
    }
    if name == "mapReduce" {
        return !returns_map_reduce(command);
    }
    !matches!(
        name,
        "ping"
            | "buildInfo"
            | "hello"
            | "serverStatus"
            | "listDatabases"
            | "listCollections"
            | "collStats"
            | "dbStats"
            | "find"
            | "aggregate"
            | "count"
            | "distinct"
            | "listIndexes"
            | "explain"
            | "validate"
            | "connectionStatus"
            | "replSetGetStatus"
    )
}

pub fn is_unsafe_command(command: &Document) -> bool {
    let Some((name, value)) = command_name(command) else {
        return false;
    };
    if name.starts_with("drop")
        || matches!(
            name.as_str(),
            "applyOps" | "bulkWrite" | "killOp" | "replSetReconfig"
        )
    {
        return true;
    }
    match name.as_str() {
        "shutdown" | "renameCollection" | "convertToCapped" => true,
        "delete" => value
            .as_str()
            .and_then(|_| {
                command.get_array("deletes").ok().map(|items| {
                    items.is_empty()
                        || items
                            .iter()
                            .filter_map(Bson::as_document)
                            .any(|item| item.get_document("q").map_or(true, Document::is_empty))
                })
            })
            .unwrap_or(true),
        "update" => command.get_array("updates").ok().is_some_and(|items| {
            items
                .iter()
                .filter_map(Bson::as_document)
                .any(|item| item.get_document("q").map_or(true, Document::is_empty))
        }),
        "findAndModify" => command
            .get_document("query")
            .map_or(true, Document::is_empty),
        "aggregate" => command.get_array("pipeline").ok().is_some_and(|pipeline| {
            pipeline
                .iter()
                .filter_map(Bson::as_document)
                .any(|stage| stage.contains_key("$out") || stage.contains_key("$merge"))
        }),
        "mapReduce" => !returns_map_reduce(command),
        _ => false,
    }
}

fn command_name(command: &Document) -> Option<(&String, &Bson)> {
    command.iter().find(|(name, _)| !name.starts_with('$'))
}

fn bson_value(value: &Bson) -> DbValue {
    match value {
        Bson::Double(value) => DbValue::Float(*value),
        Bson::String(value) => DbValue::Text(value.clone()),
        Bson::Array(_) | Bson::Document(_) => {
            DbValue::Json(serde_json::to_string(value).unwrap_or_else(|_| format!("{value:?}")))
        }
        Bson::Binary(value) => DbValue::Bytes(value.bytes.clone()),
        Bson::ObjectId(value) => DbValue::Text(value.to_hex()),
        Bson::Boolean(value) => DbValue::Bool(*value),
        Bson::DateTime(value) => chrono::DateTime::from_timestamp_millis(value.timestamp_millis())
            .map(|value| DbValue::DateTime(value.to_rfc3339()))
            .unwrap_or_else(|| DbValue::Int(value.timestamp_millis())),
        Bson::Null | Bson::Undefined => DbValue::Null,
        Bson::Int32(value) => DbValue::Int(*value as i64),
        Bson::Int64(value) => DbValue::Int(*value),
        Bson::Decimal128(value) => DbValue::Text(value.to_string()),
        _ => DbValue::Json(serde_json::to_string(value).unwrap_or_else(|_| format!("{value:?}"))),
    }
}

fn documents_result(documents: Vec<Document>) -> QueryResultSet {
    let names = documents
        .iter()
        .flat_map(|document| document.keys().cloned())
        .collect::<BTreeSet<_>>();
    let columns = names.into_iter().collect::<Vec<_>>();
    let rows = documents
        .iter()
        .map(|document| {
            columns
                .iter()
                .map(|column| {
                    document
                        .get(column)
                        .map(bson_value)
                        .unwrap_or(DbValue::Null)
                })
                .collect()
        })
        .collect::<Vec<Vec<DbValue>>>();
    QueryResultSet {
        columns: columns
            .iter()
            .map(|name| Column { name: name.clone() })
            .collect(),
        affected_rows: rows.len() as u64,
        rows: Arc::new(rows),
    }
}

pub(super) fn filter_document(raw: Option<&str>) -> Result<Document> {
    let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Ok(Document::new());
    };
    if raw.starts_with('{') {
        return parse_document(raw).context("MongoDB filter must be a JSON document");
    }
    let normalized = raw.replace(" AND ", "\n").replace(" and ", "\n");
    let mut clauses = Vec::new();
    for term in normalized
        .lines()
        .map(str::trim)
        .map(|term| term.trim_matches(['(', ')']))
        .filter(|term| !term.is_empty())
    {
        let Some((field, expression)) = term.split_once(' ') else {
            anyhow::bail!(
                "MongoDB filter clause must use a JSON document or field/operator/value expression"
            );
        };
        let field = field.trim_matches(['"', '`', '[', ']']);
        let expression = expression.trim();
        let (operator, value) = [
            "IS NOT NULL",
            "IS NULL",
            "LIKE",
            "IN",
            ">=",
            "<=",
            "!=",
            "=",
            ">",
            "<",
        ]
        .into_iter()
        .find_map(|op| expression.strip_prefix(op).map(|value| (op, value.trim())))
        .context("unsupported MongoDB filter operator")?;
        let clause = match operator {
            "IS NULL" => doc! {field: Bson::Null},
            "IS NOT NULL" => doc! {field: {"$ne": Bson::Null}},
            "IN" => {
                let values = value
                    .trim_start_matches('(')
                    .trim_end_matches(')')
                    .split(',')
                    .map(|value| {
                        parse_filter_value(value.trim().trim_matches('\'').trim_matches('"'))
                    })
                    .collect::<Vec<_>>();
                doc! {field: {"$in": values}}
            }
            "LIKE" => {
                let pattern = regex::escape(value.trim_matches('\''))
                    .replace('%', ".*")
                    .replace('_', ".");
                doc! {field: {"$regex": pattern, "$options": "i"}}
            }
            _ => {
                let value = value.trim_matches('\'').trim_matches('"');
                let parsed = parse_filter_value(value);
                let key = match operator {
                    "=" => "$eq",
                    "!=" => "$ne",
                    ">" => "$gt",
                    "<" => "$lt",
                    ">=" => "$gte",
                    _ => "$lte",
                };
                doc! {field: {key: parsed}}
            }
        };
        clauses.push(Bson::Document(clause));
    }
    Ok(if clauses.len() == 1 {
        clauses.remove(0).as_document().cloned().unwrap_or_default()
    } else {
        doc! {"$and": clauses}
    })
}

fn parse_filter_value(value: &str) -> Bson {
    if value.eq_ignore_ascii_case("true") {
        return Bson::Boolean(true);
    }
    if value.eq_ignore_ascii_case("false") {
        return Bson::Boolean(false);
    }
    if value.eq_ignore_ascii_case("null") {
        return Bson::Null;
    }
    if let Ok(value) = value.parse::<i64>() {
        return Bson::Int64(value);
    }
    if let Ok(value) = value.parse::<f64>() {
        return Bson::Double(value);
    }
    Bson::String(value.to_owned())
}

fn set_mongodb_uri_option(
    options: &mut Vec<(String, String)>,
    key: &str,
    value: impl Into<String>,
) {
    let value = value.into();
    if let Some((_, existing)) = options
        .iter_mut()
        .find(|(existing, _)| existing.eq_ignore_ascii_case(key))
    {
        *existing = value;
    } else {
        options.push((key.to_owned(), value));
    }
}

#[async_trait]
impl DatabaseDriver for MongoDriver {
    fn mongo_database(&self) -> Option<mongodb::Database> {
        Some(self.db(&self.database))
    }
    async fn ping(&self) -> Result<ServerInfo> {
        let started = Instant::now();
        let admin = self.client.database("admin");
        let ping = async {
            let ping = admin.run_command(doc! {"ping": 1}).into_future();
            match &self.address {
                Some((host, port)) => or_refused(host, *port, ping).await,
                None => Ok(ping.await?),
            }
        };
        let ping = tokio::time::timeout(std::time::Duration::from_secs(5), ping)
            .await
            .map_err(|_| anyhow::anyhow!(tr("连接 MongoDB 超时")))
            .flatten();
        self.log(
            "{ ping: 1 }",
            started,
            u64::from(ping.is_ok()),
            ping.as_ref().err().map(ToString::to_string),
        );
        ping.context("MongoDB ping failed")?;

        let started = Instant::now();
        let version_result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            self.client
                .database("admin")
                .run_command(doc! {"buildInfo": 1}),
        )
        .await
        .map_err(|_| anyhow::anyhow!(tr("读取 MongoDB 版本超时")))
        .and_then(|result| result.map_err(Into::into));
        self.log(
            "{ buildInfo: 1 }",
            started,
            u64::from(version_result.is_ok()),
            version_result.as_ref().err().map(ToString::to_string),
        );
        let version = version_result
            .ok()
            .and_then(|doc| doc.get_str("version").ok().map(str::to_owned))
            .unwrap_or_else(|| "MongoDB-compatible server".into());
        Ok(ServerInfo { version })
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        let started = Instant::now();
        let result = self.client.list_database_names().await;
        self.log(
            "{ listDatabases: 1 }",
            started,
            result
                .as_ref()
                .map_or(0, |databases| databases.len() as u64),
            result.as_ref().err().map(ToString::to_string),
        );
        Ok(result?)
    }

    async fn list_tables(&self, database: &str) -> Result<Vec<String>> {
        Ok(self
            .collection_catalog(database)
            .await?
            .iter()
            .filter(|item| item.get_str("type").ok() != Some("view"))
            .filter_map(|item| item.get_str("name").ok())
            // system.views and system.buckets.* are internal records, not
            // independently editable or restorable user collections.
            .filter(|name| !name.starts_with("system."))
            .map(str::to_owned)
            .collect())
    }

    async fn list_views(&self, database: &str) -> Result<Vec<String>> {
        Ok(self
            .collection_catalog(database)
            .await?
            .iter()
            .filter(|item| item.get_str("type").ok() == Some("view"))
            .filter_map(|item| item.get_str("name").ok().map(str::to_owned))
            .collect())
    }

    async fn describe_view(&self, database: &str, view: &str) -> Result<String> {
        let info = self
            .collection_catalog(database)
            .await?
            .into_iter()
            .find(|item| item.get_str("name").ok() == Some(view))
            .context("MongoDB view not found")?;
        Ok(serde_json::to_string_pretty(&info).unwrap_or_else(|_| format!("{info:?}")))
    }

    async fn list_indexes(&self, database: &str) -> Result<Vec<String>> {
        let mut names = Vec::new();
        for collection in self.list_tables(database).await? {
            let coll = self.db(database).collection::<Document>(&collection);
            let started = Instant::now();
            let result: Result<Vec<String>> = async {
                let mut cursor = coll.list_indexes().await?;
                let mut indexes = Vec::new();
                while let Some(index) = cursor.try_next().await? {
                    indexes.push(format!(
                        "{collection}.{}",
                        index
                            .options
                            .and_then(|options| options.name)
                            .unwrap_or_else(|| "(unnamed)".into())
                    ));
                }
                Ok(indexes)
            }
            .await;
            self.log(
                &format!("{{ listIndexes: {collection:?}, $db: {database:?} }}"),
                started,
                result.as_ref().map_or(0, |indexes| indexes.len() as u64),
                result.as_ref().err().map(ToString::to_string),
            );
            names.extend(result?);
        }
        Ok(names)
    }

    async fn describe_table(&self, database: &str, collection: &str) -> Result<TableSchema> {
        let coll = self.db(database).collection::<Document>(collection);
        let started = Instant::now();
        let documents_result: Result<Vec<Document>> = async {
            Ok(coll
                .find(doc! {})
                .limit(100)
                .await?
                .try_collect::<Vec<_>>()
                .await?)
        }
        .await;
        self.log(
            &format!("{{ find: {collection:?}, filter: {{}}, limit: 100, $db: {database:?} }}"),
            started,
            documents_result
                .as_ref()
                .map_or(0, |documents| documents.len() as u64),
            documents_result.as_ref().err().map(ToString::to_string),
        );
        let documents = documents_result?;
        let mut types = BTreeMap::<String, BTreeSet<String>>::new();
        for document in &documents {
            for (name, value) in document {
                types
                    .entry(name.clone())
                    .or_default()
                    .insert(format!("{:?}", value.element_type()));
            }
        }
        let columns = types
            .into_iter()
            .map(|(name, types)| TableColumn {
                primary_key: name == "_id",
                name,
                data_type: types.into_iter().collect::<Vec<_>>().join(" | "),
                nullable: true,
                default_value: None,
                extra: String::new(),
                comment: None,
            })
            .collect();
        let started = Instant::now();
        let indexes_result: Result<Vec<IndexSchema>> = async {
            let mut cursor = match coll.list_indexes().await {
                // A view has no indexes of its own, and the server refuses to list them.
                Err(error) if matches!(&*error.kind, ErrorKind::Command(e) if e.code == NOT_ON_VIEW) => {
                    return Ok(Vec::new());
                }
                cursor => cursor?,
            };
            let mut indexes = Vec::new();
            while let Some(index) = cursor.try_next().await? {
                let options: IndexOptions = index.options.unwrap_or_default();
                indexes.push(IndexSchema {
                    simple: false,
                    // A sparse index leaves out the documents without the field.
                    partial: options.partial_filter_expression.is_some()
                        || options.sparse == Some(true),
                    name: options.name.unwrap_or_default(),
                    columns: index.keys.keys().cloned().collect(),
                    unique: options.unique.unwrap_or(false),
                    index_type: "MongoDB index".into(),
                });
            }
            Ok(indexes)
        }
        .await;
        self.log(
            &format!("{{ listIndexes: {collection:?}, $db: {database:?} }}"),
            started,
            indexes_result
                .as_ref()
                .map_or(0, |indexes| indexes.len() as u64),
            indexes_result.as_ref().err().map(ToString::to_string),
        );
        let indexes = indexes_result?;
        let sample = documents
            .first()
            .map(|document| serde_json::to_string(document).unwrap_or_default())
            .unwrap_or_else(|| "{}".into());
        Ok(TableSchema {
            name: collection.into(),
            columns,
            indexes,
            foreign_keys: Vec::new(),
            ddl: format!(
                "// MongoDB collection `{collection}`\n// Sample document schema (up to 100 \
                 documents):\n{sample}"
            ),
        })
    }

    async fn execute_sql(&self, input: &str) -> Result<Vec<QueryResultSet>> {
        let commands = parse_commands(input)?;
        let mut results = Vec::new();
        let total = commands.len();
        for (index, mut command) in commands.into_iter().enumerate() {
            let started = Instant::now();
            let logged_command = serde_json::to_string(&command).unwrap_or_default();
            // The driver adds $db when serializing the wire command.
            let db = match command.remove("$db") {
                Some(Bson::String(name)) if !name.is_empty() => name,
                Some(_) => anyhow::bail!("MongoDB $db must name a database"),
                None => self.database.clone(),
            };
            let result = self
                .run_document(&db, command, &logged_command, started, None)
                .await;
            let rows = result.as_ref().map_or(0, |result| result.rows.len() as u64);
            self.log(
                &logged_command,
                started,
                rows,
                result.as_ref().err().map(ToString::to_string),
            );
            results.push(crate::db::batch_step(result, index, total)?);
        }
        Ok(results)
    }

    async fn describe_entry(&self, database: &str, name: &str) -> Result<Facts> {
        let facts = self.collection_facts(database, name).await?;
        Ok(facts.map_or(Facts::Missing, Facts::Text))
    }

    async fn read_only_query(&self, sql: &str, limit: usize) -> Result<(QueryResultSet, bool)> {
        self.read_command(sql, limit).await
    }

    async fn execute_transaction(&self, _statements: &[String]) -> Result<u64> {
        anyhow::bail!(tr(
            "MongoDB 不支持通用 SQL 事务批次，请使用文档编辑器或集合导入工具"
        ))
    }
    fn supports_transactions(&self) -> bool {
        false
    }

    async fn query_page(&self, request: PageQueryRequest) -> Result<QueryResultSet> {
        let filter = filter_document(request.where_clause.as_deref())?;
        let sort: Option<Document> = if request.order_by.is_empty() {
            None
        } else {
            Some(
                request
                    .order_by
                    .iter()
                    .map(|(field, desc)| (field.clone(), Bson::Int32(if *desc { -1 } else { 1 })))
                    .collect(),
            )
        };
        let started = Instant::now();
        let mut query = doc! {"find":&request.table,"filter":filter,
        "skip":i64::try_from(request.offset)?, "limit":i64::from(request.limit)};
        if let Some(sort) = sort {
            query.insert("sort", sort);
        }
        let command = format!(
            "find {} skip {} limit {}",
            request.table, request.offset, request.limit
        );
        let result = self
            .run_document(&self.database, query, &command, started, self.preference())
            .await;
        self.log(
            &command,
            started,
            result.as_ref().map_or(0, |result| result.rows.len() as u64),
            result.as_ref().err().map(ToString::to_string),
        );
        result
    }

    async fn count_rows(&self, collection: &str, where_clause: Option<&str>) -> Result<u64> {
        let filter = filter_document(where_clause)?;
        let started = Instant::now();
        let result = self
            .db(&self.database)
            .collection::<Document>(collection)
            .count_documents(filter)
            .await;
        self.log(
            &format!("countDocuments {collection}"),
            started,
            u64::from(result.is_ok()),
            result.as_ref().err().map(ToString::to_string),
        );
        Ok(result?)
    }

    async fn cancel_running_query(&self) -> Result<()> {
        let active_query = self.active_cursor_query.lock().take();
        if let Some(active_query) = active_query {
            // Dropping the in-flight cursor (when execute_sql/query_page is
            // cancelled) makes the MongoDB driver send killCursors.
            self.log(
                &active_query.command,
                active_query.started,
                0,
                Some("Query cancelled".into()),
            );
            return Ok(());
        }
        anyhow::bail!("MongoDB cannot cancel this command because it has no active cursor")
    }
}

#[cfg(test)]
mod tests {
    use anyhow::Context;
    use mongodb::bson::doc;

    use super::{MongoDriver, keep_kerberos_host};
    use crate::{
        config::connection::ConnectionConfig,
        db::{DatabaseDriver, PageQueryRequest, value::DbValue},
    };

    #[test]
    fn test_should_keep_the_kerberos_host_behind_a_tunnel() {
        let options = |properties: Option<&str>, mechanism: &str| {
            let mut options = vec![("authMechanism".to_owned(), mechanism.to_owned())];
            options.extend(
                properties.map(|value| ("authMechanismProperties".to_owned(), value.to_owned())),
            );
            keep_kerberos_host(&mut options, "db.test");
            options.into_iter().nth(1).map(|(_, value)| value)
        };
        assert_eq!(options(None, "SCRAM-SHA-256"), None);
        assert_eq!(
            options(None, "GSSAPI").as_deref(),
            Some("SERVICE_HOST:db.test")
        );
        assert_eq!(
            options(Some("SERVICE_NAME:mongo"), "GSSAPI").as_deref(),
            Some("SERVICE_NAME:mongo,SERVICE_HOST:db.test")
        );
        assert_eq!(
            options(Some("SERVICE_HOST:other"), "GSSAPI").as_deref(),
            Some("SERVICE_HOST:other")
        );
    }

    #[tokio::test]
    #[ignore = "requires TABULA_TEST_MONGODB_URI pointing to a disposable MongoDB database"]
    async fn mongodb_driver_live_connection_and_document_paging_smoke() {
        let uri = std::env::var("TABULA_TEST_MONGODB_URI")
            .expect("set TABULA_TEST_MONGODB_URI for this ignored integration test");
        let parsed_uri = url::Url::parse(&uri).expect("valid MongoDB URI");
        let password = parsed_uri.password().map(|password| {
            percent_encoding::percent_decode_str(password)
                .decode_utf8_lossy()
                .into_owned()
        });
        let config = ConnectionConfig::from_uri("MongoDB integration test", &uri)
            .expect("valid MongoDB connection configuration");
        let driver = MongoDriver::connect(&config, password.as_deref(), None, None)
            .await
            .expect("connect to MongoDB");
        let server = driver.ping().await.expect("ping MongoDB");
        assert!(!server.version.is_empty(), "MongoDB version is empty");

        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after Unix epoch")
            .as_nanos();
        let collection = format!("tabula_it_{}_{}", std::process::id(), suffix);
        let view = format!("{collection}_view");
        let db = driver.client.database(&driver.database);
        db.collection::<mongodb::bson::Document>(&collection)
            .insert_many([
                doc! {"id": 1, "payload": "alpha"},
                doc! {"id": 2, "payload": "beta"},
            ])
            .await
            .expect("insert MongoDB smoke documents");

        let result = async {
            let collections = driver.list_tables(&driver.database).await?;
            anyhow::ensure!(
                collections.contains(&collection),
                "MongoDB collection catalog omitted the smoke collection"
            );
            let page = driver
                .query_page(PageQueryRequest {
                    table: collection.clone(),
                    schema: None,
                    limit: 10,
                    offset: 0,
                    order_by: vec![("id".into(), false)],
                    where_clause: Some(r#"{"id":2}"#.into()),
                })
                .await?;
            anyhow::ensure!(
                page.rows.len() == 1,
                "filtered MongoDB page returned wrong row count"
            );
            let id_column = page
                .columns
                .iter()
                .position(|column| column.name == "id")
                .context("missing id column")?;
            let payload_column = page
                .columns
                .iter()
                .position(|column| column.name == "payload")
                .context("missing payload column")?;
            anyhow::ensure!(page.rows[0][id_column] == DbValue::Int(2));
            anyhow::ensure!(page.rows[0][payload_column] == DbValue::Text("beta".into()));
            anyhow::ensure!(driver.count_rows(&collection, Some(r#"{"id":2}"#)).await? == 1);
            db.run_command(
                doc! {"create": &view, "viewOn": &collection, "pipeline": [{"$match": {"id": 2}}]},
            )
            .await?;
            let described = driver.describe_table(&driver.database, &view).await?;
            anyhow::ensure!(
                described
                    .columns
                    .iter()
                    .any(|column| column.name == "payload")
            );
            anyhow::ensure!(described.indexes.is_empty());
            Ok::<_, anyhow::Error>(())
        }
        .await;
        let view_cleanup = db.collection::<mongodb::bson::Document>(&view).drop().await;
        let cleanup = db
            .collection::<mongodb::bson::Document>(&collection)
            .drop()
            .await;
        result.expect("MongoDB collection catalog and paging smoke test");
        view_cleanup.expect("drop MongoDB smoke view");
        cleanup.expect("drop MongoDB smoke collection");
    }
}
