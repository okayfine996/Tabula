//! Runs one statement that writes, in a session that ends with it.
use std::{sync::atomic::AtomicU64, time::Duration};

use sqlx::{AssertSqlSafe, Executor};
use tokio::time::timeout;

use super::{console::Console, *};
use crate::{
    db::writing::{Decision, Write, Written},
    error_text::error_text,
};

/// How long to wait for a sign of life after an error.
const ALIVE_WAIT: Duration = Duration::from_secs(5);
/// "Some non-transactional changed tables couldn't be rolled back".
const NOT_ROLLED_BACK: u16 = 1196;

impl NetworkDriver {
    pub(super) async fn write_in_own_session(
        &self,
        write: &Write,
        decision: Decision,
    ) -> Result<Written> {
        let mut console = self.open_console().await?;
        let active = match self {
            Self::Postgres(_, active, _) | Self::Mysql(_, active, _) => active,
        };
        let started = std::time::Instant::now();
        let result = console.write(write, decision, active).await;
        active.store(0, Ordering::SeqCst);
        let (rows, error) = match &result {
            Ok(Written::Committed { affected }) => (*affected, None),
            Ok(Written::RolledBack { .. }) => (0, Some("ROLLBACK".to_owned())),
            Ok(Written::Unknown { error }) => (0, Some(error.clone())),
            Err(error) => (0, Some(format!("{error:#}"))),
        };
        self.log_query(&write.sql, started, rows, error);
        result
    }
}

impl Console {
    /// `active` names the session only while the statement runs, so that a request to stop it
    /// cannot meet the COMMIT.
    async fn write(
        &mut self,
        write: &Write,
        mut decision: Decision,
        active: &AtomicU64,
    ) -> Result<Written> {
        let (begin, id) = match self {
            Self::Postgres(_, id) => ("BEGIN", *id),
            Self::Mysql(_, id) => ("START TRANSACTION", *id),
        };
        if write.transaction {
            self.command(begin).await?;
        } else if matches!(self, Self::Mysql(..)) {
            // The server or the first SQL of the connection may have turned it off.
            self.command("SET autocommit = 1").await?;
        }
        decision.ensure_wanted()?;
        active.store(id, Ordering::SeqCst);
        let ran = self.run(&write.sql).await;
        active.store(0, Ordering::SeqCst);
        if !write.transaction {
            return match ran {
                Ok(affected) => Ok(Written::Committed { affected }),
                Err(error) => self.failed_or_unknown(error).await,
            };
        }
        let affected = match ran {
            Ok(affected) => affected,
            Err(error) => {
                // A lost connection rolls back, too.
                let _ = self.command("ROLLBACK").await;
                return Err(error);
            }
        };
        if !decision.wait(affected).await {
            return Ok(Written::RolledBack {
                complete: self.roll_back().await,
            });
        }
        match self.command("COMMIT").await {
            Ok(()) => Ok(Written::Committed { affected }),
            Err(error) => self.failed_or_unknown(error).await,
        }
    }

    /// A session that still answers has refused the statement. Otherwise nobody can tell.
    async fn failed_or_unknown(&mut self, error: anyhow::Error) -> Result<Written> {
        let alive = timeout(ALIVE_WAIT, self.command("SELECT 1")).await;
        if matches!(alive, Ok(Ok(()))) {
            return Err(error);
        }
        Ok(Written::Unknown {
            error: error_text(&error),
        })
    }

    /// Returns whether the server has undone everything.
    async fn roll_back(&mut self) -> bool {
        if self.command("ROLLBACK").await.is_err() {
            // The server rolls back when the session ends.
            return true;
        }
        let Self::Mysql(conn, _) = self else {
            return true;
        };
        // MySQL does not prepare this statement, so it goes as plain text.
        let warnings = (&mut **conn).fetch_all("SHOW WARNINGS").await;
        warnings.is_ok_and(|rows| {
            rows.iter().all(|row| {
                let code = row.try_get_unchecked::<u16, _>("Code");
                code.is_ok_and(|code| code != NOT_ROLLED_BACK)
            })
        })
    }

    async fn command(&mut self, sql: &'static str) -> Result<()> {
        match self {
            Self::Postgres(conn, _) => {
                (&mut **conn).execute(sql).await?;
            }
            Self::Mysql(conn, _) => {
                (&mut **conn).execute(sql).await?;
            }
        }
        Ok(())
    }

    /// The server prepares the text, so it refuses a second statement in it.
    async fn run(&mut self, sql: &str) -> Result<u64> {
        let command = AssertSqlSafe(sql);
        Ok(match self {
            Self::Postgres(conn, _) => sqlx::query(command)
                .execute(&mut **conn)
                .await
                .context(tr("PostgreSQL 执行失败"))?
                .rows_affected(),
            Self::Mysql(conn, _) => sqlx::query(command)
                .execute(&mut **conn)
                .await
                .context(tr("MySQL 执行失败"))?
                .rows_affected(),
        })
    }
}
