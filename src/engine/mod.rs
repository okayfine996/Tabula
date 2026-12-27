//! Database engines. Each engine describes itself, and the rest of the app asks the engine
//! instead of matching on [`DatabaseKind`]. See `specs/database-engine-design.md`.
//!
//! `async_trait` is used because engines are called through `&'static dyn Engine`.
use std::{net::SocketAddr, sync::Arc};

use anyhow::{Context, Result};
use async_trait::async_trait;
use secrecy::SecretString;
use sqlparser::dialect::{Dialect, GenericDialect};
use url::Url;

mod accounts;
mod backup;
pub mod clickhouse;
mod connect;
pub mod data;
mod design;
mod dialect;
mod editor;
pub mod explain;
mod info;
mod language;
mod maintenance;
pub mod mongodb;
mod monitor;
mod mysql;
pub mod network;
mod objects;
pub mod odbc;
pub mod oracle;
mod postgres;
pub mod redis;
mod refusal;
pub mod snowflake;
pub mod sqlite;
pub mod sqlserver;
#[cfg(test)]
mod tests;
mod writes;

pub use accounts::{AccountRules, Accounts, GRANT_LIMIT};
pub use backup::{BackupRules, ServerBackup};
pub(crate) use connect::{SshAccess, open, open_with_access};
pub use data::{ColumnTypes, Conflicts, DataRules, IdentityInsert, Merge, ReadRules, TableData};
pub use design::{
    ColumnDifference, ColumnTarget, DesignRules, DropIndex, ForeignKeyActions, ForeignKeyRules,
    Identity, Stored, TableDesign, TableOption, Wanted,
};
pub use dialect::{
    GuardRules, LexicalRules, MetaCommand, NameLimit, NameQuotes, Paging, ScriptStyle, SqlRules,
    TableName, TextRules, UNKNOWN,
};
pub use editor::{EditorRules, NameRules, PLAIN, SNIPPETS};
pub use explain::Explain;
pub use info::{
    ConnectionOption, DataModel, EngineInfo, FormKind, Namespace, Transport, UriScheme,
};
pub use language::{CommandLanguage, ReadCommands, Statement};
pub use maintenance::{Maintenance, Target};
pub use monitor::Monitor;
pub use objects::{BEFORE_AND_AFTER, ObjectRules, Objects, Parts, TablePart};
pub use writes::WriteRules;

use crate::{
    config::connection::{ConnectionConfig, DatabaseKind, driver_options},
    db::DatabaseDriver,
    i18n::tr,
    state::RawQueryLogger,
};

/// Everything Tabula knows about one database engine.
#[async_trait]
pub trait Engine: Send + Sync {
    fn info(&self) -> &'static EngineInfo;

    /// How SQL is written. An engine with its own command language returns [`UNKNOWN`].
    fn rules(&self) -> &'static SqlRules;

    /// The command language of an engine without SQL.
    fn commands(&self) -> Option<&'static dyn CommandLanguage> {
        None
    }

    /// The grammar for editor features. They only advise, so the generic one is safe.
    fn parser(&self) -> &'static dyn Dialect {
        &GenericDialect {}
    }

    /// How rows are written. `None` means that the engine has no tables.
    fn data(&self) -> Option<&'static dyn TableData> {
        None
    }

    /// How tables are created and changed. `None` hides the table designer.
    fn design(&self) -> Option<&'static dyn TableDesign> {
        None
    }

    /// How plans are read. `None` hides them.
    fn explain(&self) -> Option<&'static dyn Explain> {
        None
    }

    /// What the server reports about itself. `None` hides the monitor.
    fn monitor(&self) -> Option<&'static dyn Monitor> {
        None
    }

    /// Maintenance commands. `None` hides them.
    fn maintenance(&self) -> Option<&'static dyn Maintenance> {
        None
    }

    /// Views, routines and other objects. `None` hides the object browser.
    fn objects(&self) -> Option<&'static dyn Objects> {
        None
    }

    /// Backups on the disk of the server. `None` hides them.
    fn server_backup(&self) -> Option<&'static dyn ServerBackup> {
        None
    }

    /// Accounts and their privileges. `None` if SQL does not manage them.
    fn accounts(&self) -> Option<&'static dyn Accounts> {
        None
    }

    /// Words for the query editor.
    fn editor(&self) -> &'static EditorRules {
        &PLAIN
    }

    /// The query behind a console shortcut, or `None` if the engine has no such list.
    fn console(&self, _command: MetaCommand<'_>) -> Option<String> {
        None
    }

    /// Whether [`DatabaseDriver::read_only_query`] works. The server has to refuse every write in
    /// it: plain ones, several statements, writing CTEs and functions, and statements that end
    /// the read-only state. `live_read_only_queries_cannot_write` has to pass first.
    ///
    /// No server of an engine without SQL can do that. There the driver only runs commands from
    /// [`CommandLanguage::reading`], and a live test has to show that each of them reads and that
    /// the server cannot be stopped with them.
    fn read_only(&self) -> bool {
        false
    }

    /// How [`DatabaseDriver::write_statement`] works here, or `None` if nobody has tested it.
    /// `live_writes_wait_for_a_decision` has to pass first.
    fn writes(&self) -> Option<&'static WriteRules> {
        None
    }

    /// Opens a driver. Secrets are resolved and the forwarder of an HTTP tunnel or a proxy is
    /// already running. An engine never reads the keyring.
    async fn connect(&self, context: ConnectContext<'_>) -> Result<Arc<dyn DatabaseDriver>>;

    /// The port that is stored for an address without one. `tls` tells whether the address asks
    /// for encryption, and `options` are the stored options.
    fn stored_port(&self, scheme: &UriScheme, tls: bool, _options: Option<&str>) -> Option<u16> {
        scheme.port_for(tls)
    }

    /// Checks the options of an address and returns the ones to store. `tunneled` tells whether
    /// the address asks for an SSH tunnel.
    fn uri_options(&self, url: &Url, _database: &str, _tunneled: bool) -> Result<Option<String>> {
        if self.info().keeps_uri_options {
            driver_options(url)
        } else {
            Ok(None)
        }
    }

    /// The TLS mode of an address without an `sslmode`.
    fn implied_ssl_mode(&self, _url: &Url, scheme: &UriScheme) -> &'static str {
        if scheme.tls { "require" } else { "prefer" }
    }

    /// Splits the path of an address into a database and a schema.
    fn split_path(&self, path: String) -> (String, Option<String>) {
        (path, None)
    }

    /// Whether this connection sends HTTP requests. Differs from the transport only for an engine
    /// with several protocols.
    fn uses_http(&self, _config: &ConnectionConfig) -> bool {
        self.info().transport == Transport::Http
    }
}

pub struct ConnectContext<'a> {
    pub config: &'a ConnectionConfig,
    pub password: Option<&'a str>,
    pub ssh_secret: Option<&'a SecretString>,
    pub proxy_password: Option<&'a SecretString>,
    /// Local address that forwards to the server through an HTTP tunnel or a proxy.
    pub forward: Option<SocketAddr>,
    pub logger: RawQueryLogger,
}

/// The namespaces that a connection can compare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogScope {
    Schemas,
    Databases,
}

/// Every engine, in the order of the connection form.
pub const ALL: [DatabaseKind; 11] = [
    DatabaseKind::Sqlite,
    DatabaseKind::Postgres,
    DatabaseKind::Mysql,
    DatabaseKind::MariaDb,
    DatabaseKind::Clickhouse,
    DatabaseKind::Redis,
    DatabaseKind::MongoDb,
    DatabaseKind::SqlServer,
    DatabaseKind::Oracle,
    DatabaseKind::Snowflake,
    DatabaseKind::Odbc,
];

impl DatabaseKind {
    /// The only place that maps a kind to behavior. Never add `_ =>`.
    pub fn engine(&self) -> &'static dyn Engine {
        match self {
            Self::Sqlite => &sqlite::Sqlite,
            Self::Postgres => &postgres::Postgres,
            Self::Mysql => &mysql::MYSQL,
            Self::MariaDb => &mysql::MARIADB,
            Self::Clickhouse => &clickhouse::ClickHouse,
            Self::Redis => &redis::Redis,
            Self::SqlServer => &sqlserver::SqlServer,
            Self::Oracle => &oracle::Oracle,
            Self::Snowflake => &snowflake::Snowflake,
            Self::MongoDb => &mongodb::MongoDb,
            Self::Odbc => &odbc::Odbc,
        }
    }

    pub fn info(&self) -> &'static EngineInfo {
        self.engine().info()
    }

    pub fn rules(&self) -> &'static SqlRules {
        self.engine().rules()
    }

    /// Whether one session reaches the tables of every schema, because statements name it.
    pub fn spans_schemas(&self) -> bool {
        self.info().switches_schema() && self.rules().text.page_schema
    }

    /// Whether two namespaces of one connection can be compared, and which kind they are.
    pub fn compares(&self) -> Option<CatalogScope> {
        if self.spans_schemas() {
            Some(CatalogScope::Schemas)
        } else if self.rules().text.qualified && !self.info().has_schemas() {
            Some(CatalogScope::Databases)
        } else {
            None
        }
    }

    /// Whether SQL reads the tables. An engine that is known only after connecting is left out.
    pub fn has_tables(&self) -> bool {
        matches!(
            self.info().model,
            DataModel::Relational | DataModel::Analytical
        )
    }

    /// How rows are written.
    ///
    /// # Errors
    ///
    /// If the engine has no tables.
    pub fn data(&self) -> Result<&'static dyn TableData> {
        self.engine()
            .data()
            .with_context(|| tr("该数据库没有可写入的表"))
    }

    /// How tables are created and changed.
    ///
    /// # Errors
    ///
    /// If the engine has no tables that Tabula can change.
    pub fn design(&self) -> Result<&'static dyn TableDesign> {
        self.engine()
            .design()
            .with_context(|| tr("该数据库不支持设计表结构"))
    }

    /// The engine that a URI scheme names.
    pub fn from_scheme(scheme: &str) -> Option<(Self, &'static UriScheme)> {
        ALL.iter().find_map(|kind| {
            let found = kind.info().schemes.iter().find(|s| s.name == scheme)?;
            Some((kind.clone(), found))
        })
    }
}
