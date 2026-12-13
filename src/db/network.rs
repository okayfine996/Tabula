use super::{
    Column, DatabaseDriver, PageQueryRequest, QueryResultSet, ServerInfo,
    schema::{ForeignKeySchema, IndexSchema, TableColumn, TableSchema},
    value::DbValue,
};
use crate::config::connection::{ConnectionConfig, DatabaseKind};
use crate::state::RawQueryLogger;
use anyhow::{Context, Result};
use async_trait::async_trait;
use sqlx::{
    Column as SqlxColumn, Executor, MySqlPool, PgPool, Row, TypeInfo, mysql::MySqlPoolOptions,
    postgres::PgPoolOptions,
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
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

async fn postgres_constraints(
    pool: &PgPool,
    schema: &str,
    table: &str,
    logger: Option<&RawQueryLogger>,
) -> Result<(Vec<IndexSchema>, Vec<ForeignKeySchema>, Vec<String>)> {
    const INDEX_SQL: &str = "select i.relname as index_name,ix.indisunique as is_unique,ix.indisprimary as is_primary,am.amname as index_type,pg_get_indexdef(ix.indexrelid) as index_ddl,coalesce(a.attname,pg_get_indexdef(ix.indexrelid,k.ord::int,true)) as column_name from pg_class t join pg_namespace n on n.oid=t.relnamespace join pg_index ix on ix.indrelid=t.oid join pg_class i on i.oid=ix.indexrelid join pg_am am on am.oid=i.relam join lateral unnest(ix.indkey) with ordinality k(attnum,ord) on true left join pg_attribute a on a.attrelid=t.oid and a.attnum=k.attnum where n.nspname=$1 and t.relname=$2 order by i.relname,k.ord";
    let started = std::time::Instant::now();
    let index_result = sqlx::query(INDEX_SQL)
        .bind(schema)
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
    let mut groups: BTreeMap<String, (bool, String, bool, String, Vec<String>)> = BTreeMap::new();
    for r in rows {
        let name: String = r.try_get("index_name")?;
        let unique: bool = r.try_get("is_unique")?;
        let primary: bool = r.try_get("is_primary")?;
        let index_type: String = r.try_get("index_type")?;
        let index_ddl: String = r.try_get("index_ddl")?;
        let col: String = r.try_get("column_name")?;
        groups
            .entry(name)
            .or_insert((unique, index_type, primary, index_ddl, Vec::new()))
            .4
            .push(col);
    }
    let index_ddls = groups
        .values()
        .filter(|(_, _, primary, _, _)| !primary)
        .map(|(_, _, _, ddl, _)| ddl.clone())
        .collect::<Vec<_>>();
    let indexes = groups
        .into_iter()
        .map(|(name, (unique, index_type, _, _, columns))| IndexSchema {
            name,
            columns,
            unique,
            index_type,
        })
        .collect();
    const FOREIGN_KEY_SQL: &str = "select tc.constraint_name,kcu.column_name,ccu.table_schema as referenced_schema,ccu.table_name as referenced_table,ccu.column_name as referenced_column,rc.update_rule,rc.delete_rule from information_schema.table_constraints tc join information_schema.key_column_usage kcu on tc.constraint_name=kcu.constraint_name and tc.constraint_schema=kcu.constraint_schema join information_schema.constraint_column_usage ccu on ccu.constraint_name=tc.constraint_name and ccu.constraint_schema=tc.constraint_schema join information_schema.referential_constraints rc on rc.constraint_name=tc.constraint_name and rc.constraint_schema=tc.constraint_schema where tc.constraint_type='FOREIGN KEY' and tc.table_schema=$1 and tc.table_name=$2 order by tc.constraint_name,kcu.ordinal_position";
    let started = std::time::Instant::now();
    let foreign_result = sqlx::query(FOREIGN_KEY_SQL)
        .bind(schema)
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
                name: r.try_get("constraint_name")?,
                column: r.try_get("column_name")?,
                referenced_table: r.try_get("referenced_table")?,
                referenced_schema: r.try_get("referenced_schema")?,
                referenced_column: r.try_get("referenced_column")?,
                on_update: r.try_get("update_rule")?,
                on_delete: r.try_get("delete_rule")?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((indexes, foreign_keys, index_ddls))
}
async fn mysql_constraints(
    pool: &MySqlPool,
    database: &str,
    table: &str,
    logger: Option<&RawQueryLogger>,
) -> Result<(Vec<IndexSchema>, Vec<ForeignKeySchema>)> {
    const INDEX_SQL: &str = "select index_name,non_unique,column_name,index_type from information_schema.statistics where table_schema=? and table_name=? order by index_name,seq_in_index";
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
    let mut groups: BTreeMap<String, (bool, String, Vec<String>)> = BTreeMap::new();
    for r in rows {
        let name: String = r.try_get("index_name")?;
        let unique: i64 = r.try_get("non_unique")?;
        let col: String = r.try_get("column_name")?;
        let kind: String = r.try_get("index_type")?;
        groups
            .entry(name)
            .or_insert((unique == 0, kind, Vec::new()))
            .2
            .push(col);
    }
    let indexes = groups
        .into_iter()
        .map(|(name, (unique, index_type, columns))| IndexSchema {
            name,
            columns,
            unique,
            index_type,
        })
        .collect();
    const FOREIGN_KEY_SQL: &str = "select k.constraint_name,k.column_name,k.referenced_table_schema,k.referenced_table_name,k.referenced_column_name,r.update_rule,r.delete_rule from information_schema.key_column_usage k join information_schema.referential_constraints r on r.constraint_schema=k.constraint_schema and r.constraint_name=k.constraint_name where k.table_schema=? and k.table_name=? and k.referenced_table_name is not null order by k.constraint_name,k.ordinal_position";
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
                name: r.try_get("constraint_name")?,
                column: r.try_get("column_name")?,
                referenced_table: r.try_get("referenced_table_name")?,
                referenced_schema: r.try_get("referenced_table_schema")?,
                referenced_column: r.try_get("referenced_column_name")?,
                on_update: r.try_get("update_rule")?,
                on_delete: r.try_get("delete_rule")?,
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
    _tunnel: Option<Arc<super::ssh_tunnel::SshTunnel>>,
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

    fn query_logger(&self) -> Option<&RawQueryLogger> {
        match self {
            Self::Postgres(_, _, context) | Self::Mysql(_, _, context) => context.logger.as_ref(),
        }
    }

    fn log_query(&self, sql: &str, started: std::time::Instant, rows: u64, error: Option<String>) {
        record_raw_query(self.query_logger(), sql, started, rows, error);
    }

    pub async fn connect(config: &ConnectionConfig, password: Option<&str>) -> Result<Self> {
        let connect_timeout = std::time::Duration::from_secs(5);
        let connect_deadline = tokio::time::Instant::now() + connect_timeout;
        let remote_host = config.host.as_deref().context("missing database host")?;
        let remote_port = config.port.unwrap_or(match config.kind {
            DatabaseKind::Postgres => 5432,
            _ => 3306,
        });
        let ssh_tunnel = if let Some(ssh) = &config.ssh_tunnel {
            let tunnel = tokio::time::timeout_at(
                connect_deadline,
                super::ssh_tunnel::SshTunnel::open(ssh, &config.id, remote_host, remote_port),
            )
            .await
            .context("SSH tunnel connection timed out after 5 seconds")??;
            Some(Arc::new(tunnel))
        } else {
            None
        };
        let host = ssh_tunnel
            .as_ref()
            .map(|tunnel| tunnel.local_addr().ip().to_string())
            .as_deref()
            .map(str::to_owned)
            .unwrap_or_else(|| remote_host.to_owned());
        let port = ssh_tunnel
            .as_ref()
            .map(|tunnel| tunnel.local_addr().port())
            .unwrap_or(remote_port);
        let host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_owned()
        };
        let user = config.username.as_deref().unwrap_or("");
        let db = config.database.as_deref().unwrap_or("");
        let base_url = match config.kind {
            DatabaseKind::Postgres => format!(
                "postgres://{}:{}@{}:{}/{}",
                urlencoding::encode(user),
                urlencoding::encode(password.unwrap_or("")),
                host,
                port,
                db
            ),
            DatabaseKind::Mysql => format!(
                "mysql://{}:{}@{}:{}/{}",
                urlencoding::encode(user),
                urlencoding::encode(password.unwrap_or("")),
                host,
                port,
                db
            ),
            _ => anyhow::bail!("network driver requires PostgreSQL or MySQL"),
        };
        let mut parsed_url = url::Url::parse(&base_url).context("invalid connection URL")?;
        {
            let mut query = parsed_url.query_pairs_mut();
            match config.kind {
                DatabaseKind::Postgres => {
                    let mode = if matches!(
                        config.ssl_mode.to_ascii_lowercase().as_str(),
                        "no-verify" | "insecure"
                    ) {
                        "require"
                    } else {
                        config.ssl_mode.as_str()
                    };
                    query.append_pair("sslmode", mode);
                    if let Some(schema) =
                        config.schema.as_deref().filter(|schema| !schema.is_empty())
                    {
                        let escaped = schema.replace('"', "\"\"");
                        query.append_pair("options", &format!("-c search_path=\"{escaped}\""));
                    }
                    if let Some(ca) = &config.ssl_ca {
                        query.append_pair("sslrootcert", ca);
                    }
                    if let Some(cert) = &config.ssl_cert {
                        query.append_pair("sslcert", cert);
                    }
                    if let Some(key) = &config.ssl_key {
                        query.append_pair("sslkey", key);
                    }
                }
                DatabaseKind::Mysql => {
                    let mode = match config.ssl_mode.to_ascii_lowercase().as_str() {
                        "disable" | "disabled" => "disabled",
                        "prefer" | "preferred" | "allow" => "preferred",
                        "require" | "required" | "no-verify" | "insecure" => "required",
                        "verify-ca" | "verify_ca" => "verify_ca",
                        "verify-full" | "verify_identity" | "verify-identity" => "verify_identity",
                        unsupported => anyhow::bail!("unsupported MySQL TLS mode {unsupported:?}"),
                    };
                    query.append_pair("ssl-mode", mode);
                    if let Some(ca) = &config.ssl_ca {
                        query.append_pair("ssl-ca", ca);
                    }
                    if let Some(cert) = &config.ssl_cert {
                        query.append_pair("ssl-cert", cert);
                    }
                    if let Some(key) = &config.ssl_key {
                        query.append_pair("ssl-key", key);
                    }
                }
                _ => unreachable!(),
            }
        }
        let url = parsed_url.as_str();
        match config.kind {
            DatabaseKind::Postgres => {
                let pool = tokio::time::timeout_at(
                    connect_deadline,
                    PgPoolOptions::new()
                        .acquire_timeout(connect_timeout)
                        .connect(&url),
                )
                .await
                .context("PostgreSQL connection timed out after 5 seconds")??;
                Ok(Self::Postgres(
                    pool,
                    Arc::new(AtomicU64::new(0)),
                    DriverContext {
                        _tunnel: ssh_tunnel,
                        logger: None,
                    },
                ))
            }
            DatabaseKind::Mysql => {
                let pool = tokio::time::timeout_at(
                    connect_deadline,
                    MySqlPoolOptions::new()
                        .acquire_timeout(connect_timeout)
                        .connect(&url),
                )
                .await
                .context("MySQL connection timed out after 5 seconds")??;
                Ok(Self::Mysql(
                    pool,
                    Arc::new(AtomicU64::new(0)),
                    DriverContext {
                        _tunnel: ssh_tunnel,
                        logger: None,
                    },
                ))
            }
            _ => unreachable!(),
        }
    }
}
fn pg_set(rows: Vec<sqlx::postgres::PgRow>, fallback_columns: Vec<Column>) -> QueryResultSet {
    let columns: Vec<Column> = rows.first().map_or(fallback_columns, |row| {
        row.columns()
            .iter()
            .map(|column| Column {
                name: column.name().to_owned(),
            })
            .collect()
    });
    let values = rows
        .iter()
        .map(|r| {
            (0..columns.len())
                .map(|i| {
                    if let Ok(v) = r.try_get::<Option<bool>, _>(i) {
                        return v.map(DbValue::Bool).unwrap_or(DbValue::Null);
                    }
                    if let Ok(v) = r.try_get::<Option<i16>, _>(i) {
                        return v
                            .map(|number| DbValue::Int(number.into()))
                            .unwrap_or(DbValue::Null);
                    }
                    if let Ok(v) = r.try_get::<Option<i32>, _>(i) {
                        return v
                            .map(|number| DbValue::Int(number.into()))
                            .unwrap_or(DbValue::Null);
                    }
                    if let Ok(v) = r.try_get::<Option<i64>, _>(i) {
                        return v.map(DbValue::Int).unwrap_or(DbValue::Null);
                    }
                    if let Ok(v) = r.try_get::<Option<f64>, _>(i) {
                        return v.map(DbValue::Float).unwrap_or(DbValue::Null);
                    }
                    if let Ok(v) = r.try_get::<Option<serde_json::Value>, _>(i) {
                        return v
                            .and_then(|value| serde_json::to_string(&value).ok())
                            .map(DbValue::Json)
                            .unwrap_or(DbValue::Null);
                    }
                    if let Ok(v) = r.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>(i) {
                        return v
                            .map(|value| DbValue::DateTime(value.to_rfc3339()))
                            .unwrap_or(DbValue::Null);
                    }
                    if let Ok(v) = r.try_get::<Option<chrono::NaiveDateTime>, _>(i) {
                        return v
                            .map(|value| DbValue::DateTime(value.to_string()))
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
                    if let Ok(v) = r.try_get::<Option<String>, _>(i) {
                        return v.map(DbValue::Text).unwrap_or(DbValue::Null);
                    }
                    if let Ok(v) = r.try_get::<Option<Vec<u8>>, _>(i) {
                        return v.map(DbValue::Bytes).unwrap_or(DbValue::Null);
                    }
                    DbValue::Null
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
fn mysql_set(rows: Vec<sqlx::mysql::MySqlRow>, fallback_columns: Vec<Column>) -> QueryResultSet {
    let columns: Vec<Column> = rows.first().map_or(fallback_columns, |row| {
        row.columns()
            .iter()
            .map(|column| Column {
                name: column.name().to_owned(),
            })
            .collect()
    });
    let values = rows
        .iter()
        .map(|r| {
            (0..columns.len())
                .map(|i| {
                    // MySQL's bool decoder also accepts integer protocol values. The
                    // protocol metadata reports TINYINT(1) as BOOLEAN, so only decode
                    // BOOLEAN/BIT as bool and keep other integer types numeric.
                    let mysql_type = r.columns()[i].type_info().name();
                    if matches!(mysql_type, "BOOLEAN" | "BIT") {
                        if let Ok(v) = r.try_get::<Option<bool>, _>(i) {
                            return v.map(DbValue::Bool).unwrap_or(DbValue::Null);
                        }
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
                    if let Ok(v) = r.try_get::<Option<serde_json::Value>, _>(i) {
                        return v
                            .and_then(|value| serde_json::to_string(&value).ok())
                            .map(DbValue::Json)
                            .unwrap_or(DbValue::Null);
                    }
                    if let Ok(v) = r.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>(i) {
                        return v
                            .map(|value| DbValue::DateTime(value.to_rfc3339()))
                            .unwrap_or(DbValue::Null);
                    }
                    if let Ok(v) = r.try_get::<Option<chrono::NaiveDateTime>, _>(i) {
                        return v
                            .map(|value| DbValue::DateTime(value.to_string()))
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
                    if let Ok(v) = r.try_get::<Option<String>, _>(i) {
                        return v.map(DbValue::Text).unwrap_or(DbValue::Null);
                    }
                    if let Ok(v) = r.try_get::<Option<Vec<u8>>, _>(i) {
                        return v.map(DbValue::Bytes).unwrap_or(DbValue::Null);
                    }
                    DbValue::Null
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
fn returns_rows(sql: &str) -> bool {
    let words = super::sql_splitter::top_level_words(sql);
    let Some(first) = words.first() else {
        return false;
    };
    if first == "WITH" {
        // CTE bodies may contain SELECT or even data-modifying statements.
        // The command after the CTE is the last top-level query verb.
        let main_verb = words.iter().skip(1).rev().find(|verb| {
            matches!(
                verb.as_str(),
                "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "REPLACE"
            )
        });
        return main_verb.is_some_and(|verb| verb == "SELECT")
            || main_verb.is_none() && words.iter().any(|word| word == "VALUES")
            || words.iter().any(|word| word == "RETURNING");
    }
    matches!(
        first.as_str(),
        "SELECT" | "SHOW" | "DESCRIBE" | "DESC" | "EXPLAIN" | "VALUES"
    ) || words.iter().any(|word| word == "RETURNING")
}
#[async_trait]
impl DatabaseDriver for NetworkDriver {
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
                Self::Mysql(p, _, _tunnel) => {
                    Ok(sqlx::query_scalar("show databases").fetch_all(p).await?)
                }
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
        let sql = "select schema_name from information_schema.schemata where schema_name <> 'information_schema' and left(schema_name, 3) <> 'pg_' order by 1";
        let result = async {
            match self {
            Self::Postgres(pool, _, _tunnel) => Ok(sqlx::query_scalar(
                "select schema_name from information_schema.schemata where schema_name <> 'information_schema' and left(schema_name, 3) <> 'pg_' order by 1",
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
                "select table_name from information_schema.tables where table_schema=$1 and table_type='BASE TABLE' order by 1"
            }
            Self::Mysql(_, _, _) => {
                "select table_name from information_schema.tables where table_schema=? and table_type='BASE TABLE' order by 1"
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
                Ok(sqlx::query_scalar("select table_name from information_schema.tables where table_schema=$1 and table_type='BASE TABLE' order by 1").bind(schema).fetch_all(p).await?)
            }
            Self::Mysql(p, _, _tunnel) => Ok(sqlx::query_scalar(
                "select table_name from information_schema.tables where table_schema=? and table_type='BASE TABLE' order by 1",
            )
            .bind(database)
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
                "select table_name from information_schema.tables where table_schema=? and table_type='VIEW' order by 1"
            }
        };
        let result = async {
            match self {
            Self::Postgres(pool, _, _tunnel) => {
                let schema = if database.is_empty() {
                    self.current_schema().await?.unwrap_or_default()
                } else { database.to_owned() };
                Ok(sqlx::query_scalar("select table_name from information_schema.views where table_schema=$1 order by 1")
                    .bind(schema).fetch_all(pool).await?)
            }
            Self::Mysql(pool, _, _tunnel) => Ok(sqlx::query_scalar(
                "select table_name from information_schema.tables where table_schema=? and table_type='VIEW' order by 1",
            ).bind(database).fetch_all(pool).await?),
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
    async fn describe_view(&self, database: &str, view: &str) -> Result<String> {
        let started = std::time::Instant::now();
        let sql = match self {
            Self::Postgres(_, _, _) => "select pg_get_viewdef($1::regclass, true)".to_owned(),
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
                    let definition: String =
                        sqlx::query_scalar("select pg_get_viewdef($1::regclass, true)")
                            .bind(qualified.clone())
                            .fetch_one(pool)
                            .await?;
                    Ok(format!(
                        "CREATE OR REPLACE VIEW {qualified} AS\n{definition};"
                    ))
                }
                Self::Mysql(pool, _, _tunnel) => {
                    let qualified = format!(
                        "`{}`.`{}`",
                        database.replace('`', "``"),
                        view.replace('`', "``")
                    );
                    let row = sqlx::query(&format!("SHOW CREATE VIEW {qualified}"))
                        .fetch_one(pool)
                        .await?;
                    Ok(row.try_get::<String, _>(1)?)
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
                "select distinct concat(table_name, '.', index_name) from information_schema.statistics where table_schema=? order by 1"
            }
        };
        let result = async {
            match self {
            Self::Postgres(pool, _, _tunnel) => {
                let schema = if database.is_empty() {
                    self.current_schema().await?.unwrap_or_default()
                } else { database.to_owned() };
                Ok(sqlx::query_scalar("select indexname from pg_indexes where schemaname=$1 order by 1")
                    .bind(schema).fetch_all(pool).await?)
            }
            Self::Mysql(pool, _, _tunnel) => Ok(sqlx::query_scalar(
                "select distinct concat(table_name, '.', index_name) from information_schema.statistics where table_schema=? order by 1",
            ).bind(database).fetch_all(pool).await?),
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
                "select routine_name from information_schema.routines where specific_schema=$1 and routine_type='FUNCTION' order by 1"
            }
            Self::Mysql(_, _, _) => {
                "select routine_name from information_schema.routines where routine_schema=? and routine_type='FUNCTION' order by 1"
            }
        };
        let result = async {
            match self {
            Self::Postgres(pool, _, _tunnel) => {
                let schema = if database.is_empty() {
                    self.current_schema().await?.unwrap_or_default()
                } else { database.to_owned() };
                Ok(sqlx::query_scalar("select routine_name from information_schema.routines where specific_schema=$1 and routine_type='FUNCTION' order by 1")
                    .bind(schema).fetch_all(pool).await?)
            }
            Self::Mysql(pool, _, _tunnel) => Ok(sqlx::query_scalar(
                "select routine_name from information_schema.routines where routine_schema=? and routine_type='FUNCTION' order by 1",
            ).bind(database).fetch_all(pool).await?),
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
    async fn describe_table(&self, database: &str, table: &str) -> Result<TableSchema> {
        let pg_schema = if matches!(self, Self::Postgres(_, _, _tunnel)) && database.is_empty() {
            self.current_schema().await?.unwrap_or_default()
        } else {
            database.to_owned()
        };
        let qualified = match self {
            Self::Postgres(_, _, _tunnel) => format!(
                "\"{}\".\"{}\"",
                pg_schema.replace('"', "\"\""),
                table.replace('"', "\"\"")
            ),
            Self::Mysql(_, _, _tunnel) => format!(
                "`{}`.`{}`",
                database.replace('`', "``"),
                table.replace('`', "``")
            ),
        };
        match self {
            Self::Postgres(p, _, _tunnel) => {
                let schema = pg_schema;
                const COLUMN_SQL: &str = "select c.column_name,format_type(a.atttypid,a.atttypmod) as data_type,c.is_nullable,c.column_default,c.is_identity,c.identity_generation,c.is_generated,c.generation_expression,exists(select 1 from information_schema.key_column_usage k join information_schema.table_constraints t using(constraint_catalog,constraint_schema,constraint_name,table_name) where t.constraint_type='PRIMARY KEY' and k.table_schema=c.table_schema and k.table_name=c.table_name and k.column_name=c.column_name) as primary_key,col_description(t.oid,c.ordinal_position) as column_comment from information_schema.columns c join pg_namespace n on n.nspname=c.table_schema join pg_class t on t.relnamespace=n.oid and t.relname=c.table_name join pg_attribute a on a.attrelid=t.oid and a.attname=c.column_name and a.attnum>0 and not a.attisdropped where c.table_schema=$1 and c.table_name=$2 order by c.ordinal_position";
                let started = std::time::Instant::now();
                let query_rows = sqlx::query(COLUMN_SQL)
                    .bind(&schema)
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
                let columns = rows
                    .iter()
                    .map(|r| {
                        Ok(TableColumn {
                            name: r.try_get("column_name")?,
                            data_type: r.try_get("data_type")?,
                            nullable: r
                                .try_get::<String, _>("is_nullable")
                                .map(|v| v == "YES")
                                .unwrap_or(false),
                            default_value: r.try_get("column_default").ok(),
                            primary_key: r.try_get("primary_key").unwrap_or(false),
                            extra: if r
                                .try_get::<String, _>("is_identity")
                                .is_ok_and(|value| value == "YES")
                            {
                                let generation = r
                                    .try_get::<Option<String>, _>("identity_generation")
                                    .ok()
                                    .flatten()
                                    .unwrap_or_else(|| "BY DEFAULT".into());
                                format!("GENERATED {generation} AS IDENTITY")
                            } else if r
                                .try_get::<String, _>("is_generated")
                                .is_ok_and(|value| value == "ALWAYS")
                            {
                                r.try_get::<Option<String>, _>("generation_expression")
                                    .ok()
                                    .flatten()
                                    .map(|expression| {
                                        format!("GENERATED ALWAYS AS ({expression}) STORED")
                                    })
                                    .unwrap_or_else(|| "GENERATED ALWAYS".into())
                            } else {
                                String::new()
                            },
                            comment: r
                                .try_get::<Option<String>, _>("column_comment")
                                .unwrap_or(None),
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                let (indexes, foreign_keys, index_ddls) =
                    postgres_constraints(p, &schema, table, self.query_logger()).await?;
                let quote = |name: &str| format!("\"{}\"", name.replace('"', "\"\""));
                let primary_columns = columns
                    .iter()
                    .filter(|column| column.primary_key)
                    .map(|column| quote(&column.name))
                    .collect::<Vec<_>>();
                let mut definitions = columns
                    .iter()
                    .map(|c| {
                        let generated = c.extra.starts_with("GENERATED ");
                        format!(
                            "  {} {}{}{}{}",
                            quote(&c.name),
                            c.data_type,
                            if generated {
                                format!(" {}", c.extra)
                            } else {
                                String::new()
                            },
                            if c.nullable { "" } else { " NOT NULL" },
                            if generated {
                                String::new()
                            } else {
                                c.default_value
                                    .as_ref()
                                    .map(|default| format!(" DEFAULT {default}"))
                                    .unwrap_or_default()
                            }
                        )
                    })
                    .collect::<Vec<_>>();
                if !primary_columns.is_empty() {
                    definitions.push(format!("  PRIMARY KEY ({})", primary_columns.join(", ")));
                }
                let mut foreign_groups: BTreeMap<String, Vec<&ForeignKeySchema>> = BTreeMap::new();
                for foreign_key in &foreign_keys {
                    foreign_groups
                        .entry(foreign_key.name.clone())
                        .or_default()
                        .push(foreign_key);
                }
                for (name, keys) in foreign_groups {
                    let first = keys[0];
                    definitions.push(format!(
                        "  CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({}) ON UPDATE {} ON DELETE {}",
                        quote(&name),
                        keys.iter().map(|key| quote(&key.column)).collect::<Vec<_>>().join(", "),
                        match first.referenced_schema.as_deref() {
                            Some(referenced_schema) => format!(
                                "{}.{}",
                                quote(referenced_schema),
                                quote(&first.referenced_table)
                            ),
                            None => quote(&first.referenced_table),
                        },
                        keys.iter().map(|key| quote(&key.referenced_column)).collect::<Vec<_>>().join(", "),
                        first.on_update,
                        first.on_delete
                    ));
                }
                let mut ddl = format!(
                    "-- Reconstructed from PostgreSQL catalog metadata\nCREATE TABLE {qualified} (\n{}\n);",
                    definitions.join(",\n")
                );
                for index_ddl in index_ddls {
                    ddl.push_str(&format!("\n{index_ddl};"));
                }
                for column in &columns {
                    if let Some(comment) = column.comment.as_deref() {
                        ddl.push_str(&format!(
                            "\nCOMMENT ON COLUMN {qualified}.{} IS '{}';",
                            quote(&column.name),
                            comment.replace('\'', "''")
                        ));
                    }
                }
                Ok(TableSchema {
                    name: table.into(),
                    columns,
                    indexes,
                    foreign_keys,
                    ddl,
                })
            }
            Self::Mysql(p, _, _tunnel) => {
                const COLUMN_SQL: &str = "select column_name,column_type,is_nullable,column_default,column_key,extra,column_comment from information_schema.columns where table_schema=? and table_name=? order by ordinal_position";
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
                let columns = rows
                    .iter()
                    .map(|r| {
                        Ok(TableColumn {
                            name: r.try_get("column_name")?,
                            data_type: r.try_get("column_type")?,
                            nullable: r
                                .try_get::<String, _>("is_nullable")
                                .map(|v| v == "YES")
                                .unwrap_or(false),
                            default_value: r.try_get("column_default").ok(),
                            primary_key: r
                                .try_get::<String, _>("column_key")
                                .map(|v| v == "PRI")
                                .unwrap_or(false),
                            extra: r.try_get("extra").unwrap_or_default(),
                            comment: r.try_get("column_comment").ok(),
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                let ddl_sql = format!("SHOW CREATE TABLE {qualified}");
                let ddl_started = std::time::Instant::now();
                let ddl_result = sqlx::query_scalar::<_, String>(&ddl_sql).fetch_one(p).await;
                self.log_query(
                    &ddl_sql,
                    ddl_started,
                    u64::from(ddl_result.is_ok()),
                    ddl_result.as_ref().err().map(ToString::to_string),
                );
                let ddl = ddl_result.unwrap_or_default();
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
        let kind = match self {
            Self::Postgres(..) => DatabaseKind::Postgres,
            Self::Mysql(..) => DatabaseKind::Mysql,
        };
        let statements = super::sql_splitter::split_sql_with_kind(sql, Some(&kind));
        let mut results = Vec::new();
        for statement in statements {
            let statement_started = std::time::Instant::now();
            let result = match self {
                Self::Postgres(pool, active_pid, _tunnel) => {
                    let mut conn = pool.acquire().await?;
                    let pid_started = std::time::Instant::now();
                    let pid_result = sqlx::query_scalar("select pg_backend_pid()")
                        .fetch_one(&mut *conn)
                        .await;
                    self.log_query(
                        "select pg_backend_pid()",
                        pid_started,
                        u64::from(pid_result.is_ok()),
                        pid_result.as_ref().err().map(ToString::to_string),
                    );
                    let pid: i32 = pid_result?;
                    active_pid.store(pid as u64, Ordering::SeqCst);
                    let result: Result<QueryResultSet> = async {
                        if returns_rows(&statement) {
                            let rows = sqlx::query(&statement)
                                .fetch_all(&mut *conn)
                                .await
                                .context("PostgreSQL query failed")?;
                            let fallback_columns = if rows.is_empty() {
                                (&mut *conn)
                                    .describe(&statement)
                                    .await
                                    .ok()
                                    .map(|description| {
                                        description
                                            .columns()
                                            .iter()
                                            .map(|column| Column {
                                                name: column.name().to_owned(),
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default()
                            } else {
                                Vec::new()
                            };
                            Ok(pg_set(rows, fallback_columns))
                        } else {
                            sqlx::query(&statement)
                                .execute(&mut *conn)
                                .await
                                .map(|r| QueryResultSet {
                                    columns: vec![],
                                    rows: std::sync::Arc::new(Vec::new()),
                                    affected_rows: r.rows_affected(),
                                })
                                .context("PostgreSQL command failed")
                        }
                    }
                    .await;
                    active_pid.store(0, Ordering::SeqCst);
                    result
                }
                Self::Mysql(pool, active_id, _tunnel) => {
                    let mut conn = pool.acquire().await?;
                    let id_started = std::time::Instant::now();
                    let id_result = sqlx::query_scalar("select connection_id()")
                        .fetch_one(&mut *conn)
                        .await;
                    self.log_query(
                        "select connection_id()",
                        id_started,
                        u64::from(id_result.is_ok()),
                        id_result.as_ref().err().map(ToString::to_string),
                    );
                    let id: u64 = id_result?;
                    active_id.store(id, Ordering::SeqCst);
                    let result: Result<QueryResultSet> = async {
                        if returns_rows(&statement) {
                            let rows = sqlx::query(&statement)
                                .fetch_all(&mut *conn)
                                .await
                                .context("MySQL query failed")?;
                            let fallback_columns = if rows.is_empty() {
                                (&mut *conn)
                                    .describe(&statement)
                                    .await
                                    .ok()
                                    .map(|description| {
                                        description
                                            .columns()
                                            .iter()
                                            .map(|column| Column {
                                                name: column.name().to_owned(),
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default()
                            } else {
                                Vec::new()
                            };
                            Ok(mysql_set(rows, fallback_columns))
                        } else {
                            sqlx::query(&statement)
                                .execute(&mut *conn)
                                .await
                                .map(|r| QueryResultSet {
                                    columns: vec![],
                                    rows: std::sync::Arc::new(Vec::new()),
                                    affected_rows: r.rows_affected(),
                                })
                                .context("MySQL command failed")
                        }
                    }
                    .await;
                    active_id.store(0, Ordering::SeqCst);
                    result
                }
            };
            self.log_query(
                &statement,
                statement_started,
                result.as_ref().map_or(0, |result| {
                    (result.rows.len() as u64).max(result.affected_rows)
                }),
                result.as_ref().err().map(ToString::to_string),
            );
            results.push(result?);
        }
        Ok(results)
    }

    async fn ensure_atomic_import_target(&self, table: &str) -> Result<()> {
        let Self::Mysql(pool, _, _) = self else {
            return Ok(());
        };
        const ENGINE_SQL: &str = "SELECT t.engine, e.transactions FROM information_schema.tables t LEFT JOIN information_schema.engines e ON e.engine = t.engine WHERE t.table_schema = DATABASE() AND t.table_name = ?";
        let started = std::time::Instant::now();
        let query_result = sqlx::query(ENGINE_SQL)
            .bind(table)
            .fetch_optional(pool)
            .await;
        let result: Result<()> = match query_result {
            Err(error) => Err(error.into()),
            Ok(None) => anyhow::bail!("target table was not found in the active MySQL database"),
            Ok(Some(row)) => {
                let engine: Option<String> = row.try_get("engine")?;
                let transactions: Option<String> = row.try_get("transactions")?;
                match (engine.as_deref(), transactions.as_deref()) {
                    (Some(_), Some("YES")) => Ok(()),
                    (Some(engine), _) => anyhow::bail!(
                        "MySQL table {table} uses {engine}, which cannot guarantee transactional import rollback"
                    ),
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
                        let statement_result = sqlx::query(statement)
                            .execute(&mut *transaction)
                            .await
                            .map_err(anyhow::Error::from)
                            .and_then(|result| {
                                super::ensure_staged_row_was_affected(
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
                        let statement_result = sqlx::query(statement)
                            .execute(&mut *transaction)
                            .await
                            .map_err(anyhow::Error::from)
                            .and_then(|result| {
                                super::ensure_staged_row_was_affected(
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
        let kind = match self {
            Self::Postgres(_, _, _tunnel) => DatabaseKind::Postgres,
            Self::Mysql(_, _, _tunnel) => DatabaseKind::Mysql,
        };
        self.execute_sql(&super::page_query_sql(&kind, &r))
            .await
            .map(|mut x| x.remove(0))
    }
    async fn count_rows(&self, table: &str, where_clause: Option<&str>) -> Result<u64> {
        let kind = match self {
            Self::Postgres(_, _, _tunnel) => DatabaseKind::Postgres,
            Self::Mysql(_, _, _tunnel) => DatabaseKind::Mysql,
        };
        let sql = super::count_query_sql(&kind, table, where_clause);
        let result = self.execute_sql(&sql).await?;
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
                const SQL: &str = "select case when c.reltuples < 0 then null else c.reltuples::bigint end from pg_class c join pg_namespace n on n.oid = c.relnamespace where c.relname = $1 and n.nspname = current_schema() and c.relkind in ('r', 'p')";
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
                const SQL: &str = "select table_rows from information_schema.tables where table_schema = database() and table_name = ?";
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
            Self::Postgres(pool, pid, _tunnel) => {
                let id = pid.load(Ordering::SeqCst) as i32;
                if id != 0 {
                    let started = std::time::Instant::now();
                    let Some(mut connection) = pool.try_acquire() else {
                        anyhow::bail!(
                            "no idle PostgreSQL connection is available to cancel the query"
                        );
                    };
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
                    let _ = pid.compare_exchange(id as u64, 0, Ordering::SeqCst, Ordering::SeqCst);
                }
            }
            Self::Mysql(pool, active_id, _tunnel) => {
                let id = active_id.load(Ordering::SeqCst);
                if id != 0 {
                    let sql = format!("KILL QUERY {id}");
                    let started = std::time::Instant::now();
                    let Some(mut connection) = pool.try_acquire() else {
                        anyhow::bail!("no idle MySQL connection is available to cancel the query");
                    };
                    let result = match tokio::time::timeout(
                        std::time::Duration::from_millis(800),
                        sqlx::query(&sql).execute(&mut *connection),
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
    use super::NetworkDriver;
    use crate::{
        config::connection::{ConnectionConfig, DatabaseKind},
        db::{DatabaseDriver, PageQueryRequest, value::DbValue},
    };
    use std::time::{Duration, Instant};
    use tokio::net::TcpListener;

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
        let driver = NetworkDriver::connect(&config, password.as_deref()).await?;
        let server = driver.ping().await?;
        anyhow::ensure!(!server.version.is_empty(), "server version is empty");

        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let table = format!("tabula_it_{}_{}", std::process::id(), suffix);
        let small_integer_type = if expected_kind == DatabaseKind::Mysql {
            "TINYINT"
        } else {
            "SMALLINT"
        };
        driver
            .execute_sql(&format!(
                "CREATE TABLE {table} (id INTEGER PRIMARY KEY, payload VARCHAR(80) NOT NULL, active BOOLEAN NOT NULL, small_value {small_integer_type} NOT NULL); INSERT INTO {table} (id, payload, active, small_value) VALUES (1, 'alpha', TRUE, 7), (2, 'beta', FALSE, 1);"
            ))
            .await?;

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

        driver.execute_sql(&format!("DROP TABLE {table}")).await?;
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
        let result = NetworkDriver::connect(&config, None).await;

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
        live_database_smoke(&uri, DatabaseKind::Mysql)
            .await
            .expect("MariaDB driver smoke test");
    }
}
