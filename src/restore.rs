use crate::config::connection::DatabaseKind;
use crate::db::{DatabaseDriver, sql_splitter};
use anyhow::{Context, Result};
use std::{
    fs::File,
    io::{BufRead, BufReader},
    path::PathBuf,
    sync::Arc,
};

/// Scan a SQL dump without executing it and report whether it contains an
/// operation that Safe Mode requires the user to confirm.
pub fn file_contains_unsafe_statement(path: &PathBuf, kind: &DatabaseKind) -> Result<bool> {
    let file = File::open(path).with_context(|| format!("Could not open {}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut chunk = Vec::new();
    let mut pending = String::new();
    loop {
        chunk.clear();
        let size = reader.read_until(b';', &mut chunk)?;
        if size == 0 {
            break;
        }
        pending.push_str(std::str::from_utf8(&chunk).context("SQL dump is not valid UTF-8")?);
        let (statements, consumed) = sql_splitter::split_sql_prefix_with_kind(&pending, Some(kind));
        if statements
            .iter()
            .any(|statement| sql_splitter::is_unsafe_statement_with_kind(statement, Some(kind)))
        {
            return Ok(true);
        }
        if consumed > 0 {
            pending.drain(..consumed);
        }
    }
    Ok(sql_splitter::split_sql_with_kind(&pending, Some(kind))
        .iter()
        .any(|statement| sql_splitter::is_unsafe_statement_with_kind(statement, Some(kind))))
}

/// Read a SQL file incrementally and execute statements in source order.
pub async fn restore_sql_file(
    path: PathBuf,
    driver: Arc<dyn DatabaseDriver>,
    kind: DatabaseKind,
    progress: tokio::sync::watch::Sender<u64>,
    cancel: tokio_util::sync::CancellationToken,
    allow_unsafe: bool,
) -> Result<u64> {
    let (sender, mut receiver) = tokio::sync::mpsc::channel::<String>(32);
    let scan_kind = kind.clone();
    let reader_task = tokio::task::spawn_blocking(move || -> Result<()> {
        let file =
            File::open(&path).with_context(|| format!("Could not open {}", path.display()))?;
        let mut reader = BufReader::new(file);
        let mut chunk = Vec::new();
        let mut pending = String::new();
        loop {
            chunk.clear();
            let size = reader.read_until(b';', &mut chunk)?;
            if size == 0 {
                break;
            }
            pending.push_str(std::str::from_utf8(&chunk).context("SQL dump is not valid UTF-8")?);
            let (statements, consumed) =
                sql_splitter::split_sql_prefix_with_kind(&pending, Some(&scan_kind));
            if consumed > 0 {
                for statement in statements {
                    sender
                        .blocking_send(statement)
                        .context("SQL restore executor stopped")?;
                }
                pending.drain(..consumed);
            }
        }
        for statement in sql_splitter::split_sql_with_kind(&pending, Some(&scan_kind)) {
            sender
                .blocking_send(statement)
                .context("SQL restore executor stopped")?;
        }
        Ok(())
    });

    let mut executed = 0_u64;
    loop {
        let statement = tokio::select! {
            _ = cancel.cancelled() => anyhow::bail!("SQL restore cancelled"),
            statement = receiver.recv() => match statement {
                Some(statement) => statement,
                None => break,
            },
        };
        if !allow_unsafe && sql_splitter::is_unsafe_statement_with_kind(&statement, Some(&kind)) {
            anyhow::bail!(
                "Safe Mode blocked a potentially destructive statement; review the dump and explicitly confirm restore"
            );
        }
        let execution = tokio::select! {
            result = driver.execute_sql(&statement) => result,
            _ = cancel.cancelled() => {
                driver
                    .cancel_running_query()
                    .await
                    .context("could not cancel the active SQL restore statement")?;
                anyhow::bail!("SQL restore cancelled");
            },
        };
        execution.with_context(|| format!("SQL restore failed at statement {}", executed + 1))?;
        executed += 1;
        progress.send_replace(executed);
    }
    reader_task
        .await
        .context("SQL restore reader task failed")??;
    Ok(executed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{DatabaseDriver, PageQueryRequest, sqlite::SqliteDriver};

    #[tokio::test]
    async fn restore_streams_statements_and_counts_progress() {
        let driver: Arc<dyn DatabaseDriver> =
            Arc::new(SqliteDriver::open(":memory:").expect("open in-memory SQLite database"));
        driver
            .execute_sql("CREATE TABLE items (id INTEGER PRIMARY KEY, value TEXT NOT NULL)")
            .await
            .expect("create restore target");
        let mut dump = tempfile::Builder::new()
            .suffix(".sql")
            .tempfile()
            .expect("temporary SQL dump");
        use std::io::Write;
        dump.write_all(
            b"INSERT INTO items VALUES (1, 'semi;colon'); -- a comment with ;\nINSERT INTO items VALUES (2, 'second');",
        )
        .expect("write SQL dump");

        let (progress, mut progress_rx) = tokio::sync::watch::channel(0);
        let executed = restore_sql_file(
            dump.path().to_path_buf(),
            driver.clone(),
            DatabaseKind::Sqlite,
            progress,
            tokio_util::sync::CancellationToken::new(),
            false,
        )
        .await
        .expect("restore SQL dump");
        assert_eq!(executed, 2);
        assert_eq!(*progress_rx.borrow_and_update(), 2);
        let page = driver
            .query_page(PageQueryRequest {
                table: "items".into(),
                schema: None,
                limit: 10,
                offset: 0,
                order_by: vec![("id".into(), false)],
                where_clause: None,
            })
            .await
            .expect("read restored rows");
        assert_eq!(page.rows.len(), 2);
        assert_eq!(
            page.rows[0][1],
            crate::db::value::DbValue::Text("semi;colon".into())
        );
    }

    #[tokio::test]
    async fn safe_mode_stops_before_executing_an_unsafe_statement() {
        let driver: Arc<dyn DatabaseDriver> =
            Arc::new(SqliteDriver::open(":memory:").expect("open in-memory SQLite database"));
        driver
            .execute_sql("CREATE TABLE items (id INTEGER PRIMARY KEY)")
            .await
            .expect("create restore target");
        let mut dump = tempfile::Builder::new()
            .suffix(".sql")
            .tempfile()
            .expect("temporary SQL dump");
        use std::io::Write;
        dump.write_all(b"INSERT INTO items VALUES (1); DROP TABLE items;")
            .expect("write unsafe SQL dump");
        assert!(
            file_contains_unsafe_statement(&dump.path().to_path_buf(), &DatabaseKind::Sqlite)
                .expect("scan dump for unsafe statements")
        );

        let (progress, mut progress_rx) = tokio::sync::watch::channel(0);
        let result = restore_sql_file(
            dump.path().to_path_buf(),
            driver.clone(),
            DatabaseKind::Sqlite,
            progress,
            tokio_util::sync::CancellationToken::new(),
            false,
        )
        .await;
        assert!(result.is_err());
        assert_eq!(*progress_rx.borrow_and_update(), 1);
        assert_eq!(
            driver
                .count_rows("items", None)
                .await
                .expect("count target"),
            1
        );
    }
}
