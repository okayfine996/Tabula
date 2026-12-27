//! These tests need a disposable server from `scripts/docker-tests.py sqlserver`.
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use super::SqlServerDriver;
use crate::{
    config::connection::ConnectionConfig,
    db::{
        DatabaseDriver, PageQueryRequest, QueryResultSet, StaleRow, Transaction, explain,
        sql_splitter::split_sql_with_kind, value::DbValue,
    },
};

async fn connect(change: impl FnOnce(&mut ConnectionConfig)) -> Result<SqlServerDriver> {
    let uri = std::env::var("TABULA_TEST_SQLSERVER_URI")?;
    let password = url::Url::parse(&uri)?.password().map(str::to_owned);
    let mut config = ConnectionConfig::from_uri("SQL Server test", &uri)?;
    change(&mut config);
    SqlServerDriver::connect(&config, password.as_deref(), None, None).await
}

fn cell(sets: &[QueryResultSet]) -> Result<DbValue> {
    sets.iter()
        .find_map(|set| set.rows.first()?.first())
        .cloned()
        .context("no value")
}

async fn value(driver: &SqlServerDriver, sql: &str) -> Result<DbValue> {
    cell(&driver.execute_sql(sql).await?)
}

#[tokio::test]
#[ignore = "requires TABULA_TEST_SQLSERVER_URI from scripts/docker-tests.py"]
async fn sqlserver_driver_live_reads_every_type() -> Result<()> {
    let driver = connect(|_| {}).await?;
    let text = |value: &str| DbValue::Text(value.into());
    let time = |value: &str| DbValue::DateTime(value.into());
    for (expression, expected) in [
        ("CAST(-1 AS smallint)", DbValue::Int(-1)),
        ("CAST(255 AS tinyint)", DbValue::Int(255)),
        (
            "CAST(9223372036854775807 AS bigint)",
            DbValue::Int(i64::MAX),
        ),
        ("CAST(1 AS bit)", DbValue::Bool(true)),
        ("CAST(0.1 AS real)", DbValue::Float(0.1)),
        ("CAST(-0.05 AS decimal(5,2))", text("-0.05")),
        ("CAST(-1.50 AS decimal(5,2))", text("-1.50")),
        (
            "CAST(0.12345678901234567890123456789012345678 AS decimal(38,38))",
            text("0.12345678901234567890123456789012345678"),
        ),
        (
            "CAST(-922337203685477.5808 AS money)",
            text("-922337203685477.5808"),
        ),
        ("CAST(-1.25 AS smallmoney)", text("-1.2500")),
        ("N'中文 😀'", text("中文 😀")),
        (
            "CAST(REPLICATE(CAST(N'长' AS nvarchar(max)), 9000) AS nvarchar(max))",
            { text(&"长".repeat(9000)) },
        ),
        (
            "CAST(N'é' COLLATE Latin1_General_100_CI_AS_SC_UTF8 AS varchar(9))",
            text("é"),
        ),
        ("0x00FF", DbValue::Bytes(vec![0, 255])),
        ("CAST('' AS varbinary(4))", DbValue::Bytes(Vec::new())),
        (
            "CAST('0E984725-C51C-4BF4-9960-E1C80E27ABA0' AS uniqueidentifier)",
            text("0E984725-C51C-4BF4-9960-E1C80E27ABA0"),
        ),
        ("CAST('2024-02-29' AS date)", time("2024-02-29")),
        (
            "CAST('2024-02-29T23:59:59.997' AS datetime)",
            time("2024-02-29 23:59:59.997"),
        ),
        (
            "CAST('2024-02-29T23:59:59.9999999' AS datetime2(7))",
            time("2024-02-29 23:59:59.9999999"),
        ),
        (
            "CAST('2024-02-29T12:30:00' AS smalldatetime)",
            time("2024-02-29 12:30:00"),
        ),
        ("CAST('01:02:03.5' AS time(3))", text("01:02:03.5")),
        (
            "CAST('2024-02-29T01:02:03.5+08:00' AS datetimeoffset(3))",
            time("2024-02-29T01:02:03.5+08:00"),
        ),
        ("CAST('<a>1</a>' AS xml)", text("<a>1</a>")),
        (
            "CAST(CAST(-1.5 AS decimal(5,1)) AS sql_variant)",
            text("-1.5"),
        ),
        ("CAST(N'变体' AS sql_variant)", text("变体")),
        (
            "CAST(CAST('abc' AS varchar(9)) AS sql_variant)",
            text("abc"),
        ),
        (
            "CAST(CAST('2024-02-29' AS date) AS sql_variant)",
            time("2024-02-29"),
        ),
        ("CAST(NULL AS sql_variant)", DbValue::Null),
        ("CAST(NULL AS money)", DbValue::Null),
        ("CAST(NULL AS geography)", DbValue::Null),
        ("CAST('/1/' AS hierarchyid)", DbValue::Bytes(vec![0x58])),
    ] {
        let actual = value(&driver, &format!("SELECT {expression}"))
            .await
            .with_context(|| expression.to_owned())?;
        assert_eq!(actual, expected, "{expression}");
    }
    let point = value(&driver, "SELECT geography::Point(47.6, -122.3, 4326)").await?;
    assert!(matches!(point, DbValue::Bytes(bytes) if bytes.len() == 22));
    // A row with every kind of NULL uses the compressed row format.
    let sets = driver
        .execute_sql(
            "CREATE TABLE #n (a int, b money, c smallmoney, d sql_variant, e geography, f xml, g \
             nvarchar(max), h decimal(9,2), i datetime2, j uniqueidentifier, k int); INSERT #n \
             (k) VALUES (7); SELECT * FROM #n",
        )
        .await?;
    let row = &sets.last().context("no result")?.rows[0];
    assert!(row[..10].iter().all(|value| *value == DbValue::Null));
    assert_eq!(row[10], DbValue::Int(7));
    Ok(())
}

#[tokio::test]
#[ignore = "requires TABULA_TEST_SQLSERVER_URI from scripts/docker-tests.py"]
async fn sqlserver_driver_live_keeps_the_editor_session() -> Result<()> {
    let driver = connect(|config| {
        config.init_sql = Some("SET LANGUAGE French; SET LOCK_TIMEOUT 4321".into());
    })
    .await?;
    assert_eq!(
        value(&driver, "SELECT @@LOCK_TIMEOUT").await?,
        DbValue::Int(4321)
    );
    // French reads yyyy-mm-dd as year, day, month. The grid must not.
    let month = "SELECT MONTH(CAST('2024-02-03' AS datetime))";
    assert_eq!(value(&driver, month).await?, DbValue::Int(3));
    assert_eq!(
        cell(&driver.execute_object_sql(month).await?)?,
        DbValue::Int(2)
    );
    let sets = driver
        .execute_sql(
            "CREATE TABLE #t (id int, name nvarchar(9)); INSERT #t VALUES (1, N'a'), (2, N'b'); \
             UPDATE #t SET name = N'c' WHERE id = 1; SELECT * FROM #t WHERE id = 9; PRINT N'你好'",
        )
        .await?;
    assert_eq!(sets.len(), 5);
    assert_eq!((sets[1].affected_rows, sets[2].affected_rows), (2, 1));
    let names = sets[3].columns.iter().map(|column| &column.name);
    assert_eq!(names.collect::<Vec<_>>(), ["id", "name"]);
    assert!(sets[3].rows.is_empty());
    assert_eq!(sets[4].rows[0][0], DbValue::Text("你好".into()));
    assert_eq!(
        value(&driver, "SELECT COUNT(*) FROM #t").await?,
        DbValue::Int(2)
    );

    driver
        .execute_sql(
            "CREATE OR ALTER PROCEDURE dbo.two_results AS BEGIN SET NOCOUNT ON; SELECT 1; SELECT \
             2; END\nGO\nMERGE #t AS t USING (SELECT 3 AS id) AS s ON t.id = s.id WHEN NOT \
             MATCHED THEN INSERT VALUES (3, N'd');\nGO\nINSERT #t VALUES (4, NULL)\nGO 3",
        )
        .await?;
    assert_eq!(
        value(&driver, "SELECT COUNT(*) FROM #t").await?,
        DbValue::Int(6)
    );
    let sets = driver.execute_sql("EXEC dbo.two_results").await?;
    assert_eq!(sets.len(), 2);
    driver.execute_sql("DROP PROCEDURE dbo.two_results").await?;

    let error = driver
        .execute_sql("SELECT 1;\nSELECT * FROM dbo.missing_table")
        .await
        .err()
        .context("an unknown table was accepted")?;
    assert!(format!("{error:#}").contains("missing_table"), "{error:#}");
    assert_eq!(
        value(&driver, "SELECT COUNT(*) FROM #t").await?,
        DbValue::Int(6)
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires TABULA_TEST_SQLSERVER_URI from scripts/docker-tests.py"]
async fn sqlserver_driver_live_transactions_and_locks() -> Result<()> {
    let driver = connect(|_| {}).await?;
    driver
        .execute_sql(
            "CREATE TABLE dbo.tx (id int PRIMARY KEY, v int); INSERT dbo.tx VALUES (1, 1), (2, 2)",
        )
        .await?;
    driver
        .execute_sql("BEGIN TRANSACTION; UPDATE dbo.tx SET v = 9 WHERE id = 1")
        .await?;
    assert_eq!(driver.editor_transaction(), Transaction::Open);
    assert!(driver.ensure_can_reopen().is_err());

    // The grid has its own session. It must not hang behind the editor's lock.
    let started = Instant::now();
    let blocked = driver
        .execute_transaction(&["UPDATE dbo.tx SET v = 5 WHERE id = 1".into()])
        .await;
    assert!(blocked.is_err());
    assert!(started.elapsed() < Duration::from_secs(20));
    driver.execute_sql("ROLLBACK").await?;
    assert_eq!(driver.editor_transaction(), Transaction::Idle);

    let stale = driver
        .execute_transaction(&[
            "UPDATE dbo.tx SET v = 5 WHERE id = 1".into(),
            "UPDATE dbo.tx SET v = 5 WHERE id = 99".into(),
        ])
        .await
        .err()
        .context("a missing row was accepted")?;
    assert!(stale.chain().any(|cause| cause.is::<StaleRow>()));
    assert_eq!(
        value(&driver, "SELECT v FROM dbo.tx WHERE id = 1").await?,
        DbValue::Int(1)
    );
    let changed = driver
        .execute_transaction(&[
            "UPDATE dbo.tx SET v = 5 WHERE id = 1".into(),
            "DELETE FROM dbo.tx WHERE id = 2".into(),
            "INSERT dbo.tx VALUES (3, 3), (4, 4)".into(),
        ])
        .await?;
    assert_eq!(changed, 4);
    assert_eq!(driver.count_rows("dbo.tx", None).await?, 3);
    assert_eq!(driver.estimate_rows("dbo.tx").await?, Some(3));
    driver.execute_sql("DROP TABLE dbo.tx").await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires TABULA_TEST_SQLSERVER_URI from scripts/docker-tests.py"]
async fn sqlserver_driver_live_cancels_and_keeps_the_session() -> Result<()> {
    let driver = connect(|_| {}).await?;
    driver
        .execute_sql("CREATE TABLE #kept (id int); BEGIN TRANSACTION; INSERT #kept VALUES (1)")
        .await?;
    let endless = "WITH n AS (SELECT 1 AS i UNION ALL SELECT i + 1 FROM n) SELECT i, \
                   REPLICATE('x', 200) FROM n OPTION (MAXRECURSION 0)";
    // One statement sends nothing before it is cancelled, the other never stops sending.
    for slow in ["WAITFOR DELAY '00:01:00'", endless] {
        let started = Instant::now();
        let (result, cancelled) = tokio::join!(driver.execute_sql(slow), async {
            tokio::time::sleep(Duration::from_millis(400)).await;
            driver.cancel_running_query().await
        });
        cancelled?;
        assert!(result.is_err(), "{slow}");
        assert!(started.elapsed() < Duration::from_secs(8), "{slow}");
        assert_eq!(driver.editor_transaction(), Transaction::Open);
        assert_eq!(
            value(&driver, "SELECT COUNT(*) FROM #kept").await?,
            DbValue::Int(1)
        );
    }
    // The UI drops the running future before it cancels.
    let abandoned = tokio::time::timeout(
        Duration::from_millis(300),
        driver.execute_sql("WAITFOR DELAY '00:01:00'"),
    )
    .await;
    assert!(abandoned.is_err());
    driver.cancel_running_query().await?;
    assert_eq!(
        value(&driver, "SELECT COUNT(*) FROM #kept").await?,
        DbValue::Int(1)
    );
    // Too many rows end the statement, not the session.
    assert!(driver.execute_sql(endless).await.is_err());
    assert_eq!(
        value(&driver, "SELECT COUNT(*) FROM #kept").await?,
        DbValue::Int(1)
    );

    // A session that the server closes loses its transaction. The next statement reconnects.
    let id = value(&driver, "SELECT @@SPID").await?.display();
    driver.execute_object_sql(&format!("KILL {id}")).await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(driver.execute_sql("SELECT 1").await.is_err());
    assert_eq!(driver.editor_transaction(), Transaction::Idle);
    assert_eq!(value(&driver, "SELECT 1").await?, DbValue::Int(1));
    Ok(())
}

#[tokio::test]
#[ignore = "requires TABULA_TEST_SQLSERVER_URI from scripts/docker-tests.py"]
async fn sqlserver_driver_live_modes_plans_and_certificates() -> Result<()> {
    let reader = connect(|config| config.read_only = true).await?;
    for write in [
        "CREATE TABLE dbo.forbidden (id int)",
        "SELECT 1 CREATE TABLE dbo.forbidden (id int)",
        "DECLARE @s nvarchar(99) = N'CREATE TABLE dbo.forbidden (id int)'; EXEC (@s)",
        "sp_executesql N'CREATE TABLE dbo.forbidden (id int)'",
    ] {
        assert!(reader.execute_sql(write).await.is_err(), "{write}");
    }
    assert!(
        reader
            .execute_transaction(&["SELECT 1".into()])
            .await
            .is_err()
    );
    assert_eq!(
        value(&reader, "SELECT OBJECT_ID(N'dbo.forbidden')").await?,
        DbValue::Null
    );

    let driver = connect(|_| {}).await?;
    for (sql, analyze) in [
        ("SELECT name FROM sys.objects", false),
        ("SELECT name FROM sys.objects", true),
    ] {
        let sets = driver.explain_query(&super::KIND, sql, analyze).await?;
        let plan = explain::render_plan(&super::KIND, &sets).context("no plan")?;
        assert!(!plan.is_empty());
        assert_eq!(value(&driver, "SELECT 1").await?, DbValue::Int(1));
    }
    assert!(
        driver
            .explain_query(&super::KIND, "SELECT * FROM nowhere", false)
            .await
            .is_err()
    );
    assert_eq!(value(&driver, "SELECT 1").await?, DbValue::Int(1));

    // The server made its own certificate. Only modes that promise to check it may refuse.
    connect(|config| config.ssl_mode = "prefer".into()).await?;
    connect(|config| config.ssl_mode = "disable".into()).await?;
    for mode in ["require", "verify-full"] {
        assert!(
            connect(|config| config.ssl_mode = mode.into())
                .await
                .is_err()
        );
    }
    let wrong = connect(|config| config.username = Some("nobody".into())).await;
    assert!(format!("{:#}", wrong.err().context("a wrong login worked")?).contains("18456"));
    Ok(())
}

const RICH: &str = "CREATE TYPE dbo.Phone FROM varchar(20) NOT NULL;
CREATE TABLE dbo.[parent.x] (a int NOT NULL, b int NOT NULL, note nvarchar(20) NULL, CONSTRAINT \
                    [pk ]]p] PRIMARY KEY NONCLUSTERED (b DESC, a));
CREATE TABLE dbo.rich (
  id bigint IDENTITY(10,5) PRIMARY KEY,
  a int, b int, phone dbo.Phone,
  code varchar(10) COLLATE Latin1_General_BIN2 NOT NULL CONSTRAINT df_code DEFAULT 'x''y',
  price money NOT NULL DEFAULT 1.5,
  total AS (price * 2) PERSISTED,
  guid uniqueidentifier ROWGUIDCOL NOT NULL DEFAULT NEWID(),
  ver rowversion,
  CONSTRAINT uq_code UNIQUE (code),
  CONSTRAINT ck_price CHECK (price > 0),
  CONSTRAINT fk_parent FOREIGN KEY (b, a) REFERENCES dbo.[parent.x] (b, a) ON DELETE CASCADE);
CREATE INDEX ix_filtered ON dbo.rich (a DESC) INCLUDE (price) WHERE a > 0;
CREATE NONCLUSTERED INDEX ix_plain ON dbo.rich (a, b);
CREATE NONCLUSTERED COLUMNSTORE INDEX ix_store ON dbo.rich (a, b);
EXEC sys.sp_addextendedproperty N'MS_Description', N'它的''表', N'SCHEMA', N'dbo', N'TABLE', \
                    N'rich';
EXEC sys.sp_addextendedproperty N'MS_Description', N'列', N'SCHEMA', N'dbo', N'TABLE', N'rich', \
                    N'COLUMN', N'a';";

#[tokio::test]
#[ignore = "requires TABULA_TEST_SQLSERVER_URI from scripts/docker-tests.py"]
async fn sqlserver_driver_live_describes_and_recreates_tables() -> Result<()> {
    let driver = connect(|_| {}).await?;
    driver.execute_sql(RICH).await?;
    driver
        .execute_sql(
            "INSERT dbo.[parent.x] VALUES (1, 2, N'n'); INSERT dbo.rich (a, b, phone, code) \
             VALUES (1, 2, '123', 'c'); ALTER TABLE dbo.rich WITH NOCHECK ADD CONSTRAINT ck_late \
             CHECK (a > 100)",
        )
        .await?;
    let tables = driver.list_tables("").await?;
    assert!(tables.contains(&"dbo.parent.x".into()) && tables.contains(&"dbo.rich".into()));
    let page = driver
        .query_page(PageQueryRequest {
            table: "dbo.parent.x".into(),
            schema: None,
            limit: 10,
            offset: 0,
            order_by: vec![("a".into(), true)],
            where_clause: Some("note = N'n'".into()),
        })
        .await?;
    assert_eq!(page.rows.len(), 1);

    let before = driver.describe_table("", "dbo.rich").await?;
    let column = |name: &str| before.columns.iter().find(|column| column.name == name);
    assert_eq!(column("phone").context("phone")?.data_type, "[dbo].[Phone]");
    assert_eq!(column("id").context("id")?.extra, "IDENTITY(10,5)");
    assert!(column("id").context("id")?.primary_key);
    assert_eq!(column("a").context("a")?.comment.as_deref(), Some("列"));
    assert_eq!(before.foreign_keys.len(), 2);
    let simple = before.indexes.iter().filter(|index| index.simple);
    assert_eq!(
        simple.map(|index| &index.name).collect::<Vec<_>>(),
        ["ix_plain"]
    );
    let partial = before.indexes.iter().filter(|index| index.partial);
    assert_eq!(
        partial.map(|index| &index.name).collect::<Vec<_>>(),
        ["ix_filtered"]
    );

    // The full DDL and the dump DDL must each rebuild the same table.
    let (dump, after) = driver.describe_for_dump("", "dbo.rich", true).await?;
    let (parent, _) = driver.describe_for_dump("", "dbo.parent.x", true).await?;
    assert_eq!(after.len(), 2);
    let drop = "DROP TABLE dbo.rich; DROP TABLE dbo.[parent.x]";
    let full = format!("{}\n{}", parent.ddl, before.ddl);
    let staged = format!("{}\n{}\n{}", dump.ddl, parent.ddl, after.join("\n"));
    for script in [full, staged] {
        driver.execute_sql(drop).await?;
        for statement in split_sql_with_kind(&script, Some(&super::KIND)) {
            driver
                .execute_sql(&statement)
                .await
                .with_context(|| statement.clone())?;
        }
        let rebuilt = driver.describe_table("", "dbo.rich").await?;
        assert_eq!(rebuilt.columns, before.columns);
        assert_eq!(rebuilt.foreign_keys, before.foreign_keys);
        assert_eq!(rebuilt.ddl, before.ddl);
        let copy = driver.describe_table("", "dbo.parent.x").await?;
        assert_eq!(copy.ddl, parent.ddl);
    }
    driver.execute_sql(drop).await?;
    driver.execute_sql("DROP TYPE dbo.Phone").await?;

    // Another database, and back to the configured one.
    let system = driver.list_views("msdb").await?;
    assert!(system.iter().all(|name| !name.starts_with("sys.")));
    assert_eq!(driver.current_schema().await?.as_deref(), Some("dbo"));
    assert!(
        driver
            .list_databases()
            .await?
            .contains(&"tabula_sandbox".into())
    );
    Ok(())
}
