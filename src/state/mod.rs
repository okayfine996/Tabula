use std::{
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result};
use chrono::{Local, NaiveDateTime};
use parking_lot::Mutex;
use rusqlite::{Connection, params};

use crate::{
    ai::contains_credential,
    config::dirs::project_dirs,
    i18n::{tf, tr},
    local_file::ensure_folder,
    runtime::AppRuntime,
};

mod conversations;
pub(crate) use conversations::{SavedConversation, SavedTitle};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum QueryOutcome {
    Success(u64),
    Failed,
    Cancelled,
}

impl QueryOutcome {
    fn fields(self) -> (&'static str, u64) {
        match self {
            Self::Success(rows) => ("success", rows),
            Self::Failed => ("error", 0),
            Self::Cancelled => ("cancelled", 0),
        }
    }
}

/// A statement that has run.
#[derive(Clone, Debug)]
pub(crate) struct Ran {
    pub connection: String,
    pub database: String,
    pub sql: String,
    pub elapsed_ms: u64,
    pub outcome: QueryOutcome,
    /// Whether the agent ran it, and not the user.
    pub by_agent: bool,
}

const SENSITIVE: &str = "-- 语句可能含有凭据，未保存原文";

fn log_text(sql: &str, limit: usize) -> String {
    if sql.len() > limit {
        tf!(
            "-- SQL 超过日志上限 · {} 字节，未保留原文",
            "-- The SQL exceeds the log limit · {} bytes. Its text was not kept",
            sql.len()
        )
    } else if contains_credential(sql) {
        SENSITIVE.to_owned()
    } else {
        sql.to_owned()
    }
}

static HISTORY_DATABASE_INIT_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Clone)]
pub struct AppState {
    pub raw_log: Arc<Mutex<Vec<RawLogEntry>>>,
    pub raw_log_revision: Arc<AtomicU64>,
    history_revision: Arc<AtomicU64>,
    database: PathBuf,
}
#[derive(Debug, Clone)]
pub struct RawLogEntry {
    pub connection: String,
    pub sql: String,
    pub elapsed_ms: u64,
    pub rows: u64,
    pub status: String,
    pub detail: Option<String>,
}
#[derive(Clone)]
pub struct RawQueryLogger {
    entries: Arc<Mutex<Vec<RawLogEntry>>>,
    revision: Arc<AtomicU64>,
    connection: String,
}
impl RawQueryLogger {
    pub fn record(&self, sql: &str, elapsed_ms: u64, rows: u64, error: Option<String>) {
        let sql = log_text(sql, 64 * 1024);
        let sensitive = sql == SENSITIVE;
        let mut entries = self.entries.lock();
        entries.push(RawLogEntry {
            connection: self.connection.clone(),
            sql,
            elapsed_ms,
            rows,
            status: if error.is_some() { "error" } else { "success" }.into(),
            detail: error.map(|message| {
                if sensitive || contains_credential(&message) {
                    tr("已隐藏可能含凭据的错误信息").into()
                } else if message.len() > 8192 {
                    format!("{}…", &message[..message.floor_char_boundary(8192)])
                } else {
                    message
                }
            }),
        });
        if entries.len() > 200 {
            entries.remove(0);
        }
        self.revision.fetch_add(1, Ordering::Relaxed);
    }
}
/// The text for the history, which has no use for a dump.
fn bounded(sql: &str) -> String {
    const LIMIT: usize = 1024 * 1024;
    if sql.len() > LIMIT {
        log_text(sql, LIMIT)
    } else {
        sql.to_owned()
    }
}

#[derive(Debug, Clone)]
pub struct HistoryEntry {
    pub id: i64,
    pub connection: String,
    pub database: String,
    pub sql: String,
    pub elapsed_ms: u64,
    pub rows: u64,
    pub status: String,
    pub created_at: String,
    pub favorite: bool,
    pub by_agent: bool,
}
#[derive(Debug, Clone)]
pub struct SqlSnippet {
    pub name: String,
    pub sql: String,
    pub updated_at: String,
}
/// SQLite stores the time in UTC.
fn local_time(utc: &str) -> String {
    const FORMAT: &str = "%Y-%m-%d %H:%M:%S";
    NaiveDateTime::parse_from_str(utc, FORMAT).map_or_else(
        |_| utc.to_owned(),
        |time| {
            time.and_utc()
                .with_timezone(&Local)
                .format(FORMAT)
                .to_string()
        },
    )
}
fn history_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryEntry> {
    Ok(HistoryEntry {
        id: row.get(0)?,
        connection: row.get(1)?,
        sql: row.get(2)?,
        elapsed_ms: row.get::<_, i64>(3)? as u64,
        rows: row.get::<_, i64>(4)? as u64,
        status: row.get(5)?,
        created_at: local_time(&row.get::<_, String>(6)?),
        favorite: row.get::<_, i64>(7)? != 0,
        database: row.get(8)?,
        by_agent: row.get(9)?,
    })
}
impl Default for AppState {
    fn default() -> Self {
        let path = project_dirs()
            .map(|p| p.data_dir().join("history.sqlite"))
            .unwrap_or_else(|| PathBuf::from("history.sqlite"));
        Self {
            raw_log: Arc::new(Mutex::new(Vec::new())),
            raw_log_revision: Arc::new(AtomicU64::new(0)),
            history_revision: Arc::new(AtomicU64::new(0)),
            database: path,
        }
    }
}
impl AppState {
    /// With its own file, so that a test leaves the history of the user alone.
    #[cfg(test)]
    pub(crate) fn in_folder(folder: &std::path::Path) -> Self {
        Self {
            database: folder.join("history.sqlite"),
            ..Self::default()
        }
    }

    pub fn raw_query_logger(&self, connection: impl Into<String>) -> RawQueryLogger {
        RawQueryLogger {
            entries: self.raw_log.clone(),
            revision: self.raw_log_revision.clone(),
            connection: connection.into(),
        }
    }
    fn open_history_database(&self) -> Result<Connection> {
        let _guard = HISTORY_DATABASE_INIT_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock();
        if let Some(parent) = self.database.parent() {
            ensure_folder(parent).context("create history directory")?;
        }
        let connection = Connection::open(&self.database).context("open query history")?;
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS query_history(
                id INTEGER PRIMARY KEY,
                connection TEXT NOT NULL,
                sql TEXT NOT NULL,
                elapsed_ms INTEGER NOT NULL,
                row_count INTEGER NOT NULL,
                status TEXT NOT NULL,
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                database_name TEXT NOT NULL DEFAULT ''
            );",
        )?;
        let _ = connection.execute(
            "ALTER TABLE query_history ADD COLUMN favorite INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = connection.execute(
            "ALTER TABLE query_history ADD COLUMN database_name TEXT NOT NULL DEFAULT ''",
            [],
        );
        let _ = connection.execute(
            "ALTER TABLE query_history ADD COLUMN by_agent INTEGER NOT NULL DEFAULT 0",
            [],
        );
        connection.execute_batch(
            "CREATE INDEX IF NOT EXISTS history_created ON query_history(created_at DESC);",
        )?;
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS sql_snippets(
                name TEXT PRIMARY KEY,
                sql TEXT NOT NULL,
                updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );",
        )?;
        Ok(connection)
    }

    pub(crate) async fn record_query(
        &self,
        runtime: &AppRuntime,
        connection: &str,
        database: &str,
        sql: &str,
        elapsed_ms: u64,
        outcome: QueryOutcome,
    ) -> Result<()> {
        let state = self.clone();
        let ran = Ran {
            connection: connection.to_owned(),
            database: database.to_owned(),
            sql: bounded(sql),
            elapsed_ms,
            outcome,
            by_agent: false,
        };
        runtime.run_blocking(move || state.record(&ran)).await
    }

    /// Adds a statement to the history. This blocks. Details of an error are never written.
    pub(crate) fn record(&self, ran: &Ran) -> Result<()> {
        let (status, rows) = ran.outcome.fields();
        let sql = bounded(&ran.sql);
        let sql = if contains_credential(&sql) {
            SENSITIVE
        } else {
            &sql
        };
        let c = self.open_history_database()?;
        c.execute(
            "INSERT INTO \
             query_history(connection,sql,elapsed_ms,row_count,status,database_name,by_agent) \
             VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![
                ran.connection,
                sql,
                i64::try_from(ran.elapsed_ms)?,
                i64::try_from(rows)?,
                status,
                ran.database,
                ran.by_agent
            ],
        )?;
        self.history_revision.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Changes with every recorded query.
    pub(crate) fn history_revision(&self) -> u64 {
        self.history_revision.load(Ordering::Relaxed)
    }
    pub fn recent_raw_log(&self, limit: usize) -> Vec<RawLogEntry> {
        self.raw_log
            .lock()
            .iter()
            .rev()
            .take(limit)
            .cloned()
            .collect()
    }
    pub fn favorites(&self, limit: u32) -> Result<Vec<HistoryEntry>> {
        let c = self.open_history_database()?;
        let mut stmt = c.prepare(
            "SELECT id,connection,sql,elapsed_ms,row_count,status,created_at,favorite,\
             database_name,by_agent FROM query_history WHERE favorite=1 ORDER BY id DESC LIMIT ?1",
        )?;
        Ok(stmt
            .query_map([limit], history_entry)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }
    pub fn search_history(&self, query: &str, limit: u32) -> Result<Vec<HistoryEntry>> {
        let c = self.open_history_database()?;
        let mut stmt = c.prepare(
            "SELECT id,connection,sql,elapsed_ms,row_count,status,created_at,favorite,\
             database_name,by_agent FROM query_history WHERE ?1='' OR \
             instr(lower(sql),lower(?1))>0 OR instr(lower(connection),lower(?1))>0 OR \
             instr(lower(database_name),lower(?1))>0 ORDER BY id DESC LIMIT ?2",
        )?;
        Ok(stmt
            .query_map(params![query, limit], history_entry)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }
    pub fn set_favorite(&self, id: i64, favorite: bool) -> Result<()> {
        let c = self.open_history_database()?;
        c.execute(
            "UPDATE query_history SET favorite=?1 WHERE id=?2",
            params![favorite, id],
        )?;
        Ok(())
    }

    pub fn search_snippets(&self, query: &str, limit: u32) -> Result<Vec<SqlSnippet>> {
        let c = self.open_history_database()?;
        let mut stmt = c.prepare(
            "SELECT name,sql,updated_at FROM sql_snippets WHERE ?1='' OR \
             instr(lower(name),lower(?1))>0 OR instr(lower(sql),lower(?1))>0 ORDER BY name \
             COLLATE NOCASE LIMIT ?2",
        )?;
        Ok(stmt
            .query_map(params![query, limit], |row| {
                Ok(SqlSnippet {
                    name: row.get(0)?,
                    sql: row.get(1)?,
                    updated_at: local_time(&row.get::<_, String>(2)?),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn save_snippet(&self, name: &str, sql: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 120 {
            anyhow::bail!("Snippet name must contain 1–120 characters");
        }
        if sql.trim().is_empty() {
            anyhow::bail!("Snippet SQL cannot be empty");
        }
        let c = self.open_history_database()?;
        c.execute(
            "INSERT INTO sql_snippets(name,sql,updated_at) VALUES(?1,?2,CURRENT_TIMESTAMP) ON \
             CONFLICT(name) DO UPDATE SET sql=excluded.sql,updated_at=CURRENT_TIMESTAMP",
            params![name, sql],
        )?;
        Ok(())
    }

    pub fn delete_snippet(&self, name: &str) -> Result<()> {
        let c = self.open_history_database()?;
        c.execute("DELETE FROM sql_snippets WHERE name=?1", [name])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use chrono::{Local, NaiveDateTime};

    use super::{AppState, QueryOutcome, SENSITIVE};
    use crate::runtime::AppRuntime;

    #[test]
    fn test_should_hide_sensitive_text_in_both_logs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let state = AppState::in_folder(dir.path());
        let runtime = AppRuntime::new()?;
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let sql = "ALTER ROLE test PASSWORD 'local-fixture'";
        state
            .raw_query_logger("local")
            .record(sql, 1, 0, Some("local-fixture".into()));
        let entries = state.recent_raw_log(1);
        let entry = entries.first().unwrap();
        assert_eq!(entry.sql, SENSITIVE);
        assert!(!entry.detail.as_deref().unwrap().contains("local-fixture"));
        executor.block_on(state.record_query(
            &runtime,
            "local",
            "sample",
            sql,
            4,
            QueryOutcome::Failed,
        ))?;
        executor.block_on(state.record_query(
            &runtime,
            "local",
            "sample",
            "SELECT 3",
            7,
            QueryOutcome::Success(3),
        ))?;
        let stored = state.search_history("", 4)?;
        assert_eq!(stored.len(), 2);
        assert_eq!(stored[0].sql, "SELECT 3");
        assert_eq!(stored[0].rows, 3);
        assert_eq!(stored[1].sql, SENSITIVE);
        assert_eq!(stored[1].status, "error");
        assert_eq!(stored[1].database, "sample");
        assert_eq!(state.history_revision(), 2);
        let shown = NaiveDateTime::parse_from_str(&stored[0].created_at, "%Y-%m-%d %H:%M:%S")?;
        let age = Local::now().naive_local() - shown;
        assert!((-1..60).contains(&age.num_seconds()), "{age}");
        Ok(())
    }

    #[test]
    fn raw_logs_bound_oversized_payloads_without_returning_partial_sql() {
        let state = AppState::default();
        let log = state.raw_query_logger("local");
        log.record("SELECT 1", 0, 1, None);
        let sql = format!("UPDATE tbl SET secret='{}'", "敏感".repeat(12800));
        log.record(&sql, 1, 0, Some("😺错".repeat(5600)));
        let records = state.recent_raw_log(2);
        assert!(records.iter().any(|e| e.sql == "SELECT 1"));
        let large = records.iter().find(|e| e.detail.is_some()).unwrap();
        assert!(large.sql.starts_with("-- "));
        assert!(!large.sql.contains("secret") && !large.sql.contains("敏感"));
        assert!(large.detail.as_ref().unwrap().len() <= 8195);
    }
}
