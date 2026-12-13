use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

static HISTORY_DATABASE_INIT_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Clone)]
pub struct AppState {
    pub raw_log: Arc<Mutex<Vec<RawLogEntry>>>,
    pub raw_log_revision: Arc<AtomicU64>,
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
        let mut entries = self.entries.lock().unwrap();
        entries.push(RawLogEntry {
            connection: self.connection.clone(),
            sql: sql.to_owned(),
            elapsed_ms,
            rows,
            status: if error.is_some() { "error" } else { "success" }.into(),
            detail: error,
        });
        if entries.len() > 200 {
            entries.remove(0);
        }
        self.revision.fetch_add(1, Ordering::Relaxed);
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
}
#[derive(Debug, Clone)]
pub struct SqlSnippet {
    pub name: String,
    pub sql: String,
    pub updated_at: String,
}
fn history_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryEntry> {
    Ok(HistoryEntry {
        id: row.get(0)?,
        connection: row.get(1)?,
        sql: row.get(2)?,
        elapsed_ms: row.get::<_, i64>(3)? as u64,
        rows: row.get::<_, i64>(4)? as u64,
        status: row.get(5)?,
        created_at: row.get(6)?,
        favorite: row.get::<_, i64>(7)? != 0,
        database: row.get(8)?,
    })
}
impl Default for AppState {
    fn default() -> Self {
        let path = directories::ProjectDirs::from("dev", "Tabula", "Tabula")
            .map(|p| p.data_dir().join("history.sqlite"))
            .unwrap_or_else(|| PathBuf::from("history.sqlite"));
        Self {
            raw_log: Arc::new(Mutex::new(Vec::new())),
            raw_log_revision: Arc::new(AtomicU64::new(0)),
            database: path,
        }
    }
}
impl AppState {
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
            .lock()
            .unwrap();
        if let Some(parent) = self.database.parent() {
            std::fs::create_dir_all(parent).context("create history directory")?;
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

    pub async fn record_query_with_database_async(
        &self,
        runtime: &crate::runtime::AppRuntime,
        connection: &str,
        database: &str,
        sql: &str,
        elapsed_ms: u64,
        rows: u64,
        status: &str,
    ) -> Result<()> {
        self.record_query_detail_with_database_async(
            runtime, connection, database, sql, elapsed_ms, rows, status, None,
        )
        .await
    }

    pub async fn record_query_detail_with_database_async(
        &self,
        runtime: &crate::runtime::AppRuntime,
        connection: &str,
        database: &str,
        sql: &str,
        elapsed_ms: u64,
        rows: u64,
        status: &str,
        detail: Option<&str>,
    ) -> Result<()> {
        let state = self.clone();
        let connection = connection.to_owned();
        let database = database.to_owned();
        let sql = sql.to_owned();
        let status = status.to_owned();
        let detail = detail.map(str::to_owned);
        runtime
            .run_blocking(move || {
                state.record_query_detail(
                    &connection,
                    &database,
                    &sql,
                    elapsed_ms,
                    rows,
                    &status,
                    detail.as_deref(),
                )
            })
            .await
    }

    pub fn record_query_detail(
        &self,
        connection: &str,
        database: &str,
        sql: &str,
        elapsed_ms: u64,
        rows: u64,
        status: &str,
        _detail: Option<&str>,
    ) -> Result<()> {
        let c = self.open_history_database()?;
        c.execute("INSERT INTO query_history(connection,sql,elapsed_ms,row_count,status,database_name) VALUES(?1,?2,?3,?4,?5,?6)",params![connection,sql,elapsed_ms as i64,rows as i64,status,database])?;
        Ok(())
    }
    pub fn recent_raw_log(&self, limit: usize) -> Vec<RawLogEntry> {
        self.raw_log
            .lock()
            .unwrap()
            .iter()
            .rev()
            .take(limit)
            .cloned()
            .collect()
    }
    pub fn favorites(&self, limit: u32) -> Result<Vec<HistoryEntry>> {
        let c = self.open_history_database()?;
        let mut stmt = c.prepare("SELECT id,connection,sql,elapsed_ms,row_count,status,created_at,favorite,database_name FROM query_history WHERE favorite=1 ORDER BY id DESC LIMIT ?1")?;
        Ok(stmt
            .query_map([limit], history_entry)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }
    pub fn search_history(&self, query: &str, limit: u32) -> Result<Vec<HistoryEntry>> {
        let c = self.open_history_database()?;
        let mut stmt = c.prepare("SELECT id,connection,sql,elapsed_ms,row_count,status,created_at,favorite,database_name FROM query_history WHERE ?1='' OR instr(lower(sql),lower(?1))>0 OR instr(lower(connection),lower(?1))>0 OR instr(lower(database_name),lower(?1))>0 ORDER BY id DESC LIMIT ?2")?;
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
            "SELECT name,sql,updated_at FROM sql_snippets WHERE ?1='' OR instr(lower(name),lower(?1))>0 OR instr(lower(sql),lower(?1))>0 ORDER BY name COLLATE NOCASE LIMIT ?2",
        )?;
        Ok(stmt
            .query_map(params![query, limit], |row| {
                Ok(SqlSnippet {
                    name: row.get(0)?,
                    sql: row.get(1)?,
                    updated_at: row.get(2)?,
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
            "INSERT INTO sql_snippets(name,sql,updated_at) VALUES(?1,?2,CURRENT_TIMESTAMP) ON CONFLICT(name) DO UPDATE SET sql=excluded.sql,updated_at=CURRENT_TIMESTAMP",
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
