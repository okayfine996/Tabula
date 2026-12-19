use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
    time::Instant,
};

use anyhow::{Context, Result};
use async_trait::async_trait;
use secrecy::SecretString;
use tiberius::{AuthMethod, Client, ColumnData, Config, EncryptionLevel, FromSqlOwned, Query, Row};
use tokio::{net::TcpStream, sync::Mutex};
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

use super::{
    Column, DatabaseDriver, PageQueryRequest, QueryResultSet, ServerInfo,
    schema::{ForeignKeySchema, IndexSchema, TableColumn, TableSchema},
    value::DbValue,
};
use crate::{config::connection::ConnectionConfig, state::RawQueryLogger};

type SqlServerClient = Client<Compat<TcpStream>>;

pub struct SqlServerDriver {
    client: Arc<Mutex<Option<SqlServerClient>>>,
    cancel_client: Arc<Mutex<Option<SqlServerClient>>>,
    session_id: Arc<AtomicI32>,
    query_running: AtomicBool,
    tds: Config,
    host: String,
    port: u16,
    _ssh_tunnel: Option<Arc<super::ssh_tunnel::SshTunnel>>,
    logger: Option<RawQueryLogger>,
}

impl SqlServerDriver {
    pub async fn connect(
        config: &ConnectionConfig,
        password: Option<&str>,
        ssh_secret: Option<&SecretString>,
    ) -> Result<Self> {
        if config.ssl_cert.is_some() != config.ssl_key.is_some() {
            anyhow::bail!(
                "SQL Server mutual TLS requires both a client certificate and private key"
            );
        }
        let host = config.host.as_deref().context("missing SQL Server host")?;
        let port = config.port.unwrap_or(1433);
        let ssh_tunnel = if let Some(ssh) = &config.ssh_tunnel {
            Some(Arc::new(
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    super::ssh_tunnel::SshTunnel::open(ssh, ssh_secret, host, port),
                )
                .await
                .context("SSH tunnel connection timed out after 5 seconds")??,
            ))
        } else {
            None
        };
        let username = config
            .username
            .as_deref()
            .context("missing SQL Server username")?;
        let password = password.unwrap_or_default();
        let database = config.database.clone().unwrap_or_else(|| "master".into());
        let mut tds = Config::new();
        tds.host(host);
        tds.port(port);
        tds.database(&database);
        tds.authentication(AuthMethod::sql_server(username, password));
        let ssl_mode = config.ssl_mode.to_ascii_lowercase();
        if ssl_mode == "disable" || ssl_mode == "disabled" {
            if config.ssl_cert.is_some() {
                anyhow::bail!("SQL Server client certificates require TLS encryption");
            }
            tds.encryption(EncryptionLevel::NotSupported);
        } else if ssl_mode == "no-verify" || ssl_mode == "insecure" {
            tds.trust_cert();
        } else if ssl_mode == "prefer" || ssl_mode == "allow" {
            tds.encryption(EncryptionLevel::On);
        }
        if let Some(ca) = &config.ssl_ca {
            tds.trust_cert_ca(ca);
        }
        if let (Some(cert), Some(key)) = (&config.ssl_cert, &config.ssl_key) {
            tds.client_identity(cert, key);
        }
        let (mut client, cancel_client) = tokio::try_join!(
            connect_client(&tds, host, port, ssh_tunnel.as_ref()),
            connect_client(&tds, host, port, ssh_tunnel.as_ref()),
        )?;
        let session_id = session_id(&mut client).await?;
        Ok(Self {
            client: Arc::new(Mutex::new(Some(client))),
            cancel_client: Arc::new(Mutex::new(Some(cancel_client))),
            session_id: Arc::new(AtomicI32::new(session_id)),
            query_running: AtomicBool::new(false),
            tds,
            host: host.to_owned(),
            port,
            _ssh_tunnel: ssh_tunnel,
            logger: None,
        })
    }

    pub fn with_query_logger(mut self, logger: RawQueryLogger) -> Self {
        self.logger = Some(logger);
        self
    }

    async fn query(&self, sql: &str) -> Result<Vec<Vec<Row>>> {
        let started = Instant::now();
        let result = {
            let mut client_guard = self.client.lock().await;
            let Some(client) = client_guard.as_mut() else {
                anyhow::bail!("SQL Server session is reconnecting after query cancellation");
            };
            self.query_running.store(true, Ordering::Release);
            let query = Query::new(sql);
            let result = match query.query(client).await {
                Ok(stream) => stream.into_results().await,
                Err(error) => Err(error),
            };
            self.query_running.store(false, Ordering::Release);
            result
        };
        if let Some(logger) = &self.logger {
            logger.record(
                sql,
                started.elapsed().as_millis() as u64,
                result
                    .as_ref()
                    .map_or(0, |sets| sets.iter().map(|set| set.len() as u64).sum()),
                result.as_ref().err().map(ToString::to_string),
            );
        }
        result.context("execute SQL Server query")
    }

    async fn reconnect_sessions(&self) -> Result<()> {
        let mut client_guard = self.client.lock().await;
        let mut cancel_guard = self.cancel_client.lock().await;
        drop(client_guard.take());
        drop(cancel_guard.take());
        let (mut client, cancel_client) = tokio::try_join!(
            connect_client(&self.tds, &self.host, self.port, self._ssh_tunnel.as_ref()),
            connect_client(&self.tds, &self.host, self.port, self._ssh_tunnel.as_ref()),
        )?;
        self.session_id
            .store(session_id(&mut client).await?, Ordering::Release);
        *client_guard = Some(client);
        *cancel_guard = Some(cancel_client);
        Ok(())
    }

    async fn first_rows(&self, sql: &str) -> Result<Vec<Row>> {
        Ok(self
            .query(sql)
            .await?
            .into_iter()
            .next()
            .unwrap_or_default())
    }

    async fn use_database(&self, database: &str) -> Result<()> {
        let sql = format!("USE {}", quote_identifier(database));
        let started = Instant::now();
        let mut client_guard = self.client.lock().await;
        let result: Result<()> = async {
            let client = client_guard
                .as_mut()
                .context("SQL Server session is reconnecting")?;
            client.simple_query(&sql).await?.into_results().await?;
            Ok::<(), anyhow::Error>(())
        }
        .await
        .context("switch SQL Server database");
        if let Some(logger) = &self.logger {
            logger.record(
                &sql,
                started.elapsed().as_millis() as u64,
                0,
                result.as_ref().err().map(ToString::to_string),
            );
        }
        result
    }
}

fn quote_identifier(value: &str) -> String {
    format!("[{}]", value.replace(']', "]]"))
}

fn row_to_result(rows: Vec<Row>) -> QueryResultSet {
    let columns = rows
        .first()
        .map(|row| {
            row.columns()
                .iter()
                .map(|column| Column {
                    name: column.name().to_owned(),
                })
                .collect()
        })
        .unwrap_or_default();
    let values = rows
        .into_iter()
        .map(|row| row.into_iter().map(column_data_value).collect())
        .collect::<Vec<Vec<DbValue>>>();
    QueryResultSet {
        columns,
        affected_rows: values.len() as u64,
        rows: Arc::new(values),
    }
}

fn column_data_value(value: ColumnData<'static>) -> DbValue {
    match value {
        ColumnData::U8(v) => v.map(|v| DbValue::Int(v as i64)),
        ColumnData::I16(v) => v.map(|v| DbValue::Int(v as i64)),
        ColumnData::I32(v) => v.map(|v| DbValue::Int(v as i64)),
        ColumnData::I64(v) => v.map(DbValue::Int),
        ColumnData::F32(v) => v.map(|v| DbValue::Float(v as f64)),
        ColumnData::F64(v) => v.map(DbValue::Float),
        ColumnData::Bit(v) => v.map(DbValue::Bool),
        ColumnData::String(v) => v.map(|v| DbValue::Text(v.into_owned())),
        ColumnData::Guid(v) => v.map(|v| DbValue::Text(v.to_string())),
        ColumnData::Binary(v) => v.map(|v| DbValue::Bytes(v.into_owned())),
        ColumnData::Numeric(v) => v.map(|v| DbValue::Text(v.to_string())),
        ColumnData::Xml(v) => v.map(|v| DbValue::Text(v.to_string())),
        value @ (ColumnData::DateTime(_)
        | ColumnData::SmallDateTime(_)
        | ColumnData::DateTime2(_)) => tiberius::time::chrono::NaiveDateTime::from_sql_owned(value)
            .ok()
            .flatten()
            .map(|value| DbValue::DateTime(value.format("%Y-%m-%d %H:%M:%S%.f").to_string())),
        value @ ColumnData::Date(_) => tiberius::time::chrono::NaiveDate::from_sql_owned(value)
            .ok()
            .flatten()
            .map(|value| DbValue::DateTime(value.format("%Y-%m-%d").to_string())),
        value @ ColumnData::Time(_) => tiberius::time::chrono::NaiveTime::from_sql_owned(value)
            .ok()
            .flatten()
            .map(|value| DbValue::Text(value.format("%H:%M:%S%.f").to_string())),
        value @ ColumnData::DateTimeOffset(_) => tiberius::time::chrono::DateTime::<
            tiberius::time::chrono::FixedOffset,
        >::from_sql_owned(value)
        .ok()
        .flatten()
        .map(|value| DbValue::DateTime(value.to_rfc3339())),
    }
    .unwrap_or(DbValue::Null)
}

fn text(row: &Row, column: &str) -> String {
    row.try_get::<&str, _>(column)
        .ok()
        .flatten()
        .unwrap_or_default()
        .to_owned()
}

#[async_trait]
impl DatabaseDriver for SqlServerDriver {
    async fn ping(&self) -> Result<ServerInfo> {
        let rows = self.first_rows("SELECT @@VERSION AS version").await?;
        Ok(ServerInfo {
            version: rows
                .first()
                .map(|row| text(row, "version"))
                .unwrap_or_else(|| "Microsoft SQL Server".into()),
        })
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        Ok(self
            .first_rows("SELECT name FROM sys.databases WHERE state = 0 ORDER BY name")
            .await?
            .iter()
            .map(|row| text(row, "name"))
            .collect())
    }

    async fn list_schemas(&self) -> Result<Vec<String>> {
        Ok(self
            .first_rows("SELECT name FROM sys.schemas ORDER BY name")
            .await?
            .iter()
            .map(|row| text(row, "name"))
            .collect())
    }

    async fn current_schema(&self) -> Result<Option<String>> {
        let rows = self
            .first_rows("SELECT SCHEMA_NAME() AS schema_name")
            .await?;
        Ok(rows.first().map(|row| text(row, "schema_name")))
    }

    async fn list_tables(&self, database: &str) -> Result<Vec<String>> {
        self.use_database(database).await?;
        Ok(self
            .first_rows(
                "SELECT s.name + '.' + t.name AS name FROM sys.tables t JOIN sys.schemas s ON \
                 s.schema_id=t.schema_id ORDER BY s.name,t.name",
            )
            .await?
            .iter()
            .map(|row| text(row, "name"))
            .collect())
    }

    async fn list_views(&self, database: &str) -> Result<Vec<String>> {
        self.use_database(database).await?;
        Ok(self
            .first_rows(
                "SELECT s.name + '.' + v.name AS name FROM sys.views v JOIN sys.schemas s ON \
                 s.schema_id=v.schema_id ORDER BY s.name,v.name",
            )
            .await?
            .iter()
            .map(|row| text(row, "name"))
            .collect())
    }

    async fn list_indexes(&self, database: &str) -> Result<Vec<String>> {
        self.use_database(database).await?;
        Ok(self
            .first_rows(
                "SELECT s.name + '.' + t.name + '.' + i.name AS name FROM sys.indexes i JOIN \
                 sys.tables t ON t.object_id=i.object_id JOIN sys.schemas s ON \
                 s.schema_id=t.schema_id WHERE i.name IS NOT NULL ORDER BY s.name,t.name,i.name",
            )
            .await?
            .iter()
            .map(|row| text(row, "name"))
            .collect())
    }

    async fn list_functions(&self, database: &str) -> Result<Vec<String>> {
        self.use_database(database).await?;
        Ok(self
            .first_rows(
                "SELECT s.name + '.' + o.name AS name FROM sys.objects o JOIN sys.schemas s ON \
                 s.schema_id=o.schema_id WHERE o.type IN ('FN','IF','TF','FS','FT') ORDER BY \
                 s.name,o.name",
            )
            .await?
            .iter()
            .map(|row| text(row, "name"))
            .collect())
    }

    async fn describe_view(&self, database: &str, view: &str) -> Result<String> {
        self.use_database(database).await?;
        let (schema, name) = view.split_once('.').unwrap_or(("dbo", view));
        let sql = format!(
            "SELECT definition FROM sys.sql_modules WHERE object_id=OBJECT_ID({})",
            sql_literal(&format!("{schema}.{name}"))
        );
        let rows = self.first_rows(&sql).await?;
        Ok(rows
            .first()
            .and_then(|row| row.try_get::<&str, _>("definition").ok().flatten())
            .unwrap_or("View definition is unavailable (encrypted or permission denied)")
            .to_owned())
    }

    async fn describe_table(&self, database: &str, table: &str) -> Result<TableSchema> {
        self.use_database(database).await?;
        let (schema_name, table_name) = table.split_once('.').unwrap_or(("dbo", table));
        let sql = format!(
            "SELECT c.name, CASE WHEN TYPE_NAME(c.user_type_id) IN \
             ('varchar','char','varbinary','binary') THEN TYPE_NAME(c.user_type_id)+'('+CASE WHEN \
             c.max_length=-1 THEN 'max' ELSE CAST(c.max_length AS varchar(10)) END+')' WHEN \
             TYPE_NAME(c.user_type_id) IN ('nvarchar','nchar') THEN \
             TYPE_NAME(c.user_type_id)+'('+CASE WHEN c.max_length=-1 THEN 'max' ELSE \
             CAST(c.max_length/2 AS varchar(10)) END+')' WHEN TYPE_NAME(c.user_type_id) IN \
             ('decimal','numeric') THEN TYPE_NAME(c.user_type_id)+'('+CAST(c.precision AS \
             varchar(10))+','+CAST(c.scale AS varchar(10))+')' WHEN TYPE_NAME(c.user_type_id) IN \
             ('time','datetime2','datetimeoffset') THEN \
             TYPE_NAME(c.user_type_id)+'('+CAST(c.scale AS varchar(10))+')' ELSE \
             TYPE_NAME(c.user_type_id) END AS data_type, c.is_nullable, dc.definition AS \
             default_value, c.is_identity, CONVERT(nvarchar(100), identity_column.seed_value) AS \
             identity_seed, CONVERT(nvarchar(100), identity_column.increment_value) AS \
             identity_increment, computed.definition AS computed_definition, \
             computed.is_persisted AS computed_persisted, CAST(CASE WHEN pk.column_id IS NULL \
             THEN 0 ELSE 1 END AS bit) AS is_primary, CAST(ep.value AS nvarchar(max)) AS \
             column_comment FROM sys.columns c JOIN sys.tables t ON t.object_id=c.object_id JOIN \
             sys.schemas s ON s.schema_id=t.schema_id LEFT JOIN sys.default_constraints dc ON \
             dc.object_id=c.default_object_id LEFT JOIN sys.identity_columns identity_column ON \
             identity_column.object_id=c.object_id AND identity_column.column_id=c.column_id LEFT \
             JOIN sys.computed_columns computed ON computed.object_id=c.object_id AND \
             computed.column_id=c.column_id LEFT JOIN sys.extended_properties ep ON \
             ep.major_id=c.object_id AND ep.minor_id=c.column_id AND ep.name='MS_Description' \
             LEFT JOIN (SELECT ic.object_id,ic.column_id FROM sys.indexes i JOIN \
             sys.index_columns ic ON ic.object_id=i.object_id AND ic.index_id=i.index_id WHERE \
             i.is_primary_key=1) pk ON pk.object_id=c.object_id AND pk.column_id=c.column_id \
             WHERE s.name={} AND t.name={} ORDER BY c.column_id",
            sql_literal(schema_name),
            sql_literal(table_name)
        );
        let rows = self.first_rows(&sql).await?;
        let columns = rows
            .iter()
            .map(|row| TableColumn {
                name: text(row, "name"),
                data_type: text(row, "data_type"),
                nullable: row
                    .try_get::<bool, _>("is_nullable")
                    .ok()
                    .flatten()
                    .unwrap_or(true),
                default_value: row
                    .try_get::<&str, _>("default_value")
                    .ok()
                    .flatten()
                    .map(str::to_owned),
                primary_key: row
                    .try_get::<bool, _>("is_primary")
                    .ok()
                    .flatten()
                    .unwrap_or(false),
                extra: if row
                    .try_get::<bool, _>("is_identity")
                    .ok()
                    .flatten()
                    .unwrap_or(false)
                {
                    let seed = row
                        .try_get::<&str, _>("identity_seed")
                        .ok()
                        .flatten()
                        .unwrap_or("1");
                    let increment = row
                        .try_get::<&str, _>("identity_increment")
                        .ok()
                        .flatten()
                        .unwrap_or("1");
                    format!("IDENTITY({seed},{increment})")
                } else if let Some(definition) =
                    row.try_get::<&str, _>("computed_definition").ok().flatten()
                {
                    format!(
                        "COMPUTED AS {definition}{}",
                        if row
                            .try_get::<bool, _>("computed_persisted")
                            .ok()
                            .flatten()
                            .unwrap_or(false)
                        {
                            " PERSISTED"
                        } else {
                            ""
                        }
                    )
                } else {
                    String::new()
                },
                comment: row
                    .try_get::<&str, _>("column_comment")
                    .ok()
                    .flatten()
                    .map(str::to_owned),
            })
            .collect::<Vec<_>>();
        let index_sql = format!(
            "SELECT i.name AS index_name, i.is_unique, i.is_primary_key, i.type_desc, c.name AS \
             column_name, ic.key_ordinal, ic.is_descending_key, ic.is_included_column, \
             i.filter_definition FROM sys.indexes i JOIN sys.tables t ON t.object_id=i.object_id \
             JOIN sys.schemas s ON s.schema_id=t.schema_id JOIN sys.index_columns ic ON \
             ic.object_id=i.object_id AND ic.index_id=i.index_id JOIN sys.columns c ON \
             c.object_id=ic.object_id AND c.column_id=ic.column_id WHERE s.name={} AND t.name={} \
             AND i.is_hypothetical=0 ORDER BY \
             i.name,ic.is_included_column,ic.key_ordinal,ic.index_column_id",
            sql_literal(schema_name),
            sql_literal(table_name)
        );
        let mut index_map = std::collections::BTreeMap::<
            String,
            (
                bool,
                String,
                Vec<(String, bool, bool)>,
                Option<String>,
                bool,
            ),
        >::new();
        for row in self.first_rows(&index_sql).await? {
            let name = text(&row, "index_name");
            let entry = index_map.entry(name).or_insert_with(|| {
                (
                    row.try_get::<bool, _>("is_unique")
                        .ok()
                        .flatten()
                        .unwrap_or(false),
                    text(&row, "type_desc"),
                    Vec::new(),
                    row.try_get::<&str, _>("filter_definition")
                        .ok()
                        .flatten()
                        .map(str::to_owned),
                    row.try_get::<bool, _>("is_primary_key")
                        .ok()
                        .flatten()
                        .unwrap_or(false),
                )
            });
            entry.2.push((
                text(&row, "column_name"),
                row.try_get::<bool, _>("is_included_column")
                    .ok()
                    .flatten()
                    .unwrap_or(false),
                row.try_get::<bool, _>("is_descending_key")
                    .ok()
                    .flatten()
                    .unwrap_or(false),
            ));
        }
        let indexes = index_map
            .iter()
            .filter(|(_, (_, _, _, _, primary))| !primary)
            .map(|(name, (unique, index_type, columns, _, _))| IndexSchema {
                simple: false,
                name: name.clone(),
                columns: columns.iter().map(|(name, _, _)| name.clone()).collect(),
                unique: *unique,
                index_type: index_type.clone(),
            })
            .collect();
        let fk_sql = format!(
            "SELECT fk.name AS fk_name, pc.name AS column_name, rs.name + '.' + rt.name AS \
             referenced_table, rc.name AS referenced_column, fk.update_referential_action_desc AS \
             on_update, fk.delete_referential_action_desc AS on_delete FROM sys.foreign_keys fk \
             JOIN sys.tables pt ON pt.object_id=fk.parent_object_id JOIN sys.schemas ps ON \
             ps.schema_id=pt.schema_id JOIN sys.foreign_key_columns fkc ON \
             fkc.constraint_object_id=fk.object_id JOIN sys.columns pc ON \
             pc.object_id=fkc.parent_object_id AND pc.column_id=fkc.parent_column_id JOIN \
             sys.tables rt ON rt.object_id=fk.referenced_object_id JOIN sys.schemas rs ON \
             rs.schema_id=rt.schema_id JOIN sys.columns rc ON \
             rc.object_id=fkc.referenced_object_id AND rc.column_id=fkc.referenced_column_id \
             WHERE ps.name={} AND pt.name={} ORDER BY fk.name,fkc.constraint_column_id",
            sql_literal(schema_name),
            sql_literal(table_name)
        );
        let foreign_keys = self
            .first_rows(&fk_sql)
            .await?
            .iter()
            .map(|row| ForeignKeySchema {
                name: text(row, "fk_name"),
                column: text(row, "column_name"),
                referenced_table: text(row, "referenced_table"),
                referenced_schema: None,
                referenced_column: text(row, "referenced_column"),
                on_update: text(row, "on_update"),
                on_delete: text(row, "on_delete"),
            })
            .collect::<Vec<_>>();
        let mut definitions = columns
            .iter()
            .map(|column| {
                if let Some(computed) = column.extra.strip_prefix("COMPUTED AS ") {
                    format!("    {} AS {computed}", quote_identifier(&column.name))
                } else {
                    format!(
                        "    {} {}{} {}{}",
                        quote_identifier(&column.name),
                        column.data_type,
                        if column.extra.starts_with("IDENTITY(") {
                            format!(" {}", column.extra)
                        } else {
                            String::new()
                        },
                        if column.nullable { "NULL" } else { "NOT NULL" },
                        column
                            .default_value
                            .as_ref()
                            .map(|value| format!(" DEFAULT {value}"))
                            .unwrap_or_default()
                    )
                }
            })
            .collect::<Vec<_>>();
        if let Some((name, (_, index_type, key_columns, _, true))) =
            index_map.iter().find(|(_, (_, _, _, _, primary))| *primary)
        {
            let keys = key_columns
                .iter()
                .filter(|(_, included, _)| !included)
                .map(|(column, _, descending)| {
                    format!(
                        "{} {}",
                        quote_identifier(column),
                        if *descending { "DESC" } else { "ASC" }
                    )
                })
                .collect::<Vec<_>>();
            definitions.push(format!(
                "    CONSTRAINT {} PRIMARY KEY {} ({})",
                quote_identifier(name),
                if index_type == "CLUSTERED" {
                    "CLUSTERED"
                } else {
                    "NONCLUSTERED"
                },
                keys.join(", ")
            ));
        } else {
            let primary = columns
                .iter()
                .filter(|column| column.primary_key)
                .map(|column| quote_identifier(&column.name))
                .collect::<Vec<_>>();
            if !primary.is_empty() {
                definitions.push(format!("    PRIMARY KEY ({})", primary.join(", ")));
            }
        }
        let mut foreign_groups =
            std::collections::BTreeMap::<String, Vec<&ForeignKeySchema>>::new();
        for foreign_key in &foreign_keys {
            foreign_groups
                .entry(foreign_key.name.clone())
                .or_default()
                .push(foreign_key);
        }
        for (name, parts) in foreign_groups {
            let foreign_key = parts[0];
            let (reference_schema, reference_table) = foreign_key
                .referenced_table
                .split_once('.')
                .unwrap_or(("dbo", foreign_key.referenced_table.as_str()));
            let local_columns = parts
                .iter()
                .map(|part| quote_identifier(&part.column))
                .collect::<Vec<_>>()
                .join(", ");
            let referenced_columns = parts
                .iter()
                .map(|part| quote_identifier(&part.referenced_column))
                .collect::<Vec<_>>()
                .join(", ");
            let mut definition = format!(
                "    CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {}.{} ({})",
                quote_identifier(&name),
                local_columns,
                quote_identifier(reference_schema),
                quote_identifier(reference_table),
                referenced_columns
            );
            for (clause, action) in [
                ("ON UPDATE", foreign_key.on_update.as_str()),
                ("ON DELETE", foreign_key.on_delete.as_str()),
            ] {
                if matches!(action, "CASCADE" | "NO_ACTION" | "SET_NULL" | "SET_DEFAULT") {
                    definition.push_str(&format!(" {clause} {}", action.replace('_', " ")));
                }
            }
            definitions.push(definition);
        }
        let mut ddl = format!(
            "CREATE TABLE {}.{} (\n{}\n);",
            quote_identifier(schema_name),
            quote_identifier(table_name),
            definitions.join(",\n")
        );
        for (name, (unique, index_type, columns, filter, primary)) in &index_map {
            if *primary {
                continue;
            }
            if !matches!(index_type.as_str(), "CLUSTERED" | "NONCLUSTERED") {
                ddl.push_str(&format!(
                    "\n-- Index {} ({index_type}) requires manual scripting.",
                    quote_identifier(name)
                ));
                continue;
            }
            let key_columns = columns
                .iter()
                .filter(|(_, included, _)| !included)
                .map(|(column, _, descending)| {
                    format!(
                        "{} {}",
                        quote_identifier(column),
                        if *descending { "DESC" } else { "ASC" }
                    )
                })
                .collect::<Vec<_>>();
            if key_columns.is_empty() {
                continue;
            }
            let included_columns = columns
                .iter()
                .filter(|(_, included, _)| *included)
                .map(|(column, _, _)| quote_identifier(column))
                .collect::<Vec<_>>();
            ddl.push_str(&format!(
                "\nCREATE {}{} INDEX {} ON {}.{} ({})",
                if *unique { "UNIQUE " } else { "" },
                if index_type == "CLUSTERED" {
                    "CLUSTERED"
                } else {
                    "NONCLUSTERED"
                },
                quote_identifier(name),
                quote_identifier(schema_name),
                quote_identifier(table_name),
                key_columns.join(", ")
            ));
            if !included_columns.is_empty() {
                ddl.push_str(&format!(" INCLUDE ({})", included_columns.join(", ")));
            }
            if let Some(filter) = filter.as_deref() {
                ddl.push_str(&format!(" WHERE {filter}"));
            }
            ddl.push(';');
        }
        for column in &columns {
            if let Some(comment) = column.comment.as_deref() {
                ddl.push_str(&format!(
                    "\nEXEC sys.sp_addextendedproperty @name=N'MS_Description', @value={}, \
                     @level0type=N'SCHEMA', @level0name={}, @level1type=N'TABLE', @level1name={}, \
                     @level2type=N'COLUMN', @level2name={};",
                    sql_literal(comment),
                    sql_literal(schema_name),
                    sql_literal(table_name),
                    sql_literal(&column.name)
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

    async fn execute_sql(&self, sql: &str) -> Result<Vec<QueryResultSet>> {
        let sets = self.query(sql).await?;
        Ok(sets.into_iter().map(row_to_result).collect())
    }

    async fn explain_query(
        &self,
        _kind: &crate::config::connection::DatabaseKind,
        sql: &str,
        analyze: bool,
    ) -> Result<Vec<QueryResultSet>> {
        let enable_sql = if analyze {
            "SET STATISTICS XML ON"
        } else {
            "SET SHOWPLAN_XML ON"
        };
        let disable_sql = if analyze {
            "SET STATISTICS XML OFF"
        } else {
            "SET SHOWPLAN_XML OFF"
        };
        let started = Instant::now();
        let result = async {
            let mut client_guard = self.client.lock().await;
            let client = client_guard
                .as_mut()
                .context("SQL Server session is reconnecting")?;
            self.query_running.store(true, Ordering::Release);

            let enable_started = Instant::now();
            let enable = async {
                client
                    .simple_query(enable_sql)
                    .await?
                    .into_results()
                    .await?;
                Ok::<_, anyhow::Error>(())
            }
            .await;
            if let Some(logger) = &self.logger {
                logger.record(
                    enable_sql,
                    enable_started.elapsed().as_millis() as u64,
                    0,
                    enable.as_ref().err().map(ToString::to_string),
                );
            }

            let plan_started = Instant::now();
            let plan: Result<Vec<QueryResultSet>> = if let Err(error) = enable {
                Err(error)
            } else {
                match Query::new(sql).query(client).await {
                    Ok(stream) => stream
                        .into_results()
                        .await
                        .map(|sets| sets.into_iter().map(row_to_result).collect())
                        .map_err(anyhow::Error::from),
                    Err(error) => Err(error.into()),
                }
            };
            let plan_rows = plan
                .as_ref()
                .map_or(0, |sets| sets.iter().map(|set| set.rows.len() as u64).sum());
            if let Some(logger) = &self.logger {
                logger.record(
                    sql,
                    plan_started.elapsed().as_millis() as u64,
                    plan_rows,
                    plan.as_ref().err().map(ToString::to_string),
                );
            }

            let disable_started = Instant::now();
            let disable = async {
                client
                    .simple_query(disable_sql)
                    .await?
                    .into_results()
                    .await?;
                Ok::<_, anyhow::Error>(())
            }
            .await;
            if let Some(logger) = &self.logger {
                logger.record(
                    disable_sql,
                    disable_started.elapsed().as_millis() as u64,
                    0,
                    disable.as_ref().err().map(ToString::to_string),
                );
            }
            self.query_running.store(false, Ordering::Release);
            drop(client_guard);

            if disable.is_err() {
                self.reconnect_sessions()
                    .await
                    .context("restore SQL Server session after Explain failed")?;
            }
            match (plan, disable) {
                (Ok(results), Ok(())) => Ok(results),
                (Err(error), Ok(())) => Err(error),
                (Ok(_), Err(error)) => Err(error.context("could not disable SQL Server plan mode")),
                (Err(error), Err(reset_error)) => Err(error.context(format!(
                    "could not disable SQL Server plan mode: {reset_error}"
                ))),
            }
        }
        .await;
        if let Some(logger) = &self.logger {
            logger.record(
                "SQL Server Explain",
                started.elapsed().as_millis() as u64,
                0,
                result.as_ref().err().map(ToString::to_string),
            );
        }
        result
    }

    async fn execute_transaction(&self, statements: &[String]) -> Result<u64> {
        let mut client_guard = self.client.lock().await;
        let client = client_guard
            .as_mut()
            .context("SQL Server session is reconnecting")?;
        let started = Instant::now();
        let begin = async {
            client
                .simple_query("BEGIN TRANSACTION")
                .await?
                .into_results()
                .await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if let Some(logger) = &self.logger {
            logger.record(
                "BEGIN TRANSACTION",
                started.elapsed().as_millis() as u64,
                0,
                begin.as_ref().err().map(ToString::to_string),
            );
        }
        begin?;
        let result = async {
            let mut affected = 0_u64;
            for (index, sql) in statements.iter().enumerate() {
                let started = Instant::now();
                let statement_result = client
                    .execute(sql, &[])
                    .await
                    .map_err(anyhow::Error::from)
                    .and_then(|result| {
                        let rows = result.rows_affected().iter().sum();
                        super::ensure_staged_row_was_affected(sql, rows)?;
                        Ok(result)
                    })
                    .map_err(|error| error.context(format!("IMPORT_ROW_INDEX={index}")));
                let rows = statement_result
                    .as_ref()
                    .map_or(0, |result| result.rows_affected().iter().sum());
                if let Some(logger) = &self.logger {
                    logger.record(
                        sql,
                        started.elapsed().as_millis() as u64,
                        rows,
                        statement_result.as_ref().err().map(ToString::to_string),
                    );
                }
                affected += statement_result?.total();
            }
            Ok::<_, anyhow::Error>(affected)
        }
        .await;
        match result {
            Ok(affected) => {
                let started = Instant::now();
                let commit = async {
                    client
                        .simple_query("COMMIT TRANSACTION")
                        .await?
                        .into_results()
                        .await?;
                    Ok::<_, anyhow::Error>(())
                }
                .await;
                if let Some(logger) = &self.logger {
                    logger.record(
                        "COMMIT TRANSACTION",
                        started.elapsed().as_millis() as u64,
                        0,
                        commit.as_ref().err().map(ToString::to_string),
                    );
                }
                commit.context("transaction commit failed; database outcome may be uncertain")?;
                Ok(affected)
            }
            Err(error) => {
                let started = Instant::now();
                let rollback = async {
                    client
                        .simple_query("IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION")
                        .await?
                        .into_results()
                        .await?;
                    Ok::<_, anyhow::Error>(())
                }
                .await;
                if let Some(logger) = &self.logger {
                    logger.record(
                        "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION",
                        started.elapsed().as_millis() as u64,
                        0,
                        rollback.as_ref().err().map(ToString::to_string),
                    );
                }
                match rollback {
                    Ok(()) => Err(error),
                    Err(rollback_error) => Err(error.context(format!(
                        "transaction rollback also failed: {rollback_error}"
                    ))),
                }
            }
        }
    }

    async fn query_page(&self, request: PageQueryRequest) -> Result<QueryResultSet> {
        let (schema, table) = request
            .table
            .split_once('.')
            .unwrap_or(("dbo", request.table.as_str()));
        let filter = request
            .where_clause
            .as_deref()
            .map(|value| format!(" WHERE {value}"))
            .unwrap_or_default();
        let order = if request.order_by.is_empty() {
            "(SELECT NULL)".into()
        } else {
            request
                .order_by
                .iter()
                .map(|(column, desc)| {
                    format!(
                        "{} {}",
                        quote_identifier(column),
                        if *desc { "DESC" } else { "ASC" }
                    )
                })
                .collect::<Vec<_>>()
                .join(",")
        };
        let sql = format!(
            "SELECT * FROM {}.{}{} ORDER BY {} OFFSET {} ROWS FETCH NEXT {} ROWS ONLY",
            quote_identifier(schema),
            quote_identifier(table),
            filter,
            order,
            request.offset,
            request.limit
        );
        Ok(row_to_result(self.first_rows(&sql).await?))
    }

    async fn count_rows(&self, table: &str, where_clause: Option<&str>) -> Result<u64> {
        let (schema, table) = table.split_once('.').unwrap_or(("dbo", table));
        let filter = where_clause
            .map(|value| format!(" WHERE {value}"))
            .unwrap_or_default();
        let sql = format!(
            "SELECT COUNT_BIG(*) AS row_count FROM {}.{}{}",
            quote_identifier(schema),
            quote_identifier(table),
            filter
        );
        let rows = self.first_rows(&sql).await?;
        Ok(rows
            .first()
            .and_then(|row| row.try_get::<i64, _>("row_count").ok().flatten())
            .unwrap_or(0)
            .max(0) as u64)
    }

    async fn cancel_running_query(&self) -> Result<()> {
        if !self.query_running.swap(false, Ordering::AcqRel) {
            anyhow::bail!("SQL Server has no running query to cancel");
        }
        let id = self.session_id.load(Ordering::Acquire);
        let sql = format!("KILL {id}");
        let started = Instant::now();
        let result = tokio::time::timeout(std::time::Duration::from_millis(800), async {
            let mut cancel_guard = self.cancel_client.lock().await;
            let cancel_client = cancel_guard
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("SQL Server management session is reconnecting"))?;
            cancel_client
                .execute(sql.as_str(), &[])
                .await
                .map_err(anyhow::Error::from)
        })
        .await;
        let cancellation = match result {
            Ok(result) => result
                .map(|_| ())
                .context("send SQL Server query cancellation"),
            Err(_) => Err(anyhow::anyhow!(
                "SQL Server cancellation request timed out after 800 ms"
            )),
        };
        if let Some(logger) = &self.logger {
            logger.record(
                &sql,
                started.elapsed().as_millis() as u64,
                0,
                cancellation.as_ref().err().map(ToString::to_string),
            );
        }

        let client = self.client.clone();
        let cancel_client = self.cancel_client.clone();
        let session_id_state = self.session_id.clone();
        let tds = self.tds.clone();
        let host = self.host.clone();
        let port = self.port;
        let tunnel = self._ssh_tunnel.clone();
        let logger = self.logger.clone();
        let mut client_guard = client.lock_owned().await;
        let mut cancel_guard = cancel_client.lock_owned().await;
        drop(client_guard.take());
        drop(cancel_guard.take());
        tokio::spawn(async move {
            let started = Instant::now();
            let reconnect = async {
                let (mut replacement, replacement_cancel) = tokio::try_join!(
                    connect_client(&tds, &host, port, tunnel.as_ref()),
                    connect_client(&tds, &host, port, tunnel.as_ref())
                )?;
                let new_session_id = session_id(&mut replacement).await?;
                *client_guard = Some(replacement);
                session_id_state.store(new_session_id, Ordering::Release);
                *cancel_guard = Some(replacement_cancel);
                Result::<()>::Ok(())
            }
            .await;
            if let (Err(error), Some(logger)) = (reconnect, logger) {
                logger.record(
                    "SQL Server session reconnect",
                    started.elapsed().as_millis() as u64,
                    0,
                    Some(error.to_string()),
                );
            }
        });
        cancellation?;
        Ok(())
    }
}

async fn session_id(client: &mut SqlServerClient) -> Result<i32> {
    client
        .query("SELECT @@SPID AS spid", &[])
        .await?
        .into_results()
        .await?
        .first()
        .and_then(|rows| rows.first())
        .and_then(|row| row.try_get::<i32, _>("spid").ok().flatten())
        .context("could not determine SQL Server session id")
}

async fn connect_client(
    tds: &Config,
    host: &str,
    port: u16,
    ssh_tunnel: Option<&Arc<super::ssh_tunnel::SshTunnel>>,
) -> Result<SqlServerClient> {
    let tcp = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        if let Some(tunnel) = ssh_tunnel {
            TcpStream::connect(tunnel.local_addr()).await
        } else {
            TcpStream::connect((host, port)).await
        }
    })
    .await
    .context("SQL Server connection timed out after 5 seconds")??;
    tcp.set_nodelay(true)?;
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        Client::connect(tds.clone(), tcp.compat_write()),
    )
    .await
    .context("SQL Server login timed out after 5 seconds")?
    .context("connect to SQL Server")
}

fn sql_literal(value: &str) -> String {
    format!("N'{}'", value.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::SqlServerDriver;
    use crate::{
        config::connection::ConnectionConfig,
        db::{DatabaseDriver, PageQueryRequest, value::DbValue},
    };

    #[tokio::test]
    #[ignore = "requires TABULA_TEST_SQLSERVER_URI pointing to a disposable SQL Server database"]
    async fn sqlserver_driver_live_connection_query_and_paging_smoke() {
        let uri = std::env::var("TABULA_TEST_SQLSERVER_URI")
            .expect("set TABULA_TEST_SQLSERVER_URI for this ignored integration test");
        let parsed_uri = url::Url::parse(&uri).expect("valid SQL Server URI");
        let password = parsed_uri.password().map(|password| {
            percent_encoding::percent_decode_str(password)
                .decode_utf8_lossy()
                .into_owned()
        });
        let config = ConnectionConfig::from_uri("SQL Server integration test", &uri)
            .expect("valid SQL Server connection configuration");
        let driver = SqlServerDriver::connect(&config, password.as_deref(), None)
            .await
            .expect("connect to SQL Server");
        let server = driver.ping().await.expect("ping SQL Server");
        assert!(!server.version.is_empty(), "SQL Server version is empty");

        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after Unix epoch")
            .as_nanos();
        let table = format!("tabula_it_{}_{}", std::process::id(), suffix);
        driver
            .execute_sql(&format!(
                "CREATE TABLE dbo.{table} (id INT NOT NULL PRIMARY KEY, payload NVARCHAR(80) NOT \
                 NULL); INSERT INTO dbo.{table} (id, payload) VALUES (1, N'alpha'), (2, N'beta')"
            ))
            .await
            .expect("create and seed SQL Server smoke table");

        let result = async {
            let tables = driver
                .list_tables(config.database.as_deref().unwrap_or("master"))
                .await?;
            anyhow::ensure!(
                tables.iter().any(|name| name == &format!("dbo.{table}")),
                "SQL Server table catalog omitted the smoke table"
            );
            let page = driver
                .query_page(PageQueryRequest {
                    table: format!("dbo.{table}"),
                    schema: None,
                    limit: 10,
                    offset: 0,
                    order_by: vec![("id".into(), false)],
                    where_clause: Some("payload = N'beta'".into()),
                })
                .await?;
            anyhow::ensure!(
                page.rows.len() == 1,
                "filtered SQL Server page returned wrong row count"
            );
            anyhow::ensure!(page.rows[0][0] == DbValue::Int(2));
            anyhow::ensure!(page.rows[0][1] == DbValue::Text("beta".into()));
            anyhow::ensure!(
                driver
                    .count_rows(&format!("dbo.{table}"), Some("payload = N'beta'"))
                    .await?
                    == 1
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        let cleanup = driver.execute_sql(&format!("DROP TABLE dbo.{table}")).await;
        result.expect("SQL Server table catalog and paging smoke test");
        cleanup.expect("drop SQL Server smoke table");
    }
}
