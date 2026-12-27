mod console;
#[cfg(test)]
mod external_tests;
#[cfg(test)]
mod mysql_tests;
mod options;
mod postgres;
#[cfg(test)]
mod secure_tests;
mod write;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result};
use async_trait::async_trait;
use options::Endpoint;
use parking_lot::Mutex;
use secrecy::SecretString;
use sqlx::{
    AssertSqlSafe, Column as SqlxColumn, MySqlPool, PgPool, Row, TypeInfo,
    mysql::{MySqlPoolOptions, MySqlRow, types::MySqlTime},
    postgres::PgPoolOptions,
};

use crate::{
    config::connection::{ConnectionConfig, DatabaseKind},
    db::{
        Column, DatabaseDriver, PageQueryRequest, QueryResultSet, ServerInfo,
        schema::{ForeignKeySchema, IndexSchema, TableColumn, TableSchema},
        string_literal,
        value::DbValue,
        writing::{Decision, Write, Written},
    },
    i18n::{tf, tr},
    state::RawQueryLogger,
};

fn record_raw_query(
    logger: Option<&RawQueryLogger>,
    sql: &str,
    started: std::time::Instant,
    rows: u64,
    error: Option<String>,
) {
    if let Some(logger) = logger {
        logger.record(sql, started.elapsed().as_millis() as u64, rows, error);
    }
}

async fn mysql_constraints(
    pool: &MySqlPool,
    database: &str,
    table: &str,
    logger: Option<&RawQueryLogger>,
) -> Result<(Vec<IndexSchema>, Vec<ForeignKeySchema>)> {
    const INDEX_SQL: &str = "select index_name,cast(non_unique as \
                             signed),column_name,index_type,cast(column_name is not null and \
                             sub_part is null and s.collation='A' as signed) from \
                             information_schema.statistics s where table_schema=? and \
                             table_name=? order by index_name,seq_in_index";
    let started = std::time::Instant::now();
    let index_result = sqlx::query(INDEX_SQL)
        .bind(database)
        .bind(table)
        .fetch_all(pool)
        .await;
    record_raw_query(
        logger,
        INDEX_SQL,
        started,
        index_result.as_ref().map_or(0, |rows| rows.len() as u64),
        index_result.as_ref().err().map(ToString::to_string),
    );
    let rows = index_result?;
    let mut groups = BTreeMap::<String, IndexSchema>::new();
    // MySQL exposes INFORMATION_SCHEMA names in uppercase while MariaDB
    // can preserve the query's spelling. Decode our fixed SELECTs by ordinal.
    for r in rows {
        let name: String = r.try_get_unchecked(0)?;
        let unique: i64 = r.try_get(1)?;
        let col: String = r
            .try_get_unchecked::<Option<String>, _>(2)?
            .unwrap_or_else(|| tr("(表达式)").into());
        let kind: String = r.try_get_unchecked(3)?;
        let entry = groups.entry(name.clone()).or_insert(IndexSchema {
            name,
            unique: unique == 0,
            index_type: kind,
            columns: vec![],
            simple: true,
            // MySQL and MariaDB have no such indexes.
            partial: false,
        });
        entry.simple &= r.try_get::<Option<i64>, _>(4)? == Some(1);
        entry.columns.push(col);
    }
    let indexes = groups.into_values().collect();
    const FOREIGN_KEY_SQL: &str =
        "select k.constraint_name,k.column_name,k.referenced_table_schema,k.referenced_table_name,\
         k.referenced_column_name,r.update_rule,r.delete_rule from \
         information_schema.key_column_usage k join information_schema.referential_constraints r \
         on r.constraint_schema=k.constraint_schema and r.constraint_name=k.constraint_name and \
         r.table_name=k.table_name where k.table_schema=? and k.table_name=? and \
         k.referenced_table_name is not null order by k.constraint_name,k.ordinal_position";
    let started = std::time::Instant::now();
    let foreign_result = sqlx::query(FOREIGN_KEY_SQL)
        .bind(database)
        .bind(table)
        .fetch_all(pool)
        .await;
    record_raw_query(
        logger,
        FOREIGN_KEY_SQL,
        started,
        foreign_result.as_ref().map_or(0, |rows| rows.len() as u64),
        foreign_result.as_ref().err().map(ToString::to_string),
    );
    let rows = foreign_result?;
    let foreign_keys = rows
        .iter()
        .map(|r| {
            Ok(ForeignKeySchema {
                name: r.try_get_unchecked(0)?,
                column: r.try_get_unchecked(1)?,
                referenced_table: r.try_get_unchecked(3)?,
                referenced_schema: r.try_get_unchecked(2)?,
                referenced_column: r.try_get_unchecked(4)?,
                on_update: r.try_get_unchecked(5)?,
                on_delete: r.try_get_unchecked(6)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((indexes, foreign_keys))
}

pub enum NetworkDriver {
    Postgres(PgPool, Arc<AtomicU64>, DriverContext),
    Mysql(MySqlPool, Arc<AtomicU64>, DriverContext),
}
pub struct DriverContext {
    dialect: DatabaseKind,
    transaction: Mutex<crate::db::Transaction>,
    /// The editor can see other tables than the rest of the app.
    own_tables: AtomicBool,
    console: tokio::sync::Mutex<console::Session>,
    browser: tokio::sync::Mutex<console::Session>,
    _tunnel: Option<Arc<crate::db::ssh_tunnel::SshTunnel>>,
    logger: Option<RawQueryLogger>,
}
impl NetworkDriver {
    pub fn with_query_logger(mut self, logger: RawQueryLogger) -> Self {
        match &mut self {
            Self::Postgres(_, _, context) | Self::Mysql(_, _, context) => {
                context.logger = Some(logger);
            }
        }
        self
    }

    fn context(&self) -> &DriverContext {
        match self {
            Self::Postgres(_, _, context) | Self::Mysql(_, _, context) => context,
        }
    }

    fn query_logger(&self) -> Option<&RawQueryLogger> {
        self.context().logger.as_ref()
    }

    fn log_query(&self, sql: &str, started: std::time::Instant, rows: u64, error: Option<String>) {
        record_raw_query(self.query_logger(), sql, started, rows, error);
    }

    #[cfg(test)]
    pub async fn connect(
        config: &ConnectionConfig,
        password: Option<&str>,
        ssh_secret: Option<&SecretString>,
    ) -> Result<Self> {
        Self::connect_with_transport(config, password, ssh_secret, None).await
    }

    pub(crate) async fn connect_with_transport(
        config: &ConnectionConfig,
        password: Option<&str>,
        ssh_secret: Option<&SecretString>,
        tunnel_override: Option<std::net::SocketAddr>,
    ) -> Result<Self> {
        let connect_timeout = config
            .connect_timeout_secs
            .map_or(std::time::Duration::from_secs(5), |s| {
                std::time::Duration::from_secs(u64::from(s))
            });
        let connect_deadline = tokio::time::Instant::now() + connect_timeout;
        let remote_host = config.host.as_deref().context("missing database host")?;
        let remote_port = config.port.unwrap_or(match config.kind {
            DatabaseKind::Postgres => 5432,
            _ => 3306,
        });
        let ssh_tunnel = if let Some(ssh) = &config.ssh_tunnel {
            let tunnel = tokio::time::timeout_at(
                connect_deadline,
                crate::db::ssh_tunnel::SshTunnel::open(ssh, ssh_secret, remote_host, remote_port),
            )
            .await
            .context(tr("SSH 隧道连接超时"))??;
            Some(Arc::new(tunnel))
        } else {
            None
        };
        let endpoint = Endpoint {
            host: remote_host,
            port: remote_port,
            tunnel: tunnel_override.or_else(|| ssh_tunnel.as_ref().map(|t| t.local_addr())),
        };
        let charset = config.charset.clone().filter(|s| !s.is_empty());
        let init_sql = config.init_sql.clone().filter(|s| !s.trim().is_empty());
        match config.kind {
            DatabaseKind::Postgres => {
                let options =
                    tokio::time::timeout_at(connect_deadline, endpoint.postgres(config, password))
                        .await
                        .context(tr("准备 PostgreSQL 连接超时"))??;
                // Startup options split on spaces before Postgres parses identifiers.
                // Bind the schema as data on every connection, including replacements.
                let schema = config.schema.clone().filter(|s| !s.is_empty());
                let pool = tokio::time::timeout_at(
                    connect_deadline,
                    endpoint.or_refused(
                        PgPoolOptions::new()
                            .acquire_timeout(connect_timeout)
                            .after_connect(move |conn, _| {
                                let schema = schema.clone();
                                let charset = charset.clone();
                                let init_sql = init_sql.clone();
                                Box::pin(async move {
                                    if let Some(name) = schema {
                                        sqlx::query(
                                            "SELECT pg_catalog.set_config('search_path', \
                                             pg_catalog.quote_ident($1), false)",
                                        )
                                        .bind(name)
                                        .execute(&mut *conn)
                                        .await?;
                                    }
                                    if let Some(enc) = charset {
                                        sqlx::query(
                                            "SELECT pg_catalog.set_config('client_encoding', $1, \
                                             false)",
                                        )
                                        .bind(enc)
                                        .execute(&mut *conn)
                                        .await?;
                                    }
                                    if let Some(sql) = init_sql {
                                        sqlx::raw_sql(AssertSqlSafe(sql))
                                            .execute(&mut *conn)
                                            .await?;
                                    }
                                    Ok(())
                                })
                            })
                            .connect_with(options),
                    ),
                )
                .await
                .context(tr("连接 PostgreSQL 超时"))??;
                Ok(Self::Postgres(
                    pool,
                    Arc::new(AtomicU64::new(0)),
                    DriverContext {
                        dialect: config.kind.clone(),
                        transaction: Default::default(),
                        own_tables: Default::default(),
                        console: Default::default(),
                        browser: Default::default(),
                        _tunnel: ssh_tunnel,
                        logger: None,
                    },
                ))
            }
            DatabaseKind::Mysql | DatabaseKind::MariaDb => {
                let options =
                    tokio::time::timeout_at(connect_deadline, endpoint.mysql(config, password))
                        .await
                        .context(tr("准备 MySQL / MariaDB 连接超时"))??;
                let pool = tokio::time::timeout_at(
                    connect_deadline,
                    endpoint.or_refused(
                        MySqlPoolOptions::new()
                            .acquire_timeout(connect_timeout)
                            .after_connect(move |conn, _| {
                                let charset = charset.clone();
                                let init_sql = init_sql.clone();
                                Box::pin(async move {
                                    if let Some(enc) = charset {
                                        let stmt = format!("SET NAMES `{}`", enc.replace('`', ""));
                                        sqlx::query(AssertSqlSafe(stmt))
                                            .execute(&mut *conn)
                                            .await?;
                                    }
                                    if let Some(sql) = init_sql {
                                        sqlx::raw_sql(AssertSqlSafe(sql))
                                            .execute(&mut *conn)
                                            .await?;
                                    }
                                    // Generated literals double each backslash. This mode would
                                    // store both of them.
                                    sqlx::raw_sql(
                                        "SET SESSION \
                                         sql_mode=REPLACE(@@SESSION.sql_mode,'\
                                         NO_BACKSLASH_ESCAPES','')",
                                    )
                                    .execute(&mut *conn)
                                    .await?;
                                    Ok(())
                                })
                            })
                            .connect_with(options),
                    ),
                )
                .await
                .context(tr("连接 MySQL / MariaDB 超时"))?
                .map_err(|error| match error.downcast_ref::<sqlx::Error>() {
                    Some(sqlx::Error::Configuration(reason))
                        if reason.to_string().starts_with("RSA auth backend disabled") =>
                    {
                        error
                            .context(tr("服务器要求完整身份验证。请在连接设置中启用 \
                                         TLS，建议验证证书和主机名"))
                    }
                    _ => error,
                })?;
                Ok(Self::Mysql(
                    pool,
                    Arc::new(AtomicU64::new(0)),
                    DriverContext {
                        dialect: config.kind.clone(),
                        transaction: Default::default(),
                        own_tables: Default::default(),
                        console: Default::default(),
                        browser: Default::default(),
                        _tunnel: ssh_tunnel,
                        logger: None,
                    },
                ))
            }
            _ => anyhow::bail!("network driver requires PostgreSQL, MySQL or MariaDB"),
        }
    }
}
/// The definition of a view, and whether the view is materialized.
const POSTGRES_VIEW_SQL: &str = "select pg_get_viewdef(c.oid, true), c.relkind = 'm' from \
                                 pg_catalog.pg_class c where c.oid = $1::regclass";

// Linux servers can expose case-sensitive catalog names as VARBINARY.
// These specific columns always contain identifiers in the connection charset.
fn mysql_catalog_name(row: MySqlRow) -> sqlx::Result<String> {
    row.try_get_unchecked(0)
}

/// Whether a column holds only flags. `TINYINT(1)` and `BIT` are how a flag is declared, but both
/// also store larger numbers, which a boolean would change.
fn mysql_flags(rows: &[MySqlRow], index: usize) -> bool {
    let is_flag = |row: &MySqlRow| {
        let number = match row.columns()[index].type_info().name() {
            "BOOLEAN" => row.try_get::<Option<i64>, _>(index).ok(),
            "BIT" => row
                .try_get::<Option<u64>, _>(index)
                .ok()
                .map(|bits| bits.map(|bits| i64::try_from(bits).unwrap_or(i64::MAX))),
            _ => None,
        };
        number.is_some_and(|number| number.is_none_or(|number| matches!(number, 0 | 1)))
    };
    rows.iter().all(is_flag)
}

/// A `TIME` that is not a time of day: it is negative or has more than 24 hours.
fn mysql_duration(value: &MySqlTime) -> String {
    let sign = if value.is_negative() { "-" } else { "" };
    let (hours, minutes, seconds) = (value.hours(), value.minutes(), value.seconds());
    let whole = format!("{sign}{hours:02}:{minutes:02}:{seconds:02}");
    match value.microseconds() {
        0 => whole,
        fraction => format!("{whole}.{fraction:06}"),
    }
}

/// A date without a month or a day, such as `0000-00-00`, which no calendar type can hold. The
/// binary protocol sends its length, the date and the time, and leaves out trailing zeros.
fn mysql_partial_date(raw: &[u8], with_time: bool) -> Option<String> {
    let (&length, fields) = raw.split_first()?;
    if length.is_ascii_digit() {
        let text = std::str::from_utf8(raw).ok()?;
        return text.contains("-00").then(|| text.to_owned());
    }
    if fields.len() != usize::from(length) || !matches!(length, 0 | 4 | 7 | 11) {
        return None;
    }
    let field = |index: usize| fields.get(index).copied().unwrap_or_default();
    let year = u16::from_le_bytes([field(0), field(1)]);
    let (month, day) = (field(2), field(3));
    if month != 0 && day != 0 {
        return None;
    }
    let date = format!("{year:04}-{month:02}-{day:02}");
    if !with_time {
        return Some(date);
    }
    let time = format!("{date} {:02}:{:02}:{:02}", field(4), field(5), field(6));
    let fraction = u32::from_le_bytes([field(7), field(8), field(9), field(10)]);
    Some(if fraction == 0 {
        time
    } else {
        format!("{time}.{fraction:06}")
    })
}

fn mysql_set(rows: Vec<MySqlRow>, fallback_columns: Vec<Column>) -> QueryResultSet {
    let columns: Vec<Column> = rows.first().map_or(fallback_columns, |row| {
        row.columns()
            .iter()
            .map(|column| Column {
                name: column.name().to_owned(),
            })
            .collect()
    });
    let flags: Vec<bool> = (0..columns.len()).map(|i| mysql_flags(&rows, i)).collect();
    let values = rows
        .iter()
        .map(|r| {
            (0..columns.len())
                .map(|i| {
                    let mysql_type = r.columns()[i].type_info().name();
                    // The driver reads a zero date as NULL of any type.
                    if matches!(mysql_type, "DATE" | "DATETIME" | "TIMESTAMP")
                        && let Ok(raw) = r.try_get_unchecked::<&[u8], _>(i)
                        && let Some(date) = mysql_partial_date(raw, mysql_type != "DATE")
                    {
                        return DbValue::DateTime(date);
                    }
                    if mysql_type == "DECIMAL"
                        && let Ok(v) = r.try_get_unchecked::<Option<String>, _>(i)
                    {
                        return v.map(DbValue::Text).unwrap_or(DbValue::Null);
                    }
                    if flags[i]
                        && let Ok(v) = r.try_get::<Option<bool>, _>(i)
                    {
                        return v.map(DbValue::Bool).unwrap_or(DbValue::Null);
                    }
                    if let Ok(v) = r.try_get::<Option<i64>, _>(i) {
                        return v.map(DbValue::Int).unwrap_or(DbValue::Null);
                    }
                    if let Ok(v) = r.try_get::<Option<u64>, _>(i) {
                        return v
                            .map(|number| {
                                i64::try_from(number)
                                    .map(DbValue::Int)
                                    .unwrap_or_else(|_| DbValue::Text(number.to_string()))
                            })
                            .unwrap_or(DbValue::Null);
                    }
                    if let Ok(v) = r.try_get::<Option<f64>, _>(i) {
                        return v.map(DbValue::Float).unwrap_or(DbValue::Null);
                    }
                    // The generic SQLx JSON decoder also accepts strings
                    // and BLOBs. Decoding these as JSON loses whitespace and
                    // can even turn binary data into a different value.
                    if mysql_type == "JSON"
                        && let Ok(v) = r.try_get_unchecked::<Option<String>, _>(i)
                    {
                        return v.map(DbValue::Json).unwrap_or(DbValue::Null);
                    }
                    // Preserve the server session's calendar representation. A
                    // DATETIME has no offset, and MariaDB rejects RFC 3339 suffixes.
                    if let Ok(v) = r.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>(i) {
                        return v
                            .map(|value| DbValue::DateTime(value.naive_utc().to_string()))
                            .unwrap_or(DbValue::Null);
                    }
                    if let Ok(v) = r.try_get::<Option<chrono::NaiveDate>, _>(i) {
                        return v
                            .map(|value| DbValue::DateTime(value.to_string()))
                            .unwrap_or(DbValue::Null);
                    }
                    if let Ok(v) = r.try_get::<Option<chrono::NaiveTime>, _>(i) {
                        return v
                            .map(|value| DbValue::DateTime(value.to_string()))
                            .unwrap_or(DbValue::Null);
                    }
                    if let Ok(v) = r.try_get::<Option<MySqlTime>, _>(i) {
                        return v
                            .map(|value| DbValue::DateTime(mysql_duration(&value)))
                            .unwrap_or(DbValue::Null);
                    }
                    if let Ok(v) = r.try_get::<Option<String>, _>(i) {
                        return v.map(DbValue::Text).unwrap_or(DbValue::Null);
                    }
                    if let Ok(v) = r.try_get::<Option<Vec<u8>>, _>(i) {
                        return v.map(DbValue::Bytes).unwrap_or(DbValue::Null);
                    }
                    // Preserve uncommon server values as bytes instead of
                    // silently changing a non-NULL cell into a SQL NULL.
                    r.try_get_unchecked::<Option<Vec<u8>>, _>(i)
                        .ok()
                        .flatten()
                        .map(DbValue::Bytes)
                        .unwrap_or(DbValue::Null)
                })
                .collect()
        })
        .collect();
    QueryResultSet {
        columns,
        rows: std::sync::Arc::new(values),
        affected_rows: 0,
    }
}
fn returns_rows(sql: &str, mysql: bool) -> bool {
    let words = crate::db::sql_splitter::top_level_words(sql);
    let Some(first) = words.first() else {
        return false;
    };
    if mysql && first == "ANALYZE" {
        return true;
    }
    if first == "WITH" {
        // CTE bodies may contain SELECT or even data-modifying statements.
        // The command after the CTE is the last top-level query verb.
        let main_verb = words.iter().skip(1).rev().find(|verb| {
            matches!(
                verb.as_str(),
                "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "REPLACE" | "TABLE"
            )
        });
        return main_verb.is_some_and(|verb| verb == "SELECT" || verb == "TABLE")
            || main_verb.is_none() && words.iter().any(|word| word == "VALUES")
            || words.iter().any(|word| word == "RETURNING");
    }
    matches!(
        first.as_str(),
        "SELECT" | "SHOW" | "DESCRIBE" | "DESC" | "EXPLAIN" | "VALUES" | "TABLE"
    ) || words.iter().any(|word| word == "RETURNING")
}
/// MariaDB reports a default as the SQL expression that produces it. MySQL
/// reports the bare text of a literal, so `ok` has to become `'ok'` before it
/// can be written back or compared with another engine. MariaDB reports `NULL` for a nullable
/// column without a default, which is no default.
fn mysql_default(version: &str, data_type: &str, extra: &str, value: String) -> Option<String> {
    let mariadb = version.to_ascii_lowercase().contains("mariadb");
    if mariadb && value == "NULL" {
        return None;
    }
    let base = data_type
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let now = value.to_ascii_uppercase().starts_with("CURRENT_TIMESTAMP");
    let expression = if mariadb || matches!(base.as_str(), "timestamp" | "datetime") && now {
        value
    } else if extra.to_ascii_uppercase().contains("DEFAULT_GENERATED") {
        format!("({value})")
    } else if matches!(
        base.as_str(),
        "tinyint"
            | "smallint"
            | "mediumint"
            | "int"
            | "bigint"
            | "decimal"
            | "float"
            | "double"
            | "year"
            | "bit"
    ) || matches!(base.as_str(), "binary" | "varbinary") && value.starts_with("0x")
    {
        value
    } else {
        string_literal(&DatabaseKind::Mysql, &value)
    };
    Some(expression)
}

#[async_trait]
impl DatabaseDriver for NetworkDriver {
    fn postgres_pool(&self) -> Option<&PgPool> {
        match self {
            Self::Postgres(pool, _, _) => Some(pool),
            Self::Mysql(..) => None,
        }
    }
    fn mysql_pool(&self) -> Option<&MySqlPool> {
        match self {
            Self::Postgres(..) => None,
            Self::Mysql(pool, ..) => Some(pool),
        }
    }
    fn editor_transaction(&self) -> crate::db::Transaction {
        *self.context().transaction.lock()
    }
    fn editor_has_own_tables(&self) -> bool {
        self.context().own_tables.load(Ordering::SeqCst)
    }
    async fn ping(&self) -> Result<ServerInfo> {
        let started = std::time::Instant::now();
        let result: Result<String> = async {
            Ok(match self {
                Self::Postgres(p, _, _tunnel) => {
                    sqlx::query_scalar("select version()").fetch_one(p).await?
                }
                Self::Mysql(p, _, _tunnel) => {
                    sqlx::query_scalar("select version()").fetch_one(p).await?
                }
            })
        }
        .await;
        self.log_query(
            "select version()",
            started,
            u64::from(result.is_ok()),
            result.as_ref().err().map(ToString::to_string),
        );
        let version = result?;
        Ok(ServerInfo { version })
    }
    async fn list_databases(&self) -> Result<Vec<String>> {
        let started = std::time::Instant::now();
        let sql = match self {
            Self::Postgres(_, _, _) => {
                "select datname from pg_database where datistemplate = false order by 1"
            }
            Self::Mysql(_, _, _) => "show databases",
        };
        let result = async {
            match self {
                Self::Postgres(p, _, _tunnel) => Ok(sqlx::query_scalar(
                    "select datname from pg_database where datistemplate = false order by 1",
                )
                .fetch_all(p)
                .await?),
                Self::Mysql(p, _, _tunnel) => Ok(sqlx::query(sql)
                    .try_map(mysql_catalog_name)
                    .fetch_all(p)
                    .await?),
            }
        }
        .await;
        self.log_query(
            sql,
            started,
            result.as_ref().map_or(0, |rows| rows.len() as u64),
            result.as_ref().err().map(ToString::to_string),
        );
        result
    }
    async fn list_schemas(&self) -> Result<Vec<String>> {
        let started = std::time::Instant::now();
        let sql = "select schema_name from information_schema.schemata where schema_name <> \
                   'information_schema' and left(schema_name, 3) <> 'pg_' order by 1";
        let result = async {
            match self {
                Self::Postgres(pool, _, _tunnel) => Ok(sqlx::query_scalar(
                    "select schema_name from information_schema.schemata where schema_name <> \
                     'information_schema' and left(schema_name, 3) <> 'pg_' order by 1",
                )
                .fetch_all(pool)
                .await?),
                Self::Mysql(_, _, _) => Ok(Vec::new()),
            }
        }
        .await;
        self.log_query(
            sql,
            started,
            result.as_ref().map_or(0, |rows| rows.len() as u64),
            result.as_ref().err().map(ToString::to_string),
        );
        result
    }
    async fn current_schema(&self) -> Result<Option<String>> {
        let started = std::time::Instant::now();
        let result = async {
            match self {
                Self::Postgres(pool, _, _tunnel) => Ok(Some(
                    sqlx::query_scalar("select current_schema()")
                        .fetch_one(pool)
                        .await?,
                )),
                Self::Mysql(_, _, _) => Ok(None),
            }
        }
        .await;
        self.log_query(
            "select current_schema()",
            started,
            u64::from(result.is_ok()),
            result.as_ref().err().map(ToString::to_string),
        );
        result
    }
    async fn list_tables(&self, database: &str) -> Result<Vec<String>> {
        let started = std::time::Instant::now();
        let sql = match self {
            Self::Postgres(_, _, _) => {
                "select table_name from information_schema.tables where table_schema=$1 and \
                 table_type='BASE TABLE' order by 1"
            }
            Self::Mysql(_, _, _) => {
                // Only MariaDB has the second type: a table that keeps the history of its rows.
                "select table_name from information_schema.tables where table_schema=? and \
                 table_type in ('BASE TABLE','SYSTEM VERSIONED') order by 1"
            }
        };
        let result = async {
            match self {
                Self::Postgres(p, _, _tunnel) => {
                    let schema = if database.is_empty() {
                        self.current_schema().await?.unwrap_or_default()
                    } else {
                        database.to_owned()
                    };
                    Ok(sqlx::query_scalar(
                        "select table_name from information_schema.tables where table_schema=$1 \
                         and table_type='BASE TABLE' order by 1",
                    )
                    .bind(schema)
                    .fetch_all(p)
                    .await?)
                }
                Self::Mysql(p, _, _tunnel) => Ok(sqlx::query(sql)
                    .bind(database)
                    .try_map(mysql_catalog_name)
                    .fetch_all(p)
                    .await?),
            }
        }
        .await;
        self.log_query(
            sql,
            started,
            result.as_ref().map_or(0, |rows| rows.len() as u64),
            result.as_ref().err().map(ToString::to_string),
        );
        result
    }
    async fn list_views(&self, database: &str) -> Result<Vec<String>> {
        let started = std::time::Instant::now();
        let sql = match self {
            Self::Postgres(_, _, _) => {
                "select table_name from information_schema.views where table_schema=$1 order by 1"
            }
            Self::Mysql(_, _, _) => {
                "select table_name from information_schema.tables where table_schema=? and \
                 table_type='VIEW' order by 1"
            }
        };
        let result = async {
            match self {
                Self::Postgres(pool, _, _tunnel) => {
                    let schema = if database.is_empty() {
                        self.current_schema().await?.unwrap_or_default()
                    } else {
                        database.to_owned()
                    };
                    Ok(sqlx::query_scalar(
                        "select table_name from information_schema.views where table_schema=$1 \
                         order by 1",
                    )
                    .bind(schema)
                    .fetch_all(pool)
                    .await?)
                }
                Self::Mysql(pool, _, _tunnel) => Ok(sqlx::query(sql)
                    .bind(database)
                    .try_map(mysql_catalog_name)
                    .fetch_all(pool)
                    .await?),
            }
        }
        .await;
        self.log_query(
            sql,
            started,
            result.as_ref().map_or(0, |rows| rows.len() as u64),
            result.as_ref().err().map(ToString::to_string),
        );
        result
    }
    async fn list_materialized_views(&self, database: &str) -> Result<Vec<String>> {
        const SQL: &str =
            "select matviewname::text from pg_catalog.pg_matviews where schemaname=$1 order by 1";
        let Self::Postgres(pool, ..) = self else {
            return Ok(Vec::new());
        };
        let schema = if database.is_empty() {
            self.current_schema().await?.unwrap_or_default()
        } else {
            database.to_owned()
        };
        let started = std::time::Instant::now();
        let result = sqlx::query_scalar(SQL).bind(schema).fetch_all(pool).await;
        self.log_query(
            SQL,
            started,
            result
                .as_ref()
                .map_or(0, |rows: &Vec<String>| rows.len() as u64),
            result.as_ref().err().map(ToString::to_string),
        );
        Ok(result?)
    }
    async fn describe_view(&self, database: &str, view: &str) -> Result<String> {
        let started = std::time::Instant::now();
        let sql = match self {
            Self::Postgres(_, _, _) => POSTGRES_VIEW_SQL.to_owned(),
            Self::Mysql(_, _, _) => format!(
                "SHOW CREATE VIEW `{}`.`{}`",
                database.replace('`', "``"),
                view.replace('`', "``")
            ),
        };
        let result: Result<String> = async {
            match self {
                Self::Postgres(pool, _, _tunnel) => {
                    let schema = if database.is_empty() {
                        self.current_schema().await?.unwrap_or_default()
                    } else {
                        database.to_owned()
                    };
                    let qualified = format!(
                        "\"{}\".\"{}\"",
                        schema.replace('"', "\"\""),
                        view.replace('"', "\"\"")
                    );
                    let mut tx = pool.begin().await?;
                    sqlx::query("SET LOCAL search_path = pg_catalog")
                        .execute(&mut *tx)
                        .await?;
                    let (definition, materialized): (String, bool) =
                        sqlx::query_as(POSTGRES_VIEW_SQL)
                            .bind(qualified.clone())
                            .fetch_one(&mut *tx)
                            .await?;
                    tx.commit().await?;
                    let definition = definition.trim_end().trim_end_matches(';');
                    let create = if materialized {
                        "CREATE MATERIALIZED VIEW"
                    } else {
                        "CREATE OR REPLACE VIEW"
                    };
                    Ok(format!("{create} {qualified} AS\n{definition};"))
                }
                Self::Mysql(pool, _, _tunnel) => {
                    let qualified = format!(
                        "`{}`.`{}`",
                        database.replace('`', "``"),
                        view.replace('`', "``")
                    );
                    let row = sqlx::query(AssertSqlSafe(format!("SHOW CREATE VIEW {qualified}")))
                        .fetch_one(pool)
                        .await?;
                    Ok(row.try_get_unchecked::<String, _>(1)?)
                }
            }
        }
        .await;
        self.log_query(
            &sql,
            started,
            u64::from(result.is_ok()),
            result.as_ref().err().map(ToString::to_string),
        );
        result
    }
    async fn list_indexes(&self, database: &str) -> Result<Vec<String>> {
        let started = std::time::Instant::now();
        let sql = match self {
            Self::Postgres(_, _, _) => {
                "select indexname from pg_indexes where schemaname=$1 order by 1"
            }
            Self::Mysql(_, _, _) => {
                "select distinct concat(table_name, '.', index_name) from \
                 information_schema.statistics where table_schema=? order by 1"
            }
        };
        let result = async {
            match self {
                Self::Postgres(pool, _, _tunnel) => {
                    let schema = if database.is_empty() {
                        self.current_schema().await?.unwrap_or_default()
                    } else {
                        database.to_owned()
                    };
                    Ok(sqlx::query_scalar(
                        "select indexname from pg_indexes where schemaname=$1 order by 1",
                    )
                    .bind(schema)
                    .fetch_all(pool)
                    .await?)
                }
                Self::Mysql(pool, _, _tunnel) => Ok(sqlx::query(sql)
                    .bind(database)
                    .try_map(mysql_catalog_name)
                    .fetch_all(pool)
                    .await?),
            }
        }
        .await;
        self.log_query(
            sql,
            started,
            result.as_ref().map_or(0, |rows| rows.len() as u64),
            result.as_ref().err().map(ToString::to_string),
        );
        result
    }
    async fn list_functions(&self, database: &str) -> Result<Vec<String>> {
        let started = std::time::Instant::now();
        let sql = match self {
            Self::Postgres(_, _, _) => {
                // The arguments tell functions with the same name apart. The specific name ends
                // in the OID.
                "select routine_name || '(' || \
                 pg_catalog.pg_get_function_identity_arguments(substring(specific_name from \
                 '[0-9]+$')::oid) || ')' from information_schema.routines where specific_schema=$1 \
                 and routine_type='FUNCTION' order by 1"
            }
            Self::Mysql(_, _, _) => {
                "select routine_name from information_schema.routines where routine_schema=? and \
                 routine_type='FUNCTION' order by 1"
            }
        };
        let result = async {
            match self {
                Self::Postgres(pool, _, _tunnel) => {
                    let schema = if database.is_empty() {
                        self.current_schema().await?.unwrap_or_default()
                    } else {
                        database.to_owned()
                    };
                    Ok(sqlx::query_scalar(sql).bind(schema).fetch_all(pool).await?)
                }
                Self::Mysql(pool, _, _tunnel) => Ok(sqlx::query(sql)
                    .bind(database)
                    .try_map(mysql_catalog_name)
                    .fetch_all(pool)
                    .await?),
            }
        }
        .await;
        self.log_query(
            sql,
            started,
            result.as_ref().map_or(0, |rows| rows.len() as u64),
            result.as_ref().err().map(ToString::to_string),
        );
        result
    }
    async fn describe_for_dump(
        &self,
        namespace: &str,
        table: &str,
        include_data: bool,
    ) -> Result<(TableSchema, Vec<String>)> {
        if let Self::Postgres(pool, ..) = self {
            return postgres::describe(
                pool,
                namespace,
                table,
                self.query_logger(),
                Some(include_data),
            )
            .await;
        }
        Ok((self.describe_table(namespace, table).await?, Vec::new()))
    }
    async fn describe_table(&self, database: &str, table: &str) -> Result<TableSchema> {
        match self {
            Self::Postgres(pool, ..) => {
                let schema = if database.is_empty() {
                    self.current_schema().await?.unwrap_or_default()
                } else {
                    database.to_owned()
                };
                Ok(
                    postgres::describe(pool, &schema, table, self.query_logger(), None)
                        .await?
                        .0,
                )
            }
            Self::Mysql(p, _, _tunnel) => {
                let qualified = format!(
                    "`{}`.`{}`",
                    database.replace('`', "``"),
                    table.replace('`', "``")
                );
                const COLUMN_SQL: &str =
                    "select column_name,column_type,is_nullable,column_default,column_key,extra,\
                     column_comment,version() from information_schema.columns where \
                     table_schema=? and table_name=? order by ordinal_position";
                let started = std::time::Instant::now();
                let query_rows = sqlx::query(COLUMN_SQL)
                    .bind(database)
                    .bind(table)
                    .fetch_all(p)
                    .await;
                self.log_query(
                    COLUMN_SQL,
                    started,
                    query_rows.as_ref().map_or(0, |rows| rows.len() as u64),
                    query_rows.as_ref().err().map(ToString::to_string),
                );
                let rows = query_rows?;
                // MySQL 8 returns textual COLUMN_TYPE and COLUMN_DEFAULT metadata
                // with a binary collation. Decode UTF-8, still reporting invalid text.
                let columns = rows
                    .iter()
                    .map(|r| {
                        let data_type = r.try_get_unchecked::<String, _>(1)?;
                        let extra = r.try_get_unchecked::<String, _>(5)?;
                        let version = r.try_get_unchecked::<String, _>(7)?;
                        Ok(TableColumn {
                            name: r.try_get_unchecked(0)?,
                            nullable: r.try_get_unchecked::<String, _>(2)? == "YES",
                            default_value: r
                                .try_get_unchecked::<Option<String>, _>(3)?
                                .and_then(|v| mysql_default(&version, &data_type, &extra, v)),
                            data_type,
                            primary_key: r.try_get_unchecked::<String, _>(4)? == "PRI",
                            extra,
                            comment: r
                                .try_get_unchecked::<Option<String>, _>(6)?
                                .filter(|v| !v.is_empty()),
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                let ddl_sql = format!("SHOW CREATE TABLE {qualified}");
                let ddl_started = std::time::Instant::now();
                // SHOW CREATE TABLE returns (name, CREATE statement).
                let ddl_result = sqlx::query(AssertSqlSafe(ddl_sql.as_str()))
                    .fetch_one(p)
                    .await
                    .and_then(|r| r.try_get_unchecked::<String, _>(1));
                self.log_query(
                    &ddl_sql,
                    ddl_started,
                    u64::from(ddl_result.is_ok()),
                    ddl_result.as_ref().err().map(ToString::to_string),
                );
                let ddl = ddl_result.context(tr("无法读取 MySQL 建表语句"))?;
                let (indexes, foreign_keys) =
                    mysql_constraints(p, database, table, self.query_logger()).await?;
                Ok(TableSchema {
                    name: table.into(),
                    columns,
                    indexes,
                    foreign_keys,
                    ddl,
                })
            }
        }
    }
    async fn execute_sql(&self, sql: &str) -> Result<Vec<QueryResultSet>> {
        self.execute_in_session(sql, console::Target::Editor).await
    }

    async fn read_only_query(&self, sql: &str, limit: usize) -> Result<(QueryResultSet, bool)> {
        self.read_in_own_session(sql, limit).await
    }

    async fn write_statement(&self, write: Write, decision: Decision) -> Result<Written> {
        self.write_in_own_session(&write, decision).await
    }

    async fn execute_object_sql(&self, sql: &str) -> Result<Vec<QueryResultSet>> {
        self.execute_in_session(sql, console::Target::Browser).await
    }

    async fn ensure_atomic_import_target(&self, table: &str) -> Result<()> {
        let Self::Mysql(pool, _, _) = self else {
            return Ok(());
        };
        const ENGINE_SQL: &str = "SELECT t.engine, e.transactions FROM information_schema.tables \
                                  t LEFT JOIN information_schema.engines e ON e.engine = t.engine \
                                  WHERE t.table_schema = DATABASE() AND t.table_name = ?";
        let started = std::time::Instant::now();
        let query_result = sqlx::query(ENGINE_SQL)
            .bind(table)
            .fetch_optional(pool)
            .await;
        let result: Result<()> = match query_result {
            Err(error) => Err(error.into()),
            Ok(None) => anyhow::bail!("target table was not found in the active MySQL database"),
            Ok(Some(row)) => {
                let engine: Option<String> = row.try_get_unchecked(0)?;
                let transactions: Option<String> = row.try_get_unchecked(1)?;
                match (engine.as_deref(), transactions.as_deref()) {
                    (Some(_), Some("YES")) => Ok(()),
                    (Some(engine), _) => {
                        anyhow::bail!(tf!(
                            "MySQL 表 {table} 使用 {engine}，无法保证事务回滚",
                            "MySQL table {table} uses {engine}, so a rollback cannot be guaranteed"
                        ))
                    }
                    _ => anyhow::bail!(
                        "MySQL table {table} has no verified transactional storage engine"
                    ),
                }
            }
        };
        self.log_query(
            ENGINE_SQL,
            started,
            u64::from(result.is_ok()),
            result.as_ref().err().map(ToString::to_string),
        );
        result
    }

    async fn execute_transaction(&self, statements: &[String]) -> Result<u64> {
        match self {
            Self::Postgres(pool, active_pid, _tunnel) => {
                let begin_started = std::time::Instant::now();
                let begin_result = pool.begin().await;
                self.log_query(
                    "BEGIN",
                    begin_started,
                    0,
                    begin_result.as_ref().err().map(ToString::to_string),
                );
                let mut transaction = begin_result?;
                let pid_started = std::time::Instant::now();
                let pid_result = sqlx::query_scalar("select pg_backend_pid()")
                    .fetch_one(&mut *transaction)
                    .await;
                self.log_query(
                    "select pg_backend_pid()",
                    pid_started,
                    u64::from(pid_result.is_ok()),
                    pid_result.as_ref().err().map(ToString::to_string),
                );
                let pid: i32 = pid_result?;
                active_pid.store(pid as u64, Ordering::SeqCst);
                let result = async {
                    let mut affected = 0_u64;
                    for (index, statement) in statements.iter().enumerate() {
                        let started = std::time::Instant::now();
                        // The transaction accepts complete reviewed statements. Values and
                        // identifiers are encoded by the dialect-specific generator.
                        let statement_result = sqlx::query(AssertSqlSafe(statement.as_str()))
                            .execute(&mut *transaction)
                            .await
                            .map_err(anyhow::Error::from)
                            .and_then(|result| {
                                crate::db::ensure_staged_row_was_affected(
                                    statement,
                                    result.rows_affected(),
                                )?;
                                Ok(result)
                            });
                        self.log_query(
                            statement,
                            started,
                            statement_result
                                .as_ref()
                                .map_or(0, |result| result.rows_affected()),
                            statement_result.as_ref().err().map(ToString::to_string),
                        );
                        affected += statement_result
                            .map_err(|error| {
                                anyhow::anyhow!(error).context(format!("IMPORT_ROW_INDEX={index}"))
                            })?
                            .rows_affected();
                    }
                    Ok::<_, anyhow::Error>(affected)
                }
                .await;
                active_pid.store(0, Ordering::SeqCst);
                let affected = match result {
                    Ok(affected) => affected,
                    Err(error) => {
                        let rollback_started = std::time::Instant::now();
                        let rollback = transaction.rollback().await;
                        self.log_query(
                            "ROLLBACK",
                            rollback_started,
                            0,
                            rollback.as_ref().err().map(ToString::to_string),
                        );
                        return match rollback {
                            Ok(()) => Err(error),
                            Err(rollback_error) => Err(error.context(format!(
                                "transaction rollback also failed: {rollback_error}"
                            ))),
                        };
                    }
                };
                let commit_started = std::time::Instant::now();
                let commit_result = transaction.commit().await;
                self.log_query(
                    "COMMIT",
                    commit_started,
                    0,
                    commit_result.as_ref().err().map(ToString::to_string),
                );
                commit_result
                    .context("transaction commit failed; database outcome may be uncertain")?;
                Ok(affected)
            }
            Self::Mysql(pool, active_id, _tunnel) => {
                let begin_started = std::time::Instant::now();
                let begin_result = pool.begin().await;
                self.log_query(
                    "BEGIN",
                    begin_started,
                    0,
                    begin_result.as_ref().err().map(ToString::to_string),
                );
                let mut transaction = begin_result?;
                let id_started = std::time::Instant::now();
                let id_result = sqlx::query_scalar("select connection_id()")
                    .fetch_one(&mut *transaction)
                    .await;
                self.log_query(
                    "select connection_id()",
                    id_started,
                    u64::from(id_result.is_ok()),
                    id_result.as_ref().err().map(ToString::to_string),
                );
                let id: u64 = id_result?;
                active_id.store(id, Ordering::SeqCst);
                let result = async {
                    let mut affected = 0_u64;
                    for (index, statement) in statements.iter().enumerate() {
                        let started = std::time::Instant::now();
                        // The transaction accepts complete reviewed statements. Values and
                        // identifiers are encoded by the dialect-specific generator.
                        let statement_result = sqlx::query(AssertSqlSafe(statement.as_str()))
                            .execute(&mut *transaction)
                            .await
                            .map_err(anyhow::Error::from)
                            .and_then(|result| {
                                crate::db::ensure_staged_row_was_affected(
                                    statement,
                                    result.rows_affected(),
                                )?;
                                Ok(result)
                            });
                        self.log_query(
                            statement,
                            started,
                            statement_result
                                .as_ref()
                                .map_or(0, |result| result.rows_affected()),
                            statement_result.as_ref().err().map(ToString::to_string),
                        );
                        affected += statement_result
                            .map_err(|error| {
                                anyhow::anyhow!(error).context(format!("IMPORT_ROW_INDEX={index}"))
                            })?
                            .rows_affected();
                    }
                    Ok::<_, anyhow::Error>(affected)
                }
                .await;
                active_id.store(0, Ordering::SeqCst);
                let affected = match result {
                    Ok(affected) => affected,
                    Err(error) => {
                        let rollback_started = std::time::Instant::now();
                        let rollback = transaction.rollback().await;
                        self.log_query(
                            "ROLLBACK",
                            rollback_started,
                            0,
                            rollback.as_ref().err().map(ToString::to_string),
                        );
                        return match rollback {
                            Ok(()) => Err(error),
                            Err(rollback_error) => Err(error.context(format!(
                                "transaction rollback also failed: {rollback_error}"
                            ))),
                        };
                    }
                };
                let commit_started = std::time::Instant::now();
                let commit_result = transaction.commit().await;
                self.log_query(
                    "COMMIT",
                    commit_started,
                    0,
                    commit_result.as_ref().err().map(ToString::to_string),
                );
                commit_result
                    .context("transaction commit failed; database outcome may be uncertain")?;
                Ok(affected)
            }
        }
    }
    async fn query_page(&self, r: PageQueryRequest) -> Result<QueryResultSet> {
        let kind = &self.context().dialect;
        let mut page = self
            .execute_object_sql(&crate::db::page_query_sql(kind, &r))
            .await?
            .into_iter()
            .next()
            .context(tr("未返回分页结果"))?;
        // The MySQL wire flag BINARY also applies to character columns using
        // a _bin collation. The driver cannot disambiguate them from BLOBs
        // in arbitrary expressions. For a table page we know the exact source.
        if let Self::Mysql(pool, ..) = self
            && page
                .rows
                .iter()
                .flatten()
                .any(|v| matches!(v, DbValue::Bytes(_)))
        {
            const TEXT_FIELDS: &str = "SELECT column_name FROM information_schema.columns WHERE \
                                       table_schema=DATABASE() AND table_name=? AND \
                                       character_set_name IS NOT NULL";
            let started = std::time::Instant::now();
            let fields = sqlx::query(TEXT_FIELDS)
                .bind(&r.table)
                .fetch_all(pool)
                .await;
            self.log_query(
                TEXT_FIELDS,
                started,
                fields.as_ref().map_or(0, |rows| rows.len() as u64),
                fields.as_ref().err().map(ToString::to_string),
            );
            let names = fields?
                .iter()
                .map(|row| row.try_get_unchecked::<String, _>(0))
                .collect::<sqlx::Result<std::collections::BTreeSet<_>>>()?;
            let text_columns = page
                .columns
                .iter()
                .enumerate()
                .filter_map(|(index, col)| names.contains(&col.name).then_some(index))
                .collect::<Vec<_>>();
            for row in Arc::make_mut(&mut page.rows) {
                for &index in &text_columns {
                    if let Some(DbValue::Bytes(bytes)) = row.get_mut(index) {
                        row[index] = match String::from_utf8(std::mem::take(bytes)) {
                            Ok(text) => DbValue::Text(text),
                            Err(error) => DbValue::Bytes(error.into_bytes()),
                        };
                    }
                }
            }
        }
        Ok(page)
    }
    async fn count_rows(&self, table: &str, where_clause: Option<&str>) -> Result<u64> {
        let kind = &self.context().dialect;
        let sql = crate::db::count_query_sql(kind, table, where_clause);
        let result = self.execute_object_sql(&sql).await?;
        match result
            .first()
            .and_then(|set| set.rows.first())
            .and_then(|row| row.first())
        {
            Some(DbValue::Int(count)) => Ok((*count).max(0) as u64),
            Some(DbValue::Float(count)) => Ok((*count).max(0.0) as u64),
            value => anyhow::bail!("unexpected COUNT(*) result: {value:?}"),
        }
    }
    async fn estimate_rows(&self, table: &str) -> Result<Option<u64>> {
        match self {
            Self::Postgres(pool, _, _tunnel) => {
                const SQL: &str = "select case when c.reltuples < 0 then null else \
                                   c.reltuples::bigint end from pg_class c join pg_namespace n on \
                                   n.oid = c.relnamespace where c.relname = $1 and n.nspname = \
                                   current_schema() and c.relkind in ('r', 'p')";
                let started = std::time::Instant::now();
                let result = sqlx::query_scalar::<_, i64>(SQL)
                    .bind(table)
                    .fetch_optional(pool)
                    .await;
                self.log_query(
                    SQL,
                    started,
                    u64::from(result.is_ok()),
                    result.as_ref().err().map(ToString::to_string),
                );
                let count = result?;
                Ok(count.map(|count| count.max(0) as u64))
            }
            Self::Mysql(pool, _, _tunnel) => {
                const SQL: &str = "select table_rows from information_schema.tables where \
                                   table_schema = database() and table_name = ?";
                let started = std::time::Instant::now();
                let result = sqlx::query_scalar::<_, u64>(SQL)
                    .bind(table)
                    .fetch_optional(pool)
                    .await;
                self.log_query(
                    SQL,
                    started,
                    u64::from(result.is_ok()),
                    result.as_ref().err().map(ToString::to_string),
                );
                let count = result?;
                Ok(count)
            }
        }
    }
    async fn cancel_running_query(&self) -> Result<()> {
        match self {
            Self::Postgres(pool, pid, context) => {
                let id = pid.load(Ordering::SeqCst) as i32;
                if id != 0 {
                    let started = std::time::Instant::now();
                    let mut connection = tokio::time::timeout(
                        std::time::Duration::from_millis(1000),
                        pool.acquire(),
                    )
                    .await
                    .context(tr("获取PostgreSQL取消连接超时"))??;
                    let result = match tokio::time::timeout(
                        std::time::Duration::from_millis(800),
                        sqlx::query_scalar("select pg_cancel_backend($1)")
                            .bind(id)
                            .fetch_one(&mut *connection),
                    )
                    .await
                    {
                        Ok(result) => result.context("send PostgreSQL query cancellation"),
                        Err(_) => Err(anyhow::anyhow!(
                            "PostgreSQL cancellation request timed out after 800 ms"
                        )),
                    };
                    self.log_query(
                        "select pg_cancel_backend($1)",
                        started,
                        u64::from(result.as_ref().is_ok_and(|cancelled| *cancelled)),
                        result.as_ref().err().map(ToString::to_string),
                    );
                    let cancelled: bool = result?;
                    if !cancelled {
                        anyhow::bail!("PostgreSQL did not cancel backend {id}");
                    }
                    if !context
                        .console
                        .try_lock()
                        .is_ok_and(|session| !session.pending)
                    {
                        context
                            .transaction
                            .lock()
                            .observe(&DatabaseKind::Postgres, "", false);
                    }
                    let _ = pid.compare_exchange(id as u64, 0, Ordering::SeqCst, Ordering::SeqCst);
                }
            }
            Self::Mysql(pool, active_id, _tunnel) => {
                let id = active_id.load(Ordering::SeqCst);
                if id != 0 {
                    let sql = format!("KILL QUERY {id}");
                    let started = std::time::Instant::now();
                    let mut connection = tokio::time::timeout(
                        std::time::Duration::from_millis(1000),
                        pool.acquire(),
                    )
                    .await
                    .context(tr("获取MySQL取消连接超时"))??;
                    let result = match tokio::time::timeout(
                        std::time::Duration::from_millis(800),
                        sqlx::query(AssertSqlSafe(sql.as_str())).execute(&mut *connection),
                    )
                    .await
                    {
                        Ok(result) => result.context("send MySQL query cancellation"),
                        Err(_) => Err(anyhow::anyhow!(
                            "MySQL cancellation request timed out after 800 ms"
                        )),
                    };
                    self.log_query(
                        &sql,
                        started,
                        result.as_ref().map_or(0, |result| result.rows_affected()),
                        result.as_ref().err().map(ToString::to_string),
                    );
                    result?;
                    let _ = active_id.compare_exchange(id, 0, Ordering::SeqCst, Ordering::SeqCst);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use anyhow::Result;
    use tokio::{net::TcpListener, runtime::Handle, time::timeout};

    use super::{NetworkDriver, mysql_default};
    use crate::{
        config::connection::{ConnectionConfig, DatabaseKind},
        db::{
            DatabaseDriver, PageQueryRequest,
            explain::{outline::Plan, render_plan},
            value::DbValue,
        },
        runtime::AppRuntime,
        studio::checks::temporary,
    };

    async fn live_database_smoke(uri: &str, expected_kind: DatabaseKind) -> anyhow::Result<()> {
        let parsed_uri = url::Url::parse(uri)?;
        let password = parsed_uri.password().map(|password| {
            percent_encoding::percent_decode_str(password)
                .decode_utf8_lossy()
                .into_owned()
        });
        let config = ConnectionConfig::from_uri("network integration test", uri)?;
        anyhow::ensure!(
            config.kind == expected_kind,
            "URI has the wrong database kind"
        );
        let driver = NetworkDriver::connect(&config, password.as_deref(), None).await?;
        let server = driver.ping().await?;
        anyhow::ensure!(!server.version.is_empty(), "server version is empty");

        let decimal = "12345678901234567890.01230000";
        let number = driver
            .execute_sql(&format!(
                "SELECT CAST('{decimal}' AS DECIMAL(30,8)) AS total"
            ))
            .await?;
        anyhow::ensure!(
            number[0].rows[0][0] == DbValue::Text(decimal.into()),
            "DECIMAL changed: {:?}",
            number[0].rows
        );
        driver
            .execute_sql(
                "CREATE TEMPORARY TABLE tabula_session_check (n INTEGER); INSERT INTO \
                 tabula_session_check VALUES (7); BEGIN;",
            )
            .await?;
        assert!(driver.editor_transaction().is_open());
        assert!(driver.ensure_can_reopen().is_err());
        driver
            .execute_sql("UPDATE tabula_session_check SET n=8")
            .await?;
        driver.ping().await?;
        driver.execute_sql("ROLLBACK").await?;
        assert!(!driver.editor_transaction().is_open());
        driver.ensure_can_reopen()?;
        let check = driver
            .execute_sql("SELECT n FROM tabula_session_check")
            .await?;
        anyhow::ensure!(
            check[0].rows[0][0] == DbValue::Int(7),
            "session transaction lost"
        );
        for analyze in [false, true] {
            let result = driver
                .explain_query(
                    &expected_kind,
                    "SELECT n FROM tabula_session_check WHERE n = 7",
                    analyze,
                )
                .await?;
            let text = render_plan(&expected_kind, &result)
                .ok_or_else(|| anyhow::anyhow!("missing execution plan"))?;
            let plan = Plan::parse(text);
            assert!(plan.text.contains("tabula_session_check"), "{}", plan.text);
            if analyze {
                assert!(
                    plan.nodes.iter().any(|node| node.duration.is_some()),
                    "missing duration: {}",
                    plan.text
                );
                assert!(
                    plan.nodes.iter().any(|node| node.actual == Some(1.)),
                    "missing actual rows: {}",
                    plan.text
                );
            }
        }
        if expected_kind == DatabaseKind::Postgres {
            let result = driver
                .execute_sql(
                    "SELECT 'b10439b3-06f0-433b-aaeb-a62e0eb00019'::uuid,ARRAY[1,2]::int[],\
                     decode('00ff','hex'),NULL::int,1.25::real",
                )
                .await?;
            anyhow::ensure!(
                result[0].rows[0]
                    == [
                        DbValue::Text("b10439b3-06f0-433b-aaeb-a62e0eb00019".into()),
                        DbValue::Text("{1,2}".into()),
                        DbValue::Bytes(vec![0, 255]),
                        DbValue::Null,
                        DbValue::Float(1.25)
                    ],
                "PostgreSQL type mismatch: {:?}",
                result[0].rows
            );
            driver.execute_sql("BEGIN").await?;
            anyhow::ensure!(driver.execute_sql("SELECT 1/0").await.is_err());
            assert_eq!(
                driver.editor_transaction(),
                crate::db::Transaction::NeedsRollback
            );
            driver.execute_sql("ROLLBACK").await?;
            driver.ensure_can_reopen()?;
        }

        let slow_query = match expected_kind {
            DatabaseKind::Postgres => "SELECT pg_sleep(6)",
            _ => "SELECT SLEEP(6)",
        };
        if expected_kind == DatabaseKind::Postgres {
            driver.execute_sql("BEGIN").await?;
        }
        tokio::select! {
            result=driver.execute_sql(slow_query)=>anyhow::bail!("query finished before cancellation: {result:?}"),
            _=tokio::time::sleep(Duration::from_millis(250))=>driver.cancel_running_query().await?,
        }
        if expected_kind == DatabaseKind::Postgres {
            assert_eq!(
                driver.editor_transaction(),
                crate::db::Transaction::NeedsRollback
            );
            driver.execute_sql("ROLLBACK").await?;
            driver.ensure_can_reopen()?;
        }
        let query = tokio::time::timeout(
            Duration::from_secs(2),
            driver.execute_sql("SELECT n FROM tabula_session_check"),
        )
        .await??;
        anyhow::ensure!(
            query[0].rows[0][0] == DbValue::Int(7),
            "session unavailable after cancellation"
        );
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let table = format!("tabula_it_{}_{}", std::process::id(), suffix);
        let small_integer_type = if expected_kind.is_mysql_family() {
            "TINYINT"
        } else {
            "SMALLINT"
        };
        driver
            .execute_sql(&format!(
                "CREATE TABLE {table} (id INTEGER PRIMARY KEY, payload VARCHAR(80) NOT NULL, \
                 active BOOLEAN NOT NULL, small_value {small_integer_type} NOT NULL); INSERT INTO \
                 {table} (id, payload, active, small_value) VALUES (1, 'alpha', TRUE, 7), (2, \
                 'beta', FALSE, 1);"
            ))
            .await?;

        let namespace = config.catalog_namespace();
        let metadata = driver.describe_table(namespace, &table).await?;
        assert_eq!(metadata.columns[0].name, "id");
        assert!(metadata.columns[0].primary_key);
        assert!(!metadata.columns[1].nullable);
        assert!(
            metadata.ddl.to_ascii_uppercase().contains("CREATE TABLE"),
            "{}",
            metadata.ddl
        );
        assert!(
            metadata
                .indexes
                .iter()
                .any(|idx| idx.unique && idx.columns == ["id"])
        );
        // A same-named temporary table must remain private to the SQL editor.
        driver
            .execute_sql(&format!(
                "CREATE TEMPORARY TABLE {table} (shadow INTEGER); INSERT INTO {table} VALUES (42)"
            ))
            .await?;
        driver.ensure_atomic_import_target(&table).await?;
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
            "filtered page returned the wrong row count"
        );
        anyhow::ensure!(page.rows[0][0] == DbValue::Int(2));
        anyhow::ensure!(page.rows[0][1] == DbValue::Text("beta".into()));
        anyhow::ensure!(page.rows[0][2] == DbValue::Bool(false));
        anyhow::ensure!(page.rows[0][3] == DbValue::Int(1));
        anyhow::ensure!(driver.count_rows(&table, Some("payload = 'beta'")).await? == 1);

        let shadow = driver
            .execute_sql(&format!("SELECT shadow FROM {table}"))
            .await?;
        assert_eq!(shadow[0].rows[0][0], DbValue::Int(42));
        driver
            .execute_object_sql(&format!("DROP TABLE {table}"))
            .await?;
        driver.execute_sql(&format!("DROP TABLE {table}")).await?;
        Ok(())
    }

    #[test]
    fn test_should_report_mysql_defaults_as_sql_expressions() {
        let read = |version: &str, ty: &str, extra: &str, value: &str| {
            mysql_default(version, ty, extra, value.to_owned()).unwrap_or_default()
        };
        assert_eq!(read("8.4.0", "varchar(90)", "", "o'k\\"), "'o''k\\\\'");
        assert_eq!(
            read("8.4.0", "varchar(90)", "", "CURRENT_TIMESTAMP"),
            "'CURRENT_TIMESTAMP'"
        );
        assert_eq!(read("8.4.0", "decimal(9,2)", "", "1.50"), "1.50");
        assert_eq!(read("8.4.0", "bit(2)", "", "b'10'"), "b'10'");
        assert_eq!(read("8.4.0", "enum('a')", "", "a"), "'a'");
        assert_eq!(
            read(
                "8.4.0",
                "timestamp(3)",
                "DEFAULT_GENERATED",
                "CURRENT_TIMESTAMP(3)"
            ),
            "CURRENT_TIMESTAMP(3)"
        );
        assert_eq!(
            read("8.4.0", "char(36)", "DEFAULT_GENERATED", "uuid()"),
            "(uuid())"
        );
        assert_eq!(read("11.4.2-MariaDB", "varchar(90)", "", "'ok'"), "'ok'");
        assert_eq!(read("11.4.2-MariaDB", "text", "", "'NULL'"), "'NULL'");
        assert_eq!(
            mysql_default("11.4.2-MariaDB", "text", "", "NULL".into()),
            None
        );
        assert_eq!(read("8.4.0", "text", "", "NULL"), "'NULL'");
    }

    #[test]
    #[ignore = "scripts/docker-tests.py postgres mysql mariadb"]
    fn test_should_release_live_sql_sessions_on_a_non_tokio_ui_thread() -> Result<()> {
        let runtime = AppRuntime::new()?;
        let db = runtime.block_on(temporary())?;
        runtime.block_on(async {
            db.driver.execute_sql("SELECT 1").await?;
            db.driver.execute_object_sql("SELECT 2").await?;
            Ok::<_, anyhow::Error>(())
        })?;
        let pg = db.driver.postgres_pool().cloned();
        let mysql = db.driver.mysql_pool().cloned();
        assert!(pg.is_some() || mysql.is_some());
        assert!(Handle::try_current().is_err());
        drop(db);
        runtime.block_on(async move {
            timeout(Duration::from_secs(5), async {
                if let Some(pool) = pg {
                    pool.close().await;
                }
                if let Some(pool) = mysql {
                    pool.close().await;
                }
            })
            .await
        })?;
        Ok(())
    }

    #[tokio::test]
    async fn connection_test_deadline_returns_for_a_silent_database_peer() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind a local test peer");
        let port = listener.local_addr().unwrap().port();
        let peer = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.expect("accept database attempt");
            tokio::time::sleep(Duration::from_secs(7)).await;
        });
        let config = ConnectionConfig::from_uri(
            "silent MySQL",
            &format!("mysql://tester@127.0.0.1:{port}/test"),
        )
        .expect("valid MySQL URI");

        let started = Instant::now();
        let result = NetworkDriver::connect(&config, None, None).await;

        assert!(result.is_err());
        assert!(started.elapsed() >= Duration::from_secs(4));
        assert!(started.elapsed() < Duration::from_secs(7));
        peer.abort();
    }

    #[tokio::test]
    #[ignore = "requires TABULA_TEST_POSTGRES_URI pointing to a disposable PostgreSQL database"]
    async fn postgres_driver_live_connection_query_and_paging_smoke() {
        let uri = std::env::var("TABULA_TEST_POSTGRES_URI")
            .expect("set TABULA_TEST_POSTGRES_URI for this ignored integration test");
        live_database_smoke(&uri, DatabaseKind::Postgres)
            .await
            .expect("PostgreSQL driver smoke test");
    }

    #[tokio::test]
    #[ignore = "requires TABULA_TEST_POSTGRES_URI pointing to a disposable PostgreSQL database"]
    async fn test_should_list_postgres_functions_with_their_arguments() -> anyhow::Result<()> {
        let uri = std::env::var("TABULA_TEST_POSTGRES_URI")?;
        let config = ConnectionConfig::from_uri("function catalog test", &uri)?;
        let driver = NetworkDriver::connect(&config, None, None).await?;
        for sql in [
            "DROP SCHEMA IF EXISTS tabula_functions CASCADE",
            "CREATE SCHEMA tabula_functions",
            "CREATE FUNCTION tabula_functions.f1() RETURNS int LANGUAGE sql AS 'SELECT 1'",
            "CREATE FUNCTION tabula_functions.f1(x int) RETURNS int LANGUAGE sql AS 'SELECT x'",
            "CREATE FUNCTION tabula_functions.f1(x text) RETURNS text LANGUAGE sql AS 'SELECT x'",
        ] {
            driver.execute_sql(sql).await?;
        }
        let functions = driver.list_functions("tabula_functions").await;
        driver
            .execute_sql("DROP SCHEMA tabula_functions CASCADE")
            .await?;
        assert_eq!(functions?, ["f1()", "f1(x integer)", "f1(x text)"]);
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires TABULA_TEST_POSTGRES_URI pointing to a disposable PostgreSQL database"]
    async fn test_should_keep_postgres_materialized_views_apart() -> anyhow::Result<()> {
        let uri = std::env::var("TABULA_TEST_POSTGRES_URI")?;
        let config = ConnectionConfig::from_uri("materialized view test", &uri)?;
        let driver = NetworkDriver::connect(&config, None, None).await?;
        let schema = "tabula_materialized";
        for sql in [
            "DROP SCHEMA IF EXISTS tabula_materialized CASCADE",
            "CREATE SCHEMA tabula_materialized",
            "CREATE VIEW tabula_materialized.plain AS SELECT 1 AS id",
            "CREATE MATERIALIZED VIEW tabula_materialized.stored AS SELECT 2 AS id",
        ] {
            driver.execute_sql(sql).await?;
        }
        let views = driver.list_views(schema).await;
        let materialized = driver.list_materialized_views(schema).await;
        let columns = driver.describe_table(schema, "stored").await;
        let plain = driver.describe_view(schema, "plain").await;
        let stored = driver.describe_view(schema, "stored").await;
        driver
            .execute_sql("DROP SCHEMA tabula_materialized CASCADE")
            .await?;
        assert_eq!(views?, ["plain"]);
        assert_eq!(materialized?, ["stored"]);
        assert_eq!(columns?.columns.len(), 1);
        assert!(plain?.starts_with("CREATE OR REPLACE VIEW \"tabula_materialized\".\"plain\""));
        assert!(stored?.starts_with("CREATE MATERIALIZED VIEW \"tabula_materialized\".\"stored\""));
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires TABULA_TEST_MYSQL_URI pointing to a disposable MySQL database"]
    async fn mysql_driver_live_connection_query_and_paging_smoke() {
        let uri = std::env::var("TABULA_TEST_MYSQL_URI")
            .expect("set TABULA_TEST_MYSQL_URI for this ignored integration test");
        live_database_smoke(&uri, DatabaseKind::Mysql)
            .await
            .expect("MySQL driver smoke test");
    }

    #[tokio::test]
    #[ignore = "requires TABULA_TEST_MARIADB_URI pointing to a disposable MariaDB database"]
    async fn mariadb_driver_live_connection_query_and_paging_smoke() {
        let uri = std::env::var("TABULA_TEST_MARIADB_URI")
            .expect("set TABULA_TEST_MARIADB_URI for this ignored integration test");
        live_database_smoke(&uri, DatabaseKind::MariaDb)
            .await
            .expect("MariaDB driver smoke test");
    }

    #[tokio::test]
    #[ignore = "requires TABULA_TEST_MARIADB_URI pointing to a disposable MariaDB database"]
    async fn mariadb_driver_live_lists_tables_that_keep_history() -> Result<()> {
        let config =
            ConnectionConfig::from_uri("live", &std::env::var("TABULA_TEST_MARIADB_URI")?)?;
        let driver = NetworkDriver::connect(&config, None, None).await?;
        let database = config.database.clone().unwrap_or_default();
        let table = format!("tabula_history_{}", std::process::id());
        driver
            .execute_sql(&format!(
                "CREATE TABLE {table} (id INT PRIMARY KEY, note TEXT, kind VARCHAR(9) DEFAULT \
                 'a') WITH SYSTEM VERSIONING"
            ))
            .await?;
        let tables = driver.list_tables(&database).await;
        let schema = driver.describe_table(&database, &table).await;
        driver.execute_sql(&format!("DROP TABLE {table}")).await?;
        assert!(tables?.contains(&table));
        let defaults = schema?
            .columns
            .into_iter()
            .map(|column| column.default_value)
            .collect::<Vec<_>>();
        assert_eq!(defaults, [None, None, Some("'a'".to_owned())]);
        Ok(())
    }
}
