//! Consistent SQLite copies, including committed pages in the WAL.
//! Both backup and restore publish a fresh, checked database file.
use std::{path::Path, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{
    Connection, OpenFlags,
    backup::{Backup, StepResult},
};
use tokio_util::sync::CancellationToken;

use crate::i18n::{tf, tr};

#[expect(
    clippy::disallowed_types,
    reason = "Validate the SQLite header on the blocking database worker before opening the file"
)]
pub fn restore(source: &Path, destination: &Path, cancel: &CancellationToken) -> Result<u64> {
    use std::io::Read;
    let mut magic = [0u8; 16];
    let mut file = std::fs::File::open(source)?;
    file.read_exact(&mut magic)
        .context(tr("文件不是有效的 SQLite 备份"))?;
    ensure!(&magic == b"SQLite format 3\0", tr("请选择 SQLite 3 文件"));
    let input = Connection::open_with_flags(
        source,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    save(&input, destination, cancel)
}
pub(super) fn save(
    source: &Connection,
    destination: &Path,
    cancel: &CancellationToken,
) -> Result<u64> {
    ensure!(source.is_autocommit(), tr("请先提交或回滚当前事务"));
    ensure!(
        !destination.try_exists()?,
        tr("目标文件已存在，请选择新文件，原库不会被覆盖")
    );
    let dir = destination.parent().context(tr("请选择目标文件夹"))?;
    let staging = tempfile::Builder::new()
        .prefix(".tabula-")
        .suffix(".sqlite")
        .tempfile_in(dir)?;
    let mut output = Connection::open_with_flags(
        staging.path(),
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    output.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL;")?;
    {
        let backup = Backup::new(source, &mut output)?;
        let mut retries = 0;
        loop {
            ensure!(!cancel.is_cancelled(), tr("已取消快照"));
            match backup.step(256)? {
                StepResult::Done => break,
                StepResult::More => {
                    retries = 0;
                    std::thread::yield_now()
                }
                StepResult::Locked | StepResult::Busy if retries < 50 => {
                    retries += 1;
                    std::thread::sleep(Duration::from_millis(60));
                }
                _ => bail!(tr("数据库被占用，请稍后重新备份")),
            }
        }
    }
    ensure!(!cancel.is_cancelled(), tr("已取消快照"));
    let check = output.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))?;
    ensure!(
        check == "ok",
        tf!(
            "SQLite 快照校验失败 · {check}",
            "SQLite snapshot check failed · {check}"
        )
    );
    // A backup must remain usable when copied as one file.
    let mode: String = output.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))?;
    ensure!(
        mode.eq_ignore_ascii_case("delete"),
        tr("无法将日志合入快照")
    );
    output.close().map_err(|(_, error)| error)?;
    staging.as_file().sync_all()?;
    let bytes = staging.as_file().metadata()?.len();
    ensure!(!cancel.is_cancelled(), tr("已取消快照"));
    staging
        .persist_noclobber(destination)
        .context(tr("发布备份失败，请使用新文件名"))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db::DatabaseDriver, engine::sqlite::driver::SqliteDriver};
    #[tokio::test]
    async fn snapshots_include_wal_and_do_not_replace_existing_or_uncommitted_files() -> Result<()>
    {
        let temp = tempfile::tempdir()?;
        let src = temp.path().join("source.db");
        let dst = temp.path().join("copy.sqlite");
        let restored = temp.path().join("恢复.db");
        let cancel = CancellationToken::new();
        let db = SqliteDriver::open(src.to_str().unwrap())?;
        db.execute_sql(
            "PRAGMA journal_mode=WAL;CREATE TABLE x(a); CREATE VIEW v AS SELECT a FROM x;INSERT \
             INTO x VALUES('源库');",
        )
        .await?;
        db.execute_sql("BEGIN; INSERT INTO x VALUES('uncommitted')")
            .await?;
        assert!(
            db.snapshot_sqlite(dst.clone(), cancel.clone())
                .await
                .is_err()
        );
        assert!(!dst.exists());
        db.execute_sql("ROLLBACK").await?;
        assert!(
            db.snapshot_sqlite(src.clone(), cancel.clone())
                .await
                .is_err()
        );
        let size = db.snapshot_sqlite(dst.clone(), cancel.clone()).await?;
        assert!(size > 0);
        assert!(
            db.snapshot_sqlite(dst.clone(), cancel.clone())
                .await
                .is_err()
        );
        db.execute_sql("UPDATE x SET a='changed'").await?;
        restore(&dst, &restored, &cancel)?;
        let output = Connection::open(&restored)?;
        assert_eq!(
            output.query_row("SELECT a FROM v", [], |r| r.get::<_, String>(0))?,
            "源库"
        );
        assert_eq!(
            output.query_row("SELECT count(*) FROM v", [], |r| r.get::<_, i32>(0))?,
            1
        );
        assert!(restore(&dst, &src, &cancel).is_err());
        cancel.cancel();
        let stopped = temp.path().join("cancelled.db");
        assert!(restore(&dst, &stopped, &cancel).is_err());
        assert!(!stopped.exists());
        Ok(())
    }
}
#[cfg(test)]
mod dump_tests {
    use std::sync::{Arc, atomic::AtomicU64};

    use tokio_util::sync::CancellationToken;

    use crate::{
        config::connection::DatabaseKind, db::DatabaseDriver, engine::sqlite::driver::SqliteDriver,
        export, restore,
    };
    #[tokio::test]
    async fn dump_creates_triggers_after_rows_and_preserves_compound_bodies() -> anyhow::Result<()>
    {
        let source = SqliteDriver::open(":memory:")?;
        source
            .execute_sql(
                "CREATE TABLE events(v INT);CREATE TABLE audit(n INT);CREATE TRIGGER track AFTER \
                 INSERT ON events BEGIN INSERT INTO audit VALUES(NEW.v);INSERT INTO audit \
                 VALUES(NEW.v+1); END;INSERT INTO events VALUES(1);",
            )
            .await?;
        let dir = tempfile::tempdir()?;
        let (path, objects, rows) = export::dump_database_sql(
            &source,
            DatabaseKind::Sqlite,
            "main",
            export::SqlDumpMode::StructureAndData,
            dir.path().join("events.sql"),
            CancellationToken::new(),
            Arc::new(AtomicU64::new(0)),
        )
        .await?;
        assert_eq!((objects, rows), (3, 3));
        let target = Arc::new(SqliteDriver::open(":memory:")?);
        restore::restore_sql_file(
            path,
            target.clone(),
            DatabaseKind::Sqlite,
            tokio::sync::watch::channel(0).0,
            CancellationToken::new(),
            false,
        )
        .await?;
        assert_eq!(target.count_rows("audit", None).await?, 2);
        target.execute_sql("INSERT INTO events VALUES(5)").await?;
        assert_eq!(target.count_rows("audit", None).await?, 4);
        Ok(())
    }
}
