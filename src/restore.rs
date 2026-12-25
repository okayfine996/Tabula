//! SQL dump scanning runs on a blocking worker. Safety checks and execution
//! use the same bounded, dialect-aware reader, including compound statements.
use std::{
    error::Error,
    fmt,
    fs::File,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, bail, ensure};
use tokio::{
    sync::{mpsc, watch},
    task::spawn_blocking,
};
use tokio_util::sync::CancellationToken;

use crate::{
    config::connection::DatabaseKind,
    db::{DatabaseDriver, sql_splitter},
    i18n::{tf, tr},
};

/// The user stopped the file. The statements before that have run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(tr("已停止执行 SQL 文件"))
    }
}

impl Error for Cancelled {}

const MAX_PENDING: usize = 64 * 1024 * 1024;
const MAX_GUNZIP_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const BATCH: usize = 64 * 1024;

/// Byte-counting reader wrapper preventing decompression bombs on `.sql.gz` inputs.
struct CappedReader<R: Read> {
    inner: R,
    remaining: u64,
}

impl<R: Read> CappedReader<R> {
    fn new(inner: R, limit: u64) -> Self {
        Self {
            inner,
            remaining: limit,
        }
    }
}

impl<R: Read> Read for CappedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.remaining == 0 {
            let mut probe = [0u8; 1];
            let extra = self.inner.read(&mut probe)?;
            if extra > 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    tr("解压后的 SQL 文件超出大小上限"),
                ));
            }
            return Ok(0);
        }
        let allowed = (buf.len() as u64).min(self.remaining) as usize;
        let read = self.inner.read(&mut buf[..allowed])?;
        self.remaining = self.remaining.saturating_sub(read as u64);
        Ok(read)
    }
}

#[expect(
    clippy::disallowed_types,
    reason = "Only called from blocking restore worker scan_dump to sniff gzip magic header"
)]
fn is_gzip_file(path: &Path) -> bool {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("gz"))
    {
        return true;
    }
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 2];
    file.read_exact(&mut magic).is_ok() && magic == [0x1f, 0x8b]
}

#[expect(
    clippy::disallowed_types,
    reason = "Only run on the blocking worker shared by restore and preflight; supports \
              std::io::BufRead"
)]
fn scan_dump(
    path: &Path,
    kind: &DatabaseKind,
    cancel: &CancellationToken,
    visit: impl FnMut(String) -> Result<bool>,
) -> Result<bool> {
    ensure!(path.metadata()?.is_file(), tr("请选择普通 SQL 文件"));
    let file = File::open(path).context(tr("无法打开 SQL 文件"))?;
    if is_gzip_file(path) {
        let decoder = flate2::read::MultiGzDecoder::new(file);
        let capped = CappedReader::new(decoder, MAX_GUNZIP_BYTES);
        scan(BufReader::new(capped), kind, cancel, MAX_PENDING, visit)
    } else {
        scan(BufReader::new(file), kind, cancel, MAX_PENDING, visit)
    }
}

fn scan(
    mut input: impl BufRead,
    kind: &DatabaseKind,
    cancel: &CancellationToken,
    limit: usize,
    mut visit: impl FnMut(String) -> Result<bool>,
) -> Result<bool> {
    let mut pending = Vec::new();
    let mut target = BATCH.min(limit);
    let mut first = true;
    loop {
        ensure!(!cancel.is_cancelled(), Cancelled);
        let remaining = limit.saturating_sub(pending.len()).saturating_add(1);
        let read = input
            .by_ref()
            .take(u64::try_from(remaining)?)
            .read_until(b';', &mut pending)?;
        ensure!(
            pending.len() <= limit,
            tf!(
                "未分隔的 SQL 超过 {} 字节，请拆分语句或缩小转储批次",
                "SQL without a separator exceeds {} bytes. Split the statement or use smaller \
                 dump batches",
                limit
            )
        );
        // Scan at delimiter boundaries, never part way through a UTF-8 scalar.
        // Doubling avoids quadratic rescans of quoted strings full of semicolons.
        if read != 0 && pending.len() < target {
            continue;
        }
        if first && pending.starts_with(b"\xef\xbb\xbf") {
            pending.drain(..3);
        }
        first = false;
        let text = std::str::from_utf8(&pending).context("SQL dump is not valid UTF-8")?;
        let (statements, consumed) = if read == 0 {
            (
                sql_splitter::split_sql_rest_with_kind(text, kind),
                pending.len(),
            )
        } else {
            sql_splitter::split_sql_prefix_with_kind(text, Some(kind))
        };
        for sql in statements {
            ensure!(!cancel.is_cancelled(), Cancelled);
            ensure!(
                !sql_splitter::is_batch_repeat(&sql, kind),
                tr("SQL 文件中的 GO 带有重复次数，请在 SQL 编辑器中执行该文件")
            );
            if visit(sql)? {
                return Ok(true);
            }
        }
        if read == 0 {
            return Ok(false);
        }
        ensure!(consumed <= pending.len(), tr("无法确定 SQL 语句边界"));
        pending.drain(..consumed);
        target = pending.len().saturating_mul(2).max(BATCH).min(limit);
    }
}

/// Return early when Safe Mode requires the user to review the dump.
pub fn file_contains_unsafe_statement(path: &Path, kind: &DatabaseKind) -> Result<bool> {
    scan_dump(path, kind, &CancellationToken::new(), |sql| {
        Ok(sql_splitter::is_unsafe_statement_with_kind(
            &sql,
            Some(kind),
        ))
    })
}

/// Read a SQL file incrementally and execute statements in source order.
pub async fn restore_sql_file(
    path: PathBuf,
    driver: Arc<dyn DatabaseDriver>,
    kind: DatabaseKind,
    progress: watch::Sender<u64>,
    cancel: CancellationToken,
    allow_unsafe: bool,
) -> Result<u64> {
    let (sender, mut receiver) = mpsc::channel::<String>(2);
    let scan_kind = kind.clone();
    let scan_stop = cancel.child_token();
    let reader_cancel = scan_stop.clone();
    let reader_task = spawn_blocking(move || {
        scan_dump(&path, &scan_kind, &reader_cancel, |sql| {
            Ok(sender.blocking_send(sql).is_err())
        })
    });
    let result = execute(
        &mut receiver,
        driver.as_ref(),
        &kind,
        progress,
        &cancel,
        allow_unsafe,
    )
    .await;
    // Wake a blocked sender on every early exit. Always join the reader so
    // a failed restore never leaves an open input file or a parked thread.
    scan_stop.cancel();
    drop(receiver);
    let read_result = reader_task
        .await
        .context("SQL restore reader task failed")?;
    let executed = result?;
    read_result?;
    ensure!(!cancel.is_cancelled(), Cancelled);
    Ok(executed)
}

async fn execute(
    receiver: &mut mpsc::Receiver<String>,
    driver: &dyn DatabaseDriver,
    kind: &DatabaseKind,
    progress: watch::Sender<u64>,
    cancel: &CancellationToken,
    allow_unsafe: bool,
) -> Result<u64> {
    let mut executed = 0_u64;
    loop {
        let statement = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!(Cancelled),
            statement = receiver.recv() => match statement {
                Some(statement) => statement,
                None => return Ok(executed),
            },
        };
        if !allow_unsafe && sql_splitter::is_unsafe_statement_with_kind(&statement, Some(kind)) {
            bail!(
                "{}",
                tr("安全模式拦截了可能破坏数据的语句，请核对文件后再确认执行")
            );
        }
        let execution = tokio::select! {
            result = driver.execute_sql(&statement) => result,
            _ = cancel.cancelled() => {
                driver.cancel_running_query().await.context("could not cancel the active SQL restore statement")?;
                bail!(Cancelled);
            },
        };
        let number = executed
            .checked_add(1)
            .context(tr("恢复语句计数超出范围"))?;
        execution.with_context(|| tf!("第 {number} 条语句失败", "Statement {number} failed"))?;
        executed = number;
        progress.send_replace(executed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_limit_unterminated_input_and_keep_utf8_and_semicolons() -> Result<()> {
        let token = CancellationToken::new();
        let kind = DatabaseKind::Sqlite;
        let sql = "\u{feff}SELECT '林;溪';\nSELECT 2";
        let mut found = Vec::new();
        scan(sql.as_bytes(), &kind, &token, 40, |sql| {
            found.push(sql);
            Ok(false)
        })?;
        assert_eq!(found, ["SELECT '林;溪'", "SELECT 2"]);
        assert!(scan(b"no terminator".as_slice(), &kind, &token, 8, |_| Ok(false)).is_err());
        assert!(
            scan(b"select '\xff'".as_slice(), &kind, &token, 32, |_| Ok(
                false
            ))
            .is_err()
        );
        token.cancel();
        assert!(scan(sql.as_bytes(), &kind, &token, 40, |_| Ok(false)).is_err());
        Ok(())
    }

    #[test]
    fn test_should_keep_postgres_function_body_across_chunks() -> Result<()> {
        let sql = format!(
            "CREATE FUNCTION f() RETURNS TEXT AS $$ SELECT '{}' $$ LANGUAGE SQL; SELECT 2;",
            "中;".repeat(26000)
        );
        let mut count = 0;
        scan(
            sql.as_bytes(),
            &DatabaseKind::Postgres,
            &CancellationToken::new(),
            MAX_PENDING,
            |_| {
                count += 1;
                Ok(false)
            },
        )?;
        assert_eq!(count, 2);
        Ok(())
    }
    use crate::{
        db::{DatabaseDriver, PageQueryRequest},
        engine::sqlite::driver::SqliteDriver,
    };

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
            file_contains_unsafe_statement(dump.path(), &DatabaseKind::Sqlite)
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

    #[test]
    fn test_should_stream_gzip_sql_and_reject_decompression_over_limit() {
        use std::io::Write;
        let payload = b"INSERT INTO items VALUES (1); DROP TABLE items;";
        let mut dump = tempfile::Builder::new()
            .suffix(".sql.gz")
            .tempfile()
            .expect("temp gzip dump");
        {
            let mut encoder =
                flate2::write::GzEncoder::new(dump.as_file_mut(), flate2::Compression::fast());
            encoder.write_all(payload).expect("compress sql");
            encoder.finish().expect("finish gzip stream");
        }
        assert!(
            file_contains_unsafe_statement(dump.path(), &DatabaseKind::Sqlite)
                .expect("scan gzip dump")
        );

        let mut limited = CappedReader::new(std::io::Cursor::new(vec![b'a'; 32]), 16);
        let mut buf = Vec::new();
        assert!(limited.read_to_end(&mut buf).is_err());
    }
}
