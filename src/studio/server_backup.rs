//! Backups that the database server writes to its own disk.
//!
//! Oracle uses Data Pump through `DBMS_DATAPUMP`, SQL Server uses `BACKUP` and `RESTORE`. Both
//! read and write files on the server, so the commands are generated for review and never touch
//! the local machine.
use anyhow::{Context, Result, ensure};

use super::Source;
use crate::{
    config::connection::DatabaseKind as Db,
    engine::ServerBackup,
    i18n::{tf, tr},
};

pub(crate) const MAX_PATH: usize = 512;
pub(crate) const MAX_TABLES: usize = 200;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Action {
    #[default]
    Full,
    Differential,
    Log,
    Verify,
    Restore,
    Export,
    Import,
    Progress,
}

impl Action {
    pub fn available(kind: &Db) -> &'static [Self] {
        kind.engine()
            .server_backup()
            .map_or(&[], |backup| backup.rules().actions)
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Full => tr("完整备份"),
            Self::Differential => tr("差异备份"),
            Self::Log => tr("事务日志备份"),
            Self::Verify => tr("校验备份文件"),
            Self::Restore => tr("还原为新数据库"),
            Self::Export => tr("数据泵导出"),
            Self::Import => tr("数据泵导入"),
            Self::Progress => tr("数据泵任务"),
        }
    }

    pub fn needs_file(self) -> bool {
        self != Self::Progress
    }
}

/// What a Data Pump job moves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Content {
    #[default]
    All,
    Metadata,
    Data,
}

/// What a Data Pump import does with tables that already exist.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Existing {
    #[default]
    Skip,
    Append,
    Truncate,
    Replace,
}

/// One file inside a SQL Server backup and where a restore puts it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogicalFile {
    pub name: String,
    pub log: bool,
}

/// Where the server keeps backups and, for SQL Server, new data files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Places {
    /// Oracle directory objects, or the default backup folder of SQL Server.
    pub backups: Vec<String>,
    pub data: String,
    pub logs: String,
    /// The schema that unqualified names resolve to on this connection.
    pub schema: String,
}

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub action: Action,
    /// A path on the server, or a file name inside `directory` for Oracle.
    pub file: String,
    pub directory: String,
    pub content: Content,
    pub existing: Existing,
    /// Limits an export or import to these tables. Empty means the whole schema.
    pub tables: Vec<String>,
    /// The new database, or the schema that imported objects move to.
    pub target: String,
    /// The schema that an imported file was exported from.
    pub origin: String,
    /// Keeps a full backup out of the differential chain.
    pub copy_only: bool,
    /// Leaves the restored database ready for a differential or log restore.
    pub more_follows: bool,
    pub files: Vec<LogicalFile>,
    pub places: Places,
}

pub(crate) fn checked<'a>(label: &str, value: &'a str, limit: usize) -> Result<&'a str> {
    let value = value.trim();
    ensure!(
        !value.is_empty(),
        tf!("请填写{label}", "Enter a value: {label}")
    );
    ensure!(
        value.len() <= limit && !value.chars().any(char::is_control),
        tf!(
            "{label}过长或包含控制字符",
            "{label}: too long or has control characters"
        )
    );
    Ok(value)
}

/// Appends a file name with the separator that the server's folder uses.
pub fn join(folder: &str, name: &str) -> String {
    let separator = if folder.contains('\\') { '\\' } else { '/' };
    format!("{}{separator}{name}", folder.trim_end_matches(['/', '\\']))
}

fn backups(kind: &Db) -> Result<&'static dyn ServerBackup> {
    kind.engine()
        .server_backup()
        .with_context(|| tr("此数据库没有服务器端备份"))
}

pub(crate) fn unsupported(action: Action) -> String {
    tf!(
        "此数据库不支持{}",
        "This database does not support: {}",
        action.title()
    )
}

/// Reads where the server can write.
///
/// # Errors
/// Returns an error when the server refuses the query or the database has no server side backup.
pub async fn places(db: &Source) -> Result<Places> {
    backups(&db.kind)?.places(db).await
}

/// Lists the files inside a backup.
///
/// # Errors
/// Returns an error when the file cannot be read by the server.
pub async fn files(db: &Source, path: &str) -> Result<Vec<LogicalFile>> {
    backups(&db.kind)?.files(db, path).await
}

impl Options {
    /// Builds the command and one sentence on what it does.
    ///
    /// # Errors
    /// Returns an error when a required value is missing or not usable on this engine.
    pub fn sql(&self, db: &Source) -> Result<(String, &'static str)> {
        ensure!(
            Action::available(&db.kind).contains(&self.action),
            unsupported(self.action)
        );
        backups(&db.kind)?.command(self, db)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use anyhow::bail;

    use super::*;

    fn source(kind: Db, namespace: &str) -> Result<Source> {
        Ok(Source {
            driver: Arc::new(crate::engine::sqlite::driver::SqliteDriver::open(
                ":memory:",
            )?),
            kind,
            namespace: namespace.into(),
        })
    }

    #[test]
    fn test_should_quote_sql_server_backup_paths_and_names() -> Result<()> {
        let db = source(Db::SqlServer, "shop]x")?;
        let mut options = Options {
            file: "/var/opt/mssql/data/o'neil.bak".into(),
            copy_only: true,
            ..Options::default()
        };
        let (sql, _) = options.sql(&db)?;
        assert!(
            sql.starts_with(
                "BACKUP DATABASE [shop]]x]\nTO DISK = N'/var/opt/mssql/data/o''neil.bak'"
            ),
            "{sql}"
        );
        assert!(sql.contains("COPY_ONLY, CHECKSUM"));
        options.action = Action::Differential;
        let (sql, _) = options.sql(&db)?;
        assert!(sql.contains("DIFFERENTIAL") && !sql.contains("COPY_ONLY"));
        options.action = Action::Log;
        assert!(options.sql(&db)?.0.starts_with("BACKUP LOG "));
        options.action = Action::Export;
        assert!(options.sql(&db).is_err());
        Ok(())
    }

    #[test]
    fn test_should_restore_sql_server_backups_to_new_files() -> Result<()> {
        let db = source(Db::SqlServer, "shop")?;
        let mut options = Options {
            action: Action::Restore,
            file: r"C:\backup\shop.bak".into(),
            target: "shop_copy".into(),
            places: Places {
                data: r"C:\data\".into(),
                logs: r"C:\logs\".into(),
                ..Places::default()
            },
            ..Options::default()
        };
        assert!(options.sql(&db).is_err(), "the file list is required");
        options.files = vec![
            LogicalFile {
                name: "shop".into(),
                log: false,
            },
            LogicalFile {
                name: "shop_log".into(),
                log: true,
            },
        ];
        let (sql, _) = options.sql(&db)?;
        assert!(
            sql.contains(r"MOVE N'shop' TO N'C:\data\shop_copy_0.mdf'"),
            "{sql}"
        );
        assert!(sql.contains(r"MOVE N'shop_log' TO N'C:\logs\shop_copy_1.ldf'"));
        assert!(!sql.contains("REPLACE"));
        options.target = r"..\x".into();
        assert!(options.sql(&db).is_err());
        Ok(())
    }

    #[test]
    fn test_should_refuse_unsafe_data_pump_files() -> Result<()> {
        let db = source(Db::Oracle, "QA")?;
        let mut options = Options {
            action: Action::Export,
            directory: "DATA_PUMP_DIR".into(),
            tables: vec!["O'NEIL".into()],
            ..Options::default()
        };
        for file in ["", "../x.dmp", "a b.dmp"] {
            options.file = file.into();
            assert!(options.sql(&db).is_err(), "{file}");
        }
        options.file = "qa.dmp".into();
        let (sql, _) = options.sql(&db)?;
        assert!(sql.contains("'IN (''O''''NEIL'')'"), "{sql}");
        assert!(sql.contains("'qa_export.log'"));
        for kind in [Db::Postgres, Db::Sqlite] {
            assert!(options.sql(&source(kind, "x")?).is_err());
        }
        Ok(())
    }

    #[tokio::test]
    #[ignore = "disposable Oracle or SQL Server container only"]
    async fn live_server_backup_round_trip() -> Result<()> {
        let db = crate::studio::checks::scratch("TABULA_TEST_STUDIO_URI").await?;
        let places = places(&db).await?;
        match db.kind {
            Db::Oracle => oracle(&db, &places).await,
            Db::SqlServer => sql_server(&db, places).await,
            _ => bail!("unexpected test driver"),
        }
    }

    async fn oracle(db: &Source, places: &Places) -> Result<()> {
        let directory = "DATA_PUMP_DIR";
        assert!(places.backups.iter().any(|name| name == directory));
        db.driver
            .execute_sql(
                "CREATE TABLE \"pump It's\" (id NUMBER PRIMARY KEY, body CLOB); CREATE TABLE \
                 pump_other (id NUMBER); INSERT INTO \"pump It's\" VALUES (1, 'first'); INSERT \
                 INTO \"pump It's\" VALUES (2, 'second'); INSERT INTO pump_other VALUES (7)",
            )
            .await?;
        let mut options = Options {
            action: Action::Export,
            file: "tabula_test.dmp".into(),
            directory: directory.into(),
            places: places.clone(),
            ..Options::default()
        };
        let log = |sets: Vec<crate::db::QueryResultSet>| {
            sets.iter()
                .flat_map(|set| set.rows.iter())
                .flatten()
                .map(|value| value.display())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let text = log(db.driver.execute_sql(&options.sql(db)?.0).await?);
        assert!(text.contains("successfully completed"), "{text}");
        let again = db.driver.execute_sql(&options.sql(db)?.0).await;
        assert!(again.is_err(), "an existing file is kept");
        options.action = Action::Progress;
        assert!(
            db.rows(&options.sql(db)?.0).await?.rows.is_empty(),
            "no job is left behind"
        );

        db.driver
            .execute_sql("DROP TABLE \"pump It's\" PURGE; UPDATE pump_other SET id = 8")
            .await?;
        options.action = Action::Import;
        options.origin = places.schema.clone();
        options.tables = vec!["pump It's".into()];
        let text = log(db.driver.execute_sql(&options.sql(db)?.0).await?);
        assert!(text.contains("successfully completed"), "{text}");
        let rows = db
            .rows("SELECT body FROM \"pump It's\" ORDER BY id")
            .await?;
        assert_eq!(rows.rows.len(), 2, "{text}");
        assert_eq!(rows.rows[1][0].display(), "second");
        let other = db.rows("SELECT id FROM pump_other").await?;
        assert_eq!(
            other.rows[0][0].display(),
            "8",
            "other tables are untouched"
        );

        options.content = Content::Data;
        options.existing = Existing::Truncate;
        db.driver
            .execute_sql("INSERT INTO \"pump It's\" VALUES (3, 'extra')")
            .await?;
        db.driver.execute_sql(&options.sql(db)?.0).await?;
        assert_eq!(db.driver.count_rows("pump It's", None).await?, 2);
        db.driver
            .execute_sql("DROP TABLE \"pump It's\" PURGE; DROP TABLE pump_other PURGE")
            .await?;
        Ok(())
    }

    async fn sql_server(db: &Source, places: Places) -> Result<()> {
        let folder = places.backups.first().context("default backup path")?;
        db.driver
            .execute_sql(
                "CREATE TABLE backup_items (id INT PRIMARY KEY); INSERT INTO backup_items VALUES \
                 (1), (2)",
            )
            .await?;
        let mut options = Options {
            file: join(folder, "tabula test.bak"),
            target: "tabula_restored".into(),
            ..Options::default()
        };
        db.driver.execute_sql(&options.sql(db)?.0).await?;
        options.action = Action::Verify;
        db.driver.execute_sql(&options.sql(db)?.0).await?;
        options.action = Action::Restore;
        options.files = files(db, &options.file).await?;
        options.places = places;
        db.driver.execute_sql(&options.sql(db)?.0).await?;
        let rows = db
            .rows("SELECT COUNT(*) FROM tabula_restored.dbo.backup_items")
            .await?;
        assert_eq!(rows.rows[0][0].display(), "2");
        assert!(
            db.driver.execute_sql(&options.sql(db)?.0).await.is_err(),
            "an existing database is kept"
        );
        db.driver
            .execute_sql("DROP DATABASE tabula_restored; DROP TABLE backup_items")
            .await?;
        Ok(())
    }
}
