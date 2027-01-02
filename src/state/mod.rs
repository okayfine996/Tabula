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
use rusqlite::{Connection, OptionalExtension, params};

use crate::{
    ai::contains_credential,
    config::dirs::project_dirs,
    i18n::{tf, tr},
    local_file::ensure_folder,
    runtime::AppRuntime,
};

mod conversations;
pub(crate) use conversations::{ConversationTarget, SavedConversation, SavedTitle, SavedTitles};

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedQuery {
    pub id: i64,
    pub connection_id: String,
    pub database_name: String,
    pub name: String,
    pub sql: String,
    pub updated_at: String,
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
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS saved_queries(
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                connection_id TEXT NOT NULL,
                database_name TEXT NOT NULL DEFAULT '',
                name TEXT NOT NULL,
                sql TEXT NOT NULL,
                updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                UNIQUE(connection_id, database_name, name)
            );
            CREATE INDEX IF NOT EXISTS saved_queries_scope
                ON saved_queries(connection_id, database_name, name COLLATE NOCASE);",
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

    /// List local context choices without loading the SQL bodies. This blocks.
    pub(crate) fn snippet_names(&self) -> Result<Vec<String>> {
        let db = self.open_history_database()?;
        let mut query = db.prepare(
            "SELECT name FROM sql_snippets WHERE length(CAST(name AS BLOB)) BETWEEN 1 AND 480 \
             ORDER BY name COLLATE NOCASE LIMIT 200",
        )?;
        Ok(query
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Read one complete, bounded snippet at selection time. This blocks.
    pub(crate) fn referenced_snippet(
        &self,
        name: &str,
        max_bytes: usize,
    ) -> Result<Option<String>> {
        let db = self.open_history_database()?;
        Ok(db
            .query_row(
                "SELECT sql FROM sql_snippets WHERE name=?1 AND length(CAST(sql AS BLOB)) BETWEEN \
                 1 AND ?2",
                params![name, i64::try_from(max_bytes)?],
                |row| row.get(0),
            )
            .optional()?)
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

    pub fn list_saved_queries(
        &self,
        connection_id: &str,
        database_name: &str,
    ) -> Result<Vec<SavedQuery>> {
        let c = self.open_history_database()?;
        let mut stmt = c.prepare(
            "SELECT id,connection_id,database_name,name,sql,updated_at
             FROM saved_queries
             WHERE connection_id=?1 AND database_name=?2
             ORDER BY name COLLATE NOCASE",
        )?;
        Ok(stmt
            .query_map(params![connection_id, database_name], saved_query_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn save_query(
        &self,
        id: Option<i64>,
        connection_id: &str,
        database_name: &str,
        name: &str,
        sql: &str,
    ) -> Result<SavedQuery> {
        let name = validate_saved_query_name(name)?;
        validate_saved_query_sql(sql)?;
        let c = self.open_history_database()?;
        let target_id = if let Some(id) = id {
            let changed = c
                .execute(
                    "UPDATE saved_queries SET name=?1,sql=?2,updated_at=CURRENT_TIMESTAMP WHERE \
                     id=?3",
                    params![name, sql, id],
                )
                .map_err(map_saved_query_error)?;
            anyhow::ensure!(changed > 0, tr("未找到已保存查询"));
            id
        } else {
            c.execute(
                "INSERT INTO saved_queries(connection_id,database_name,name,sql,updated_at)
                 VALUES(?1,?2,?3,?4,CURRENT_TIMESTAMP)",
                params![connection_id, database_name, name, sql],
            )
            .map_err(map_saved_query_error)?;
            c.last_insert_rowid()
        };
        let saved = c.query_row(
            "SELECT id,connection_id,database_name,name,sql,updated_at
             FROM saved_queries WHERE id=?1",
            [target_id],
            saved_query_row,
        )?;
        self.history_revision.fetch_add(1, Ordering::Relaxed);
        Ok(saved)
    }

    pub fn rename_saved_query(&self, id: i64, name: &str) -> Result<SavedQuery> {
        let name = validate_saved_query_name(name)?;
        let c = self.open_history_database()?;
        let changed = c
            .execute(
                "UPDATE saved_queries SET name=?1,updated_at=CURRENT_TIMESTAMP WHERE id=?2",
                params![name, id],
            )
            .map_err(map_saved_query_error)?;
        anyhow::ensure!(changed > 0, tr("未找到已保存查询"));
        let saved = c.query_row(
            "SELECT id,connection_id,database_name,name,sql,updated_at
             FROM saved_queries WHERE id=?1",
            [id],
            saved_query_row,
        )?;
        self.history_revision.fetch_add(1, Ordering::Relaxed);
        Ok(saved)
    }

    pub fn delete_saved_query(&self, id: i64) -> Result<()> {
        let c = self.open_history_database()?;
        c.execute("DELETE FROM saved_queries WHERE id=?1", [id])?;
        self.history_revision.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

fn validate_saved_query_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 120 {
        anyhow::bail!(tr("查询名称需为 1–120 个字符"));
    }
    if name.chars().any(|c| c == '\0' || c.is_control()) {
        anyhow::bail!(tr("查询名称不能包含控制字符"));
    }
    Ok(name)
}

fn validate_saved_query_sql(sql: &str) -> Result<()> {
    if sql.contains('\0') {
        anyhow::bail!(tr("查询 SQL 不能包含空字符"));
    }
    if sql.len() > 1024 * 1024 {
        anyhow::bail!(tr("查询 SQL 超过大小上限"));
    }
    Ok(())
}

fn map_saved_query_error(error: rusqlite::Error) -> anyhow::Error {
    if matches!(
        error,
        rusqlite::Error::SqliteFailure(err, _)
            if err.code == rusqlite::ErrorCode::ConstraintViolation
    ) {
        anyhow::anyhow!(tr("已存在同名查询，请换一个名称"))
    } else {
        error.into()
    }
}

fn saved_query_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SavedQuery> {
    Ok(SavedQuery {
        id: row.get(0)?,
        connection_id: row.get(1)?,
        database_name: row.get(2)?,
        name: row.get(3)?,
        sql: row.get(4)?,
        updated_at: local_time(&row.get::<_, String>(5)?),
    })
}

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use chrono::{Local, NaiveDateTime};

    use super::{AppState, QueryOutcome, SENSITIVE};
    use crate::runtime::AppRuntime;

    #[test]
    fn test_should_read_only_the_selected_bounded_snippet_for_a_reference() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let state = AppState::in_folder(dir.path());
        let sql = "SELECT '城市'";
        state.save_snippet("Report", sql)?;
        state.save_snippet("Unrelated", "SELECT 1")?;
        assert_eq!(state.snippet_names()?, ["Report", "Unrelated"]);
        assert_eq!(
            state.referenced_snippet("Report", sql.len())?.as_deref(),
            Some(sql)
        );
        assert!(state.referenced_snippet("Report", sql.len() - 1)?.is_none());
        state.delete_snippet("Report")?;
        assert!(state.referenced_snippet("Report", sql.len())?.is_none());
        Ok(())
    }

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

    #[test]
    fn saved_queries_persist_and_isolate_by_connection_and_database() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let state = AppState::in_folder(dir.path());
        let first = state.save_query(None, "conn-a", "shop", "月度统计", "SELECT 1;")?;
        let other_db = state.save_query(None, "conn-a", "archive", "月度统计", "SELECT 2;")?;
        let other_conn = state.save_query(None, "conn-b", "shop", "月度统计", "SELECT 3;")?;
        assert_ne!(first.id, other_db.id);
        assert_ne!(first.id, other_conn.id);
        assert!(
            state
                .save_query(None, "conn-a", "shop", "月度统计", "SELECT 4;")
                .is_err()
        );
        let updated =
            state.save_query(Some(first.id), "conn-a", "shop", "月度统计", "SELECT 10;")?;
        assert_eq!(updated.sql, "SELECT 10;");
        let renamed = state.rename_saved_query(first.id, "城市汇总")?;
        assert_eq!(renamed.name, "城市汇总");

        let reopened = AppState::in_folder(dir.path());
        let shop = reopened.list_saved_queries("conn-a", "shop")?;
        assert_eq!(shop.len(), 1);
        assert_eq!(shop[0].name, "城市汇总");
        assert_eq!(shop[0].sql, "SELECT 10;");
        assert_eq!(reopened.list_saved_queries("conn-a", "archive")?.len(), 1);
        assert_eq!(reopened.list_saved_queries("conn-b", "shop")?.len(), 1);

        reopened.delete_saved_query(first.id)?;
        assert!(reopened.list_saved_queries("conn-a", "shop")?.is_empty());
        assert_eq!(reopened.list_saved_queries("conn-a", "archive")?.len(), 1);
        Ok(())
    }
}
