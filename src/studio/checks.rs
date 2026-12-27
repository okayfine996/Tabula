//! The optional network checks require an explicit, disposable URI. They
//! never use the application's saved connections, history, or keychain.
use std::collections::BTreeSet;

use DatabaseKind as Db;

use super::{
    access::{
        Action, Principal,
        matrix::{Grant, Matrix, Scope},
    },
    monitor::Topic,
    *,
};
use crate::{
    config::connection::ConnectionConfig,
    db::{
        PageQueryRequest, explain, quote_identifier,
        reading::read_statement,
        sql_splitter,
        writing::{Write, Written, decision},
    },
    engine::{
        clickhouse::driver::ClickHouseDriver, mongodb::driver::MongoDriver, network::NetworkDriver,
        oracle::driver::OracleDriver, redis::driver::RedisDriver,
        sqlserver::driver::SqlServerDriver,
    },
};

pub(crate) async fn temporary() -> Result<Source> {
    connect_test(&std::env::var("TABULA_TEST_STUDIO_URI")?).await
}

async fn connect_test(uri: &str) -> Result<Source> {
    let config = ConnectionConfig::from_uri("test", uri)?;
    let url = url::Url::parse(uri)?;
    let pass = url
        .password()
        .map(|s| percent_encoding::percent_decode_str(s).decode_utf8_lossy());
    let pass = pass.as_deref();
    let driver: Arc<dyn DatabaseDriver> = match config.kind {
        Db::Postgres | Db::Mysql | Db::MariaDb => {
            Arc::new(NetworkDriver::connect(&config, pass, None).await?)
        }
        Db::SqlServer => Arc::new(SqlServerDriver::connect(&config, pass, None, None).await?),
        Db::Redis => Arc::new(RedisDriver::connect(&config, pass, None, None).await?),
        Db::Clickhouse => Arc::new(ClickHouseDriver::connect(&config, pass, None).await?),
        Db::Oracle => Arc::new(OracleDriver::connect(&config, pass, None, None, None).await?),
        Db::MongoDb => Arc::new(MongoDriver::connect(&config, pass, None, None).await?),
        _ => anyhow::bail!("Unsupported test source"),
    };
    let namespace = if config.kind == Db::Postgres {
        "public"
    } else {
        config.catalog_namespace()
    };
    Ok(Source {
        kind: config.kind.clone(),
        namespace: namespace.into(),
        driver,
    })
}

async fn check_metrics(db: &Source) -> Result<()> {
    for topic in Topic::available(&db.kind) {
        if topic == Topic::Commands {
            continue;
        }
        let report = monitor::read(db, topic)
            .await
            .with_context(|| format!("read {topic:?}"))?;
        if topic == Topic::Summary {
            ensure!(!report.rows.is_empty(), "empty metric summary")
        }
        ensure!(
            report
                .rows
                .iter()
                .all(|row| row.len() == report.fields.len()),
            "unexpected {topic:?} data shape"
        );
        report.csv()?;
    }
    Ok(())
}
#[tokio::test]
async fn sqlite_monitor_observes_catalog_and_index_metadata() -> Result<()> {
    let db = demo().await?;
    check_metrics(&db).await?;
    assert!(
        monitor::read(&db, Topic::Indexes)
            .await?
            .rows
            .iter()
            .any(|r| r[1] == "idx_orders_time")
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires TABULA_TEST_STUDIO_URI for a disposable local test database"]
async fn live_admin_metrics_and_directory() -> Result<()> {
    let db = temporary().await?;
    check_metrics(&db).await?;
    if matches!(
        db.kind,
        Db::Mysql | Db::MariaDb | Db::Postgres | Db::Clickhouse
    ) {
        let directory = access::list(&db).await?;
        let first = directory
            .entries
            .iter()
            .find(|p| p.name == "qa" || p.name == "root")
            .or_else(|| directory.entries.first())
            .context("no accounts returned")?;
        first.grants(&db).await?;
    }
    Ok(())
}
/// A result that is too large is refused. The session, its temporary tables and an open
/// transaction can still be used.
#[tokio::test]
#[ignore = "requires an empty disposable server from scripts/docker-tests.py"]
async fn live_large_results() -> Result<()> {
    let db = temporary().await?;
    let run = async |sql: &str| db.driver.execute_sql(sql).await;
    let digits = "(SELECT 0 AS d UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION \
                  ALL SELECT 4 UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL \
                  SELECT 8 UNION ALL SELECT 9)";
    let rows = |tables: usize| {
        let from = (0..tables).map(|i| format!("{digits} t{i}"));
        from.collect::<Vec<_>>().join(" CROSS JOIN ")
    };
    // Ten million rows: reading all of them would take far longer than the time allowed below.
    let huge = match db.kind {
        Db::Clickhouse => "SELECT number FROM system.numbers".to_owned(),
        _ => format!("SELECT t0.d FROM {}", rows(7)),
    };
    let refuse = async |sql: &str| {
        let Err(error) = run(sql).await else {
            anyhow::bail!("the result was not refused");
        };
        anyhow::ensure!(
            error.downcast_ref::<crate::db::ResultTooLarge>().is_some(),
            "{error:#}"
        );
        Ok(())
    };
    let started = std::time::Instant::now();
    refuse(&huge).await?;
    assert!(started.elapsed().as_secs() < 30, "{:?}", started.elapsed());
    assert_eq!(run("SELECT 7").await?[0].rows[0][0].display(), "7");
    if db.kind != Db::Clickhouse {
        run("CREATE TABLE large_kept (v INT)").await?;
        run("BEGIN").await?;
        run("INSERT INTO large_kept VALUES (1)").await?;
        refuse(&format!("SELECT t0.d FROM {}", rows(6))).await?;
        assert!(db.driver.editor_transaction().is_open());
        run("INSERT INTO large_kept VALUES (2)").await?;
        run("COMMIT").await?;
        let kept = run("SELECT COUNT(*) FROM large_kept").await?;
        assert_eq!(kept[0].rows[0][0].display(), "2");
        run("DROP TABLE large_kept").await?;
    }
    Ok(())
}

/// Initial SQL runs on every pooled connection, literals survive any server mode, and a statement
/// that runs too long is cancelled without harming the connection.
#[tokio::test]
#[ignore = "requires an empty disposable server from scripts/docker-tests.py"]
async fn live_connection_options() -> Result<()> {
    let uri = std::env::var("TABULA_TEST_STUDIO_URI")?;
    let mut config = ConnectionConfig::from_uri("test", &uri)?;
    let url = url::Url::parse(&uri)?;
    let (init, probe, slow) = match config.kind {
        Db::Postgres => (
            "SET application_name='tabula_init'; SET work_mem='5MB'",
            "SELECT current_setting('application_name') || current_setting('work_mem')",
            "SELECT pg_sleep(20)",
        ),
        Db::Mysql | Db::MariaDb => (
            "SET SESSION sql_mode='NO_BACKSLASH_ESCAPES,ANSI_QUOTES'; SET @tabula='tabula_init5MB'",
            "SELECT @tabula",
            "SELECT SLEEP(20)",
        ),
        _ => anyhow::bail!("no session options to check"),
    };
    config.init_sql = Some(init.into());
    let driver: Arc<dyn DatabaseDriver> =
        Arc::new(NetworkDriver::connect(&config, url.password(), None).await?);
    let text = async |sql: &str| {
        let sets = driver.execute_sql(sql).await?;
        let value = sets.first().and_then(|s| s.rows.first()?.first().cloned());
        Ok::<_, anyhow::Error>(value.context("no value")?.display())
    };
    assert_eq!(text(probe).await?, "tabula_init5MB");
    let awkward = r"a\b\'c";
    let literal = crate::db::string_literal(&config.kind, awkward);
    assert_eq!(text(&format!("SELECT {literal}")).await?, awkward);
    if config.kind.is_mysql_family() {
        assert_eq!(text("SELECT 1 || 0").await?, "1");
        assert_eq!(
            text("SELECT @@sql_mode").await?.replace(',', ""),
            "ANSI_QUOTES"
        );
    }
    crate::db::keep_alive(&driver, std::time::Duration::from_millis(20));
    let weak = Arc::downgrade(&driver);
    let limited = crate::db::DriverWithTransport::new(driver, None, None)
        .with_query_timeout(Some(std::time::Duration::from_secs(1)));
    let started = std::time::Instant::now();
    let error = limited.execute_sql(slow).await;
    // MySQL reports an interrupted SLEEP as a normal result.
    if let Err(error) = &error {
        assert!(error.to_string().contains("1 秒，已取消"), "{error:#}");
    } else {
        assert!(config.kind.is_mysql_family());
    }
    assert!(started.elapsed().as_secs() < 6);
    limited.execute_sql("SELECT 1").await?;
    drop(limited);
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        weak.upgrade().is_none(),
        "the keep-alive task holds the driver"
    );
    Ok(())
}

/// The table that Tabula proposes for a file has to be accepted and hold every value of the file.
#[tokio::test]
#[ignore = "requires an empty disposable server from scripts/docker-tests.py"]
async fn live_new_table_from_a_file() -> Result<()> {
    use crate::{db::value::DbValue, import};

    let db = scratch("TABULA_TEST_STUDIO_URI").await?;
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("visits.csv");
    tokio::fs::write(
        &file,
        "id,city,score,active,note\n1,\"杭州, 西湖\",4.5,true,it's\n2,南京,-2,false,\n",
    )
    .await?;
    let options = import::FileOptions {
        empty_null: true,
        ..Default::default()
    };
    let (data, _) = import::load_file(&file, options)?;
    db.driver
        .execute_sql(&import::infer_table(&db.kind, &data)?.sql("qa_visits"))
        .await?;
    let schema = db.schema("qa_visits").await?;
    let mapping = import::default_mapping(&db.kind, &data.columns, &schema);
    let rows = import::apply_mapping(&data, &mapping)?;
    for statement in import::build_insert_statements(
        &db.kind,
        "qa_visits",
        &rows.columns,
        &rows.rows,
        &schema,
        import::ConflictStrategy::Abort,
    )? {
        db.driver.execute_sql(&statement).await?;
    }
    let query = "SELECT id,city,score,note FROM qa_visits ORDER BY id";
    let set = db.rows(&named(&db.kind, query)).await?;
    assert_eq!(set.rows.len(), 2);
    assert_eq!(set.rows[0][1].display(), "杭州, 西湖");
    assert_eq!(set.rows[0][3].display(), "it's");
    assert_eq!(set.rows[1][2].display().parse::<f64>()?, -2.);
    assert_eq!(set.rows[1][3], DbValue::Null);
    db.driver
        .execute_sql(&named(&db.kind, "DROP TABLE qa_visits"))
        .await?;
    Ok(())
}

/// Turns on the collectors that are off by default and checks what the monitor reads from them.
#[tokio::test]
#[ignore = "changes settings of a disposable server from scripts/docker-tests.py"]
async fn live_monitor_reads_statements_and_replication() -> Result<()> {
    let db = if std::env::var("TABULA_TEST_STUDIO_URI")?.starts_with("mongodb:") {
        temporary().await?
    } else {
        scratch("TABULA_TEST_STUDIO_URI").await?
    };
    let run = async |sql: &str| db.driver.execute_object_sql(sql).await;
    let has = |report: &monitor::Report, text: &str| {
        report
            .rows
            .iter()
            .any(|r| r.iter().any(|v| v.contains(text)))
    };
    match db.kind {
        Db::Postgres => {
            let missing = monitor::read(&db, Topic::Statements).await?;
            assert!(missing.rows.is_empty() && missing.note.is_some());
            run(
                "CREATE SCHEMA \"qa stats\"; CREATE EXTENSION pg_stat_statements SCHEMA \"qa \
                 stats\"",
            )
            .await?;
            run("SELECT 41 AS tabula_probe").await?;
            assert!(has(
                &monitor::read(&db, Topic::Statements).await?,
                "tabula_probe"
            ));
            run("DROP EXTENSION pg_stat_statements; DROP SCHEMA \"qa stats\"").await?;
        }
        Db::Mysql | Db::MariaDb => {
            assert!(has(
                &monitor::read(&db, Topic::Engine).await?,
                "TRANSACTIONS"
            ));
            let statements = monitor::read(&db, Topic::Statements).await?;
            // MariaDB leaves performance_schema off by default.
            assert_eq!(statements.note.is_some(), db.kind == Db::MariaDb);
            assert_eq!(statements.rows.is_empty(), db.kind == Db::MariaDb);
            assert!(monitor::read(&db, Topic::Replication).await?.note.is_some());
            assert!(monitor::read(&db, Topic::SlowLog).await?.note.is_some());
            // MariaDB also has a value per session.
            let session = if db.kind == Db::MariaDb {
                "SET SESSION slow_query_log=1; "
            } else {
                ""
            };
            run(&format!(
                "SET GLOBAL log_output='TABLE'; SET GLOBAL slow_query_log=1; {session}SET SESSION \
                 long_query_time=0; SELECT 41 AS tabula_probe; SET SESSION long_query_time=10"
            ))
            .await?;
            assert!(has(
                &monitor::read(&db, Topic::SlowLog).await?,
                "tabula_probe"
            ));
            let (set, reset) = if db.kind == Db::MariaDb {
                (
                    "CHANGE MASTER TO MASTER_HOST='198.51.100.7', MASTER_USER='nobody'",
                    "RESET SLAVE ALL",
                )
            } else {
                (
                    "CHANGE REPLICATION SOURCE TO SOURCE_HOST='198.51.100.7', SOURCE_USER='nobody'",
                    "RESET REPLICA ALL",
                )
            };
            run(set).await?;
            let status = monitor::read(&db, Topic::Replication).await?;
            assert!(has(&status, "198.51.100.7") && has(&status, "IO_Running"));
            run(reset).await?;
        }
        Db::Clickhouse => {
            run("SELECT 41 AS tabula_probe").await?;
            run("SYSTEM FLUSH LOGS").await?;
            assert!(has(
                &monitor::read(&db, Topic::Statements).await?,
                "tabula_probe"
            ));
        }
        Db::Oracle => {
            run("CREATE TABLE monitored (id NUMBER)").await?;
            run("SELECT COUNT(*) AS tabula_probe FROM monitored").await?;
            let sql = "SELECT SQL_TEXT FROM V$SQLAREA WHERE SQL_TEXT LIKE '%tabula_probe%'";
            ensure!(
                !db.rows(sql).await?.rows.is_empty(),
                "no statement statistics"
            );
            assert!(!monitor::read(&db, Topic::Statements).await?.rows.is_empty());
            run("DROP TABLE monitored PURGE").await?;
        }
        Db::SqlServer => {
            run("CREATE TABLE monitored (id INT PRIMARY KEY)").await?;
            run("SELECT COUNT(*) AS tabula_probe FROM monitored").await?;
            assert!(has(
                &monitor::read(&db, Topic::Statements).await?,
                "tabula_probe"
            ));
            assert!(has(
                &monitor::read(&db, Topic::Indexes).await?,
                "dbo.monitored"
            ));
            run("DROP TABLE monitored").await?;
        }
        Db::MongoDb => {
            assert!(monitor::read(&db, Topic::Statements).await?.note.is_some());
            run(r#"{"profile":2}"#).await?;
            run(r#"{"find":"tabula_probe"}"#).await?;
            run(r#"{"profile":0}"#).await?;
            assert!(has(
                &monitor::read(&db, Topic::Statements).await?,
                "tabula_probe"
            ));
            run(r#"{"drop":"system.profile"}"#).await?;
            let sessions = monitor::read(&db, Topic::Sessions).await?;
            assert_eq!(sessions.fields.first().map(String::as_str), Some("opid"));
            let replication = monitor::read(&db, Topic::Replication).await?;
            if std::env::var("TABULA_TEST_REPLICA_SET").is_ok() {
                assert!(has(&replication, "PRIMARY"));
            } else {
                assert!(replication.note.is_some());
            }
        }
        _ => anyhow::bail!("no collectors to check"),
    }
    Ok(())
}
#[tokio::test]
#[ignore = "requires TABULA_TEST_STUDIO_URI for empty localhost tabula_sandbox, creates and drops \
            a test role"]
async fn live_admin_disposable_role_and_table() -> Result<()> {
    let uri = std::env::var("TABULA_TEST_STUDIO_URI")?;
    let url = url::Url::parse(&uri)?;
    if !matches!(
        url.scheme(),
        "postgres" | "postgresql" | "mysql" | "mariadb" | "clickhouse"
    ) {
        return Ok(());
    }
    ensure!(
        url.host_str() == Some("127.0.0.1") && url.path() == "/tabula_sandbox",
        "use a local scratch container"
    );
    let db = temporary().await?;
    if !matches!(
        db.kind,
        Db::Postgres | Db::Mysql | Db::MariaDb | Db::Clickhouse
    ) {
        return Ok(());
    }
    ensure!(
        db.driver.list_tables(&db.namespace).await?.is_empty(),
        "use a fresh database"
    );
    let role = "tabula_temporary_qareader";
    let table = "role_test";
    let rights = BTreeSet::from(["SELECT".into()]);
    let mut draft = object::Draft::new(object::Kind::Table, String::new());
    draft.name = table.into();
    db.driver.execute_sql(&draft.sql(&db)?).await?;
    let create = access::sql_with_options(&db, Action::CreateRole, None, "", &rights, role, false)?;
    db.driver
        .execute_sql(&create)
        .await
        .context("create disposable role")?;
    let directory = access::list(&db).await?;
    let person = directory
        .entries
        .iter()
        .find(|u| u.name == role)
        .context("test role not found. Confirm permissions to view system catalogs")?;
    if db.kind == Db::Postgres {
        owner_holds_the_default_privileges(&db, &directory.entries, table).await?;
    }
    for action in [Action::Grant, Action::Revoke, Action::Drop] {
        let sql = access::sql_with_options(&db, action, Some(person), table, &rights, "", false)?;
        assert!(sql_splitter::is_write_statement_with_kind(
            &sql,
            Some(&db.kind)
        ));
        db.driver
            .execute_sql(&sql)
            .await
            .with_context(|| format!("execute {sql}"))?;
        if action == Action::Grant {
            let grants = person.grants(&db).await?;
            ensure!(
                grants.rows.iter().any(|r| r.join(" ").contains(table)),
                "granted table missing from privileges"
            );
        }
    }
    db.driver.execute_sql("DROP TABLE role_test").await?;
    Ok(())
}

/// PostgreSQL stores no privileges for an object until the first grant.
async fn owner_holds_the_default_privileges(
    db: &Source,
    users: &[Principal],
    table: &str,
) -> Result<()> {
    let owner = db.driver.execute_sql("SELECT current_user::text").await?;
    let Some(DbValue::Text(owner)) = owner
        .first()
        .and_then(|set| set.rows.first())
        .and_then(|row| row.first())
    else {
        anyhow::bail!("the server named no user");
    };
    let owner = users
        .iter()
        .find(|user| user.name == *owner)
        .context("owner")?;
    let token = CancellationToken::new();
    for (scope, right) in [(Scope::Tables, "DELETE"), (Scope::Database, "CONNECT")] {
        let matrix = Matrix::load(db, owner.clone(), scope.clone(), &token).await?;
        let object = matrix
            .objects
            .iter()
            .find(|object| scope == Scope::Database || object.name == table)
            .context("object")?;
        ensure!(
            object.privilege(right) == Grant::Allowed,
            "the owner has no {right} in {scope:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn session_actions_and_grants_are_not_read_only() -> Result<()> {
    let mut source = demo().await?;
    source.kind = Db::Postgres;
    let report = monitor::Report::new(
        vec!["pid".into()],
        vec![vec!["23".into()], vec!["5;DROP".into()]],
        std::time::Instant::now(),
    );
    for flag in [true, false] {
        let sql = report.statement(&source.kind, 0, flag)?;
        assert!(sql_splitter::is_write_statement_with_kind(
            &sql,
            Some(&source.kind)
        ));
        assert!(sql_splitter::is_unsafe_statement_with_kind(
            &sql,
            Some(&source.kind)
        ));
    }
    assert!(report.statement(&source.kind, 1, true).is_err());
    let account = access::Principal {
        name: "name\"x".into(),
        host: String::new(),
        category: "角色".into(),
        detail: String::new(),
    };
    let mut rights = BTreeSet::from(["SELECT".into()]);
    let sql = access::sql_with_options(
        &source,
        Action::Grant,
        Some(&account),
        "item\"s",
        &rights,
        "",
        false,
    )?;
    assert!(sql.contains("TO \"name\"\"x\""));
    assert!(sql_splitter::is_unsafe_statement_with_kind(
        &sql,
        Some(&source.kind)
    ));
    rights.insert("UNLISTED".into());
    assert!(
        access::sql_with_options(
            &source,
            Action::Grant,
            Some(&account),
            "items",
            &rights,
            "",
            false
        )
        .is_err()
    );
    Ok(())
}

pub(crate) async fn scratch(key: &str) -> Result<Source> {
    let uri = std::env::var(key)?;
    let url = url::Url::parse(&uri)?;
    ensure!(
        matches!(
            url.scheme(),
            "postgres" | "postgresql" | "mysql" | "mariadb" | "sqlserver" | "oracle" | "clickhouse"
        ) && url.host_str() == Some("127.0.0.1")
            && url.path()
                == if url.scheme() == "oracle" {
                    "/FREEPDB1"
                } else {
                    "/tabula_sandbox"
                }
            && url.port().is_some(),
        "this test only uses local disposable containers"
    );
    let db = connect_test(&uri).await?;
    ensure!(
        db.driver.list_tables(&db.namespace).await?.is_empty()
            && db.driver.list_views(&db.namespace).await?.is_empty(),
        "use an empty database"
    );
    Ok(db)
}
fn dest(db: &Source) -> changes::Destination {
    changes::Destination {
        db: db.clone(),
        label: "tabula_sandbox".into(),
        read_only: false,
    }
}

#[tokio::test]
#[ignore = "requires two different empty Docker instances started by scripts/docker-tests.py"]
async fn live_cross_engine_transfer_and_sync() -> Result<()> {
    use transfer::{Method, Request};

    use crate::db::value::DbValue;
    let from = scratch("TABULA_TEST_STUDIO_URI").await?;
    let to = scratch("TABULA_TEST_DESTINATION_URI").await?;
    ensure!(
        std::env::var("TABULA_TEST_STUDIO_URI")? != std::env::var("TABULA_TEST_DESTINATION_URI")?
    );
    let (binary, text, bytes, quoted) = match from.kind {
        Db::Postgres => (
            "BYTEA",
            "VARCHAR(90)",
            "decode('0001ff','hex')",
            "'珊瑚；O''Neil'",
        ),
        Db::SqlServer => (
            "VARBINARY(MAX)",
            "NVARCHAR(90)",
            "0x0001ff",
            "N'珊瑚；O''Neil'",
        ),
        Db::Oracle => (
            "BLOB",
            "VARCHAR(90)",
            "HEXTORAW('0001ff')",
            "'珊瑚；O''Neil'",
        ),
        _ => ("BLOB", "VARCHAR(90)", "X'0001ff'", "'珊瑚；O''Neil'"),
    };
    from.driver
        .execute_sql(&named(
            &from.kind,
            &format!(
                "CREATE TABLE tabula_from (shard INT NOT NULL,id BIGINT NOT NULL, title {text}, \
                 amount DECIMAL(23,5), payload {binary}, PRIMARY KEY(shard,id))"
            ),
        ))
        .await?;
    from.driver
        .execute_sql(&named(
            &from.kind,
            &format!(
                "INSERT INTO tabula_from VALUES \
                 (2,1,{quoted},1234567890123.00501,{bytes}),(2,2,NULL,NULL,NULL),(3,1,'C',0,NULL)"
            ),
        ))
        .await?;
    let mut request = Request {
        from: "tabula_from".into(),
        to: "tabula_dest".into(),
        method: Method::Create,
        mapping: vec![],
        insert: true,
        update: true,
        delete: false,
        limit: 1000,
    };
    let cancel = CancellationToken::new();
    let plan = request.prepare(&from, dest(&to), &cancel).await?;
    ensure!(
        plan.inserts == 3 && to.driver.list_tables(&to.namespace).await?.is_empty(),
        "preview touched the destination"
    );
    plan.apply().await.context("write cross-engine copy")?;
    let copy = to
        .rows(&named(
            &to.kind,
            "SELECT title,amount,payload FROM tabula_dest ORDER BY shard,id",
        ))
        .await?;
    assert_eq!(copy.rows.len(), 3);
    assert_eq!(copy.rows[0][0].display(), "珊瑚；O'Neil");
    assert_eq!(copy.rows[0][1].display(), "1234567890123.00501");
    assert_eq!(copy.rows[0][2], DbValue::Bytes(vec![0, 1, 255]));
    assert_eq!(copy.rows[1], [DbValue::Null, DbValue::Null, DbValue::Null]);
    request.method = Method::Sync;
    request.mapping = transfer::by_name(
        &from.schema(&request.from).await?,
        &to.schema(&request.to).await?,
        &to.kind,
    );
    let check = request.prepare(&from, dest(&to), &cancel).await?;
    ensure!(
        check.is_empty(),
        "initial sync is not idempotent: {}",
        check.sql(5)
    );
    to.driver
        .execute_sql(&named(
            &to.kind,
            "DELETE FROM tabula_dest WHERE shard=2 AND id=1",
        ))
        .await?;
    to.driver
        .execute_sql(&named(
            &to.kind,
            "UPDATE tabula_dest SET title='other' WHERE shard=3 AND id=1",
        ))
        .await?;
    to.driver
        .execute_sql(&named(
            &to.kind,
            "INSERT INTO tabula_dest (shard,id,title) VALUES (5,1,'keep')",
        ))
        .await?;
    let changes = request.prepare(&from, dest(&to), &cancel).await?;
    assert_eq!(
        (
            changes.inserts,
            changes.updates,
            changes.retained,
            changes.unchanged
        ),
        (1, 1, 1, 1)
    );
    to.driver
        .execute_sql(&named(
            &to.kind,
            "UPDATE tabula_dest SET title='changed' WHERE shard=3 AND id=1",
        ))
        .await?;
    ensure!(
        changes.apply().await.is_err(),
        "concurrent edit not detected"
    );
    ensure!(
        to.driver
            .count_rows("tabula_dest", Some(&named(&to.kind, "shard=2 AND id=1")),)
            .await?
            == 0,
        "stale preview did not roll back the earlier insert"
    );
    request.delete = true;
    let changes = request.prepare(&from, dest(&to), &cancel).await?;
    assert_eq!(
        (changes.inserts, changes.updates, changes.deletes),
        (1, 1, 1)
    );
    changes.apply().await?;
    ensure!(request.prepare(&from, dest(&to), &cancel).await?.is_empty());
    assert_eq!(to.driver.count_rows("tabula_dest", None).await?, 3);
    to.driver
        .execute_sql(&named(&to.kind, "DROP TABLE tabula_dest"))
        .await?;
    from.driver
        .execute_sql(&named(&from.kind, "DROP TABLE tabula_from"))
        .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires empty Docker database started by scripts/docker-tests.py"]
async fn live_file_exchange_and_masking() -> Result<()> {
    use crate::{
        db::value::DbValue,
        export::{ExportStream, StreamFormat},
        import::{self, ConflictStrategy},
    };
    let db = scratch("TABULA_TEST_STUDIO_URI").await?;
    let dir = tempfile::tempdir()?;
    let t = if db.kind == Db::SqlServer {
        "NVARCHAR(100)"
    } else {
        "VARCHAR(100)"
    };
    db.driver
        .execute_sql(&named(
            &db.kind,
            &format!(
                "CREATE TABLE qa_file (id INTEGER NOT NULL PRIMARY KEY, name {t} NOT NULL, email \
                 {t})"
            ),
        ))
        .await?;
    let csv = dir.path().join("people.tsv");
    tokio::fs::write(
        &csv,
        "id\tname\temail\n1\t林溪\tlin@example.org\n2\t林溪\t\n",
    )
    .await?;
    let (data, _) = import::load_file(
        &csv,
        import::FileOptions {
            empty_null: true,
            ..Default::default()
        },
    )?;
    let schema = db.schema("qa_file").await?;
    let mapping = import::default_mapping(&db.kind, &data.columns, &schema);
    let rows = import::apply_mapping(&data, &mapping)?;
    let sql = import::build_insert_statements(
        &db.kind,
        "qa_file",
        &rows.columns,
        &rows.rows,
        &schema,
        ConflictStrategy::Abort,
    )?;
    db.driver.ensure_atomic_import_target("qa_file").await?;
    db.driver.execute_transaction(&sql).await?;
    let set = db
        .rows(&named(
            &db.kind,
            "SELECT id,name,email FROM qa_file ORDER BY id",
        ))
        .await?;
    assert_eq!(set.rows[0][1].display(), "林溪");
    assert_eq!(set.rows[1][2], DbValue::Null);
    for format in [
        StreamFormat::Parquet,
        StreamFormat::Html,
        StreamFormat::Xml,
        StreamFormat::Ndjson,
    ] {
        let mut out = ExportStream::create(
            format,
            db.kind.clone(),
            "qa_file",
            dir.path().join(format!("export.{}", format.extension())),
        )?;
        out.write_page_cancellable(&set, None, None)?;
        let (r, _) = import::load_file(&out.finish()?, Default::default())?;
        let col = r
            .columns
            .iter()
            .position(|c| c == "name")
            .context("field missing")?;
        assert_eq!(r.rows[0][col].display(), "林溪");
        if format == StreamFormat::Html {
            assert_eq!(r.rows[1][2], DbValue::Null);
        }
        assert_eq!(r.rows.len(), 2);
    }
    let token = CancellationToken::new();
    let rules = synthesis::defaults(&schema, &db.kind, true);
    let mask = synthesis::mask(
        dest(&db),
        "qa_file",
        rules,
        Some("qa_masked".into()),
        &token,
    )
    .await?;
    mask.apply().await?;
    let rows = db
        .rows(&named(
            &db.kind,
            "SELECT name,email FROM qa_masked ORDER BY id",
        ))
        .await?;
    assert_ne!(rows.rows[0][0].display(), "林溪");
    assert_eq!(rows.rows[0][0], rows.rows[1][0]);
    assert_eq!(rows.rows[1][1], DbValue::Null);
    assert_eq!(
        db.rows(&named(&db.kind, "SELECT name FROM qa_file WHERE id=1"))
            .await?
            .rows[0][0]
            .display(),
        "林溪"
    );
    let gen_plan = synthesis::generate(
        dest(&db),
        "qa_file",
        synthesis::defaults(&schema, &db.kind, false),
        6,
        92,
        &token,
    )
    .await?;
    gen_plan.apply().await?;
    assert_eq!(db.driver.count_rows("qa_file", None).await?, 8);
    db.driver
        .execute_sql(&named(&db.kind, "DROP TABLE qa_masked"))
        .await?;
    let fixed = dir.path().join("people.fwf");
    let html = dir.path().join("report.html");
    tokio::fs::write(&fixed, "id  name  email\n9901关文    \n").await?;
    tokio::fs::write(
        &html,
        "<table><tr><th>name<th>id<th>email<tr><td>O&#39;Brien<td>9902<td>qa@example.org</table>",
    )
    .await?;
    for (path, options) in [
        (
            &fixed,
            import::FileOptions {
                fixed_widths: Some("4,6,*".parse()?),
                empty_null: true,
                ..Default::default()
            },
        ),
        (&html, import::FileOptions::default()),
    ] {
        let (data, _) = import::load_file(path, options)?;
        let mapping = import::default_mapping(&db.kind, &data.columns, &schema);
        let mapped = import::apply_mapping(&data, &mapping)?;
        let sql = import::build_insert_statements(
            &db.kind,
            "qa_file",
            &mapped.columns,
            &mapped.rows,
            &schema,
            ConflictStrategy::Abort,
        )?;
        db.driver.execute_transaction(&sql).await?;
    }
    let result = db
        .rows(&named(
            &db.kind,
            "SELECT name,email FROM qa_file WHERE id IN (9901,9902) ORDER BY id",
        ))
        .await?;
    assert_eq!(result.rows.len(), 2);
    assert_eq!(
        result.rows[0],
        [DbValue::Text("关文".into()), DbValue::Null]
    );
    assert_eq!(result.rows[1][0].display(), "O'Brien");
    db.driver
        .execute_sql(&named(&db.kind, "DROP TABLE qa_file"))
        .await?;
    Ok(())
}

/// Adapts test SQL written with upper case keywords and lower case names. Oracle folds unquoted
/// names to upper case, so each name is quoted, and two common types have another spelling. Its
/// foreign keys restrict deletes without a clause that says so. SQL Server reads other characters
/// only from national types and literals.
pub(crate) fn named(kind: &Db, sql: &str) -> String {
    if *kind == Db::SqlServer {
        let text = regex::Regex::new(r"N?'[^']*'|\b(?:VARCHAR|TEXT)\b").expect("test pattern");
        return text
            .replace_all(
                &sql.replace("ADD COLUMN", "ADD")
                    .replace(" ON DELETE RESTRICT", ""),
                |found: &regex::Captures| match &found[0] {
                    "VARCHAR" => "NVARCHAR".to_owned(),
                    "TEXT" => "NVARCHAR(MAX)".to_owned(),
                    text if text.starts_with('\'') && !text.is_ascii() => format!("N{text}"),
                    other => other.to_owned(),
                },
            )
            .into_owned();
    }
    if *kind != Db::Oracle {
        return sql.to_owned();
    }
    let token =
        regex::Regex::new(r#"'[^']*'|"[^"]*"|[A-Za-z_][A-Za-z0-9_]*"#).expect("test pattern");
    token
        .replace_all(
            &sql.replace("ADD COLUMN", "ADD")
                .replace(" ON DELETE RESTRICT", ""),
            |found: &regex::Captures| match &found[0] {
                "BIGINT" => "NUMBER(19)".to_owned(),
                "TEXT" => "CLOB".to_owned(),
                name if name.starts_with(|c: char| c.is_ascii_lowercase()) => format!("\"{name}\""),
                other => other.to_owned(),
            },
        )
        .into_owned()
}

/// The connection may still hold the statement that it prepared for the old columns.
async fn empty_page_follows_the_table(db: &Source) -> Result<()> {
    let table = db.object("no_rows");
    let quote = |name| quote_identifier(&db.kind, name);
    let (id, note) = (quote("id"), quote("note"));
    let add = db.kind.design()?.rules().add_column;
    db.driver
        .execute_sql(&format!("CREATE TABLE {table}({id} INT PRIMARY KEY)"))
        .await?;
    let page = PageQueryRequest {
        table: "no_rows".into(),
        schema: Some(db.namespace.clone()),
        limit: 2,
        offset: 0,
        order_by: Vec::new(),
        where_clause: None,
    };
    for (change, expected) in [
        (format!("{add} {note} VARCHAR(20)"), vec!["id", "note"]),
        (format!("DROP COLUMN {note}"), vec!["id"]),
    ] {
        db.driver.query_page(page.clone()).await?;
        db.driver
            .execute_sql(&format!("ALTER TABLE {table} {change}"))
            .await?;
        let changed = db.driver.query_page(page.clone()).await?;
        let names = changed.columns.iter().map(|column| column.name.as_str());
        assert_eq!(names.collect::<Vec<_>>(), expected);
    }
    db.driver
        .execute_sql(&format!("DROP TABLE {table}"))
        .await?;
    Ok(())
}

async fn concurrent_grid_writes(db: Source, other: Arc<dyn DatabaseDriver>) -> Result<()> {
    use crate::{
        db::StaleRow,
        import::{build_delete_row_statement, build_update_row_statement},
    };
    let kind = &db.kind;
    let (blob, bytes, other_bytes, json) = match kind {
        Db::Postgres => (
            "BYTEA",
            "decode('00ff','hex')",
            "decode('00fe','hex')",
            "JSON",
        ),
        Db::Mysql | Db::MariaDb => ("BLOB", "X'00ff'", "X'00fe'", "JSON"),
        Db::Sqlite => ("BLOB", "X'00ff'", "X'00fe'", "TEXT"),
        Db::Oracle => ("BLOB", "HEXTORAW('00ff')", "HEXTORAW('00fe')", "JSON"),
        Db::SqlServer => ("VARBINARY(MAX)", "0x00ff", "0x00fe", "NVARCHAR(MAX)"),
        _ => anyhow::bail!("unexpected test driver"),
    };
    let name = "grid_lock_items";
    let sql = format!(
        r#"
        CREATE TABLE {name} (tenant VARCHAR(24) NOT NULL, id INT NOT NULL, label VARCHAR(36) NOT NULL,
            note VARCHAR(90), payload {blob}, amount DECIMAL(18,4), meta {json}, PRIMARY KEY(tenant,id));
        INSERT INTO {name} VALUES
        ('east',1,'First',NULL,{bytes},10.2345,'{{"test": true, "label": "北京"}}'),
        ('east',2,'Second',NULL,{bytes},19.2000,'{{"test": false}}');
    "#
    );
    db.driver.execute_sql(&named(kind, &sql)).await?;
    let schema = db.schema(name).await?;
    let page = PageQueryRequest {
        table: name.into(),
        schema: Some(db.namespace.clone()),
        limit: 2,
        offset: 0,
        order_by: vec![("id".into(), false)],
        where_clause: None,
    };
    let original = db.driver.query_page(page.clone()).await?;
    let cols = original
        .columns
        .iter()
        .map(|c| c.name.clone())
        .collect::<Vec<_>>();
    assert_eq!(original.rows[0][2].display(), "First");
    let mut a = original.rows[0].clone();
    let mut b = original.rows[1].clone();
    a[2] = DbValue::Text("draft a".into());
    b[2] = DbValue::Text("draft b".into());
    let update_a = build_update_row_statement(kind, name, &cols, &original.rows[0], &a, &schema)?;
    let update_b = build_update_row_statement(kind, name, &cols, &original.rows[1], &b, &schema)?;
    let delete_b = build_delete_row_statement(kind, name, &cols, &original.rows[1], &schema)?;
    let batch = [update_a, update_b];
    for (edit, revert) in [
        ("label='second'".to_string(), "label='Second'".to_string()),
        ("note='另一位编辑者'".into(), "note=NULL".into()),
        (format!("payload={other_bytes}"), format!("payload={bytes}")),
        ("amount=19.2001".into(), "amount=19.2000".into()),
        (
            "meta='{\"test\":true}'".into(),
            "meta='{\"test\": false}'".into(),
        ),
    ] {
        other
            .execute_sql(&named(
                &db.kind,
                &format!("UPDATE {name} SET {edit} WHERE id=2"),
            ))
            .await?;
        let error = db
            .driver
            .execute_transaction(&batch)
            .await
            .expect_err("stale update succeeded");
        ensure!(error.is::<StaleRow>(), "{edit}: {error:#}");
        assert_eq!(
            crate::import::error_row_index(&format!("{error:#}"), 2),
            Some(1),
            "{error:#}"
        );
        let error = db
            .driver
            .execute_transaction(std::slice::from_ref(&delete_b))
            .await
            .expect_err("stale deletion succeeded");
        ensure!(error.is::<StaleRow>(), "{edit}: {error:#}");
        let refreshed = db.driver.query_page(page.clone()).await?;
        assert_eq!(refreshed.rows.len(), 2);
        assert_eq!(
            refreshed.rows[0], original.rows[0],
            "prior write was not rolled back"
        );
        assert_ne!(refreshed.rows[1], original.rows[1]);
        other
            .execute_sql(&named(
                &db.kind,
                &format!("UPDATE {name} SET {revert} WHERE id=2"),
            ))
            .await?;
    }
    assert_eq!(db.driver.execute_transaction(&batch).await?, 2);
    let refreshed = db.driver.query_page(page).await?;
    assert_eq!(&*refreshed.rows, &[a, b]);
    let last = build_delete_row_statement(kind, name, &cols, &refreshed.rows[1], &schema)?;
    assert_eq!(db.driver.execute_transaction(&[last]).await?, 1);
    db.driver
        .execute_sql(&named(&db.kind, "DROP TABLE grid_lock_items"))
        .await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_stale_grid_writes_are_atomic_across_connections() -> Result<()> {
    let home = tempfile::tempdir()?;
    let path = home.path().join("shared.sqlite");
    let file = path.to_str().unwrap();
    let driver = Arc::new(crate::engine::sqlite::driver::SqliteDriver::open(file)?);
    let other = Arc::new(crate::engine::sqlite::driver::SqliteDriver::open(file)?);
    concurrent_grid_writes(
        Source {
            driver,
            kind: Db::Sqlite,
            namespace: "main".into(),
        },
        other,
    )
    .await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL, MySQL or MariaDB container only"]
async fn live_stale_grid_writes_are_atomic_across_connections() -> Result<()> {
    let db = scratch("TABULA_TEST_STUDIO_URI").await?;
    empty_page_follows_the_table(&db).await?;
    concurrent_grid_writes(db, temporary().await?.driver).await
}

/// The profiler reports the stages of the chosen query, on the same session.
#[tokio::test]
#[ignore = "requires MySQL or MariaDB started by scripts/docker-tests.py"]
async fn live_mysql_statement_profile() -> Result<()> {
    let db = temporary().await?;
    let sql = explain::profile_sql(&db.kind, "SELECT SLEEP(0.2) AS waited")?;
    let sets = db.driver.execute_sql(&sql).await?;
    let stages = sets
        .iter()
        .find(|set| set.columns.iter().any(|c| c.name == "Duration"))
        .context("no profile")?;
    let slowest = stages
        .rows
        .iter()
        .filter_map(|row| row.get(1)?.display().parse::<f64>().ok())
        .fold(0., f64::max);
    ensure!((0.19..2.).contains(&slowest), "{slowest}");
    for refused in ["DELETE FROM t", "SELECT 1; SELECT 2", ""] {
        ensure!(explain::profile_sql(&db.kind, refused).is_err());
    }
    Ok(())
}

/// Everything here goes to the driver without the check of the words, because that check cannot see
/// what a function does.
#[tokio::test]
#[ignore = "requires a disposable server from scripts/docker-tests.py"]
async fn live_read_only_queries_cannot_write() -> Result<()> {
    let db = temporary().await?;
    let run = |sql: &'static str| {
        let driver = db.driver.clone();
        async move { driver.execute_object_sql(sql).await.context(sql) }
    };
    let (make, refused): (&[&str], &[&str]) = match db.kind {
        Db::Postgres => (READ_ONLY_POSTGRES, REFUSED_BY_POSTGRES),
        Db::Mysql | Db::MariaDb => (READ_ONLY_MYSQL, REFUSED_BY_MYSQL),
        Db::Clickhouse => (READ_ONLY_CLICKHOUSE, REFUSED_BY_CLICKHOUSE),
        _ => anyhow::bail!("no read-only session"),
    };
    for sql in make {
        run(sql).await?;
    }
    let common = [
        "INSERT INTO ro_t VALUES (100)",
        "SELECT 1; INSERT INTO ro_t VALUES (100)",
        "COMMIT; INSERT INTO ro_t VALUES (100)",
        "DROP TABLE ro_t",
        "CREATE TABLE ro_new (id INT)",
        "TRUNCATE TABLE ro_t",
    ];
    for sql in common.iter().chain(refused) {
        let result = db.driver.read_only_query(sql, 10).await;
        ensure!(result.is_err(), "was not refused: {sql}: {result:?}");
    }
    let read = |sql: &'static str, limit| {
        let driver = db.driver.clone();
        let kind = db.kind.clone();
        async move {
            let sql = read_statement(&kind, sql)?;
            driver.read_only_query(&sql, limit).await
        }
    };
    let (all, more) = read("SELECT id FROM ro_t ORDER BY id", 10).await?;
    let ids = all.rows.iter().map(|row| row[0].display().to_string());
    ensure!(ids.collect::<Vec<_>>() == ["1", "2", "3"], "{all:?}");
    ensure!(!more && all.columns[0].name == "id");
    let (first, more) = read("SELECT id FROM ro_t ORDER BY id", 2).await?;
    ensure!(first.rows.len() == 2 && more);
    let (none, more) = read("SELECT id AS found FROM ro_t WHERE id > 50", 2).await?;
    ensure!(none.rows.is_empty() && !more && none.columns[0].name == "found");
    for sql in ["SELECT nothing FROM ro_t", "SELECT FROM WHERE"] {
        ensure!(read(sql, 2).await.is_err(), "{sql}");
    }
    // The plan is read in the same session.
    let sql = "SELECT id FROM ro_t WHERE id = 2";
    let command = explain::explain_sql(&db.kind, sql, false)?;
    let (plan, _) = db.driver.read_only_query(&command, 500).await?;
    let text = explain::render_plan(&db.kind, &[plan]);
    ensure!(text.is_some_and(|text| text.contains("ro_t")), "{command}");
    // The first rows of an endless result come at once, and the driver can be used again.
    let started = std::time::Instant::now();
    let endless = match db.kind {
        Db::Postgres => "SELECT a.oid FROM pg_class a, pg_class b, pg_class c, pg_class d",
        Db::Clickhouse => "SELECT number FROM system.numbers",
        _ => "SELECT a.id FROM ro_big a, ro_big b, ro_big c, ro_big d",
    };
    let (rows, more) = read(endless, 5).await?;
    ensure!(rows.rows.len() == 5 && more);
    // A query that is at work can be stopped.
    let slow = match db.kind {
        Db::Postgres => "SELECT pg_sleep(60)",
        Db::Clickhouse => "SELECT count() FROM system.numbers WHERE number % 7 = 8",
        _ => "SELECT SLEEP(60)",
    };
    let work = read(slow, 5);
    tokio::pin!(work);
    let early = tokio::time::timeout(std::time::Duration::from_secs(2), &mut work).await;
    ensure!(early.is_err(), "the slow query has ended: {early:?}");
    db.driver.cancel_running_query().await?;
    // MySQL ends SLEEP without an error, so only the time counts.
    let _ = tokio::time::timeout(std::time::Duration::from_secs(10), work).await?;
    ensure!(started.elapsed().as_secs() < 30, "{:?}", started.elapsed());
    let (after, _) = read("SELECT COUNT(*) FROM ro_t", 5).await?;
    ensure!(after.rows[0][0].display() == "3", "{after:?}");
    // The session of the editor can still write.
    run("INSERT INTO ro_t VALUES (4)").await?;
    // Later tests need an empty database.
    run("DROP TABLE ro_t").await?;
    if db.kind.is_mysql_family() {
        run("DROP TABLE ro_big").await?;
        run("DROP TABLE ro_myisam").await?;
    }
    Ok(())
}

/// Runs a statement and answers when it asks. `meanwhile` runs before the answer.
async fn write_and_decide(
    db: &Source,
    sql: &str,
    transaction: bool,
    keep: bool,
    meanwhile: Option<&str>,
) -> Result<(Option<u64>, Result<Written>)> {
    let (decision, judge) = decision();
    let write = Write {
        sql: sql.to_owned(),
        transaction,
    };
    let answer = async {
        let affected = judge.affected.await.ok();
        if affected.is_some()
            && let Some(sql) = meanwhile
        {
            db.driver.execute_sql(sql).await?;
        }
        let _ = judge.keep.send(keep);
        anyhow::Ok(affected)
    };
    let (done, affected) = tokio::join!(db.driver.write_statement(write, decision), answer);
    Ok((affected?, done))
}

/// Rows, rollbacks, refusals and lost connections of statements that the agent runs.
#[tokio::test]
#[ignore = "requires a disposable server from scripts/docker-tests.py"]
async fn live_writes_wait_for_a_decision() -> Result<()> {
    let db = temporary().await?;
    let postgres = db.kind == Db::Postgres;
    let run = |sql: &'static str| {
        let driver = db.driver.clone();
        async move { driver.execute_sql(sql).await.context(sql) }
    };
    let ids = || async {
        let sets = db
            .driver
            .execute_sql("SELECT id FROM wr_t ORDER BY id")
            .await?;
        let rows = sets.iter().flat_map(|set| set.rows.iter());
        anyhow::Ok(rows.map(|row| row[0].display()).collect::<Vec<_>>())
    };
    run("CREATE TABLE wr_t (id INT PRIMARY KEY, note VARCHAR(20))").await?;
    run("INSERT INTO wr_t VALUES (1, 'a'), (2, 'a'), (3, 'b')").await?;
    let committed = |affected| Written::Committed { affected };
    // Rows that match count, also when they already have the value.
    let update = "UPDATE wr_t SET note = 'a' WHERE id < 3";
    let (asked, done) = write_and_decide(&db, update, true, true, None).await?;
    ensure!(asked == Some(2) && done? == committed(2));
    let delete = "DELETE FROM wr_t WHERE id IN (2, 3)";
    let seen = "INSERT INTO wr_t VALUES (9, 'other session')";
    let (asked, done) = write_and_decide(&db, delete, true, false, Some(seen)).await?;
    let done = done?;
    ensure!(
        asked == Some(2) && done == Written::RolledBack { complete: true },
        "{asked:?} {done:?}"
    );
    ensure!(ids().await? == ["1", "2", "3", "9"]);
    // The server refuses these, and nothing stays.
    for sql in [
        "INSERT INTO wr_t VALUES (10, 'x'), (1, 'twice')",
        "INSERT INTO wr_t VALUES (11, 'x'); INSERT INTO wr_t VALUES (12, 'x')",
        "UPDATE wr_none SET id = 1",
    ] {
        for transaction in [true, false] {
            let (_, done) = write_and_decide(&db, sql, transaction, true, None).await?;
            ensure!(done.is_err(), "{sql}: {done:?}");
        }
    }
    ensure!(ids().await? == ["1", "2", "3", "9"]);
    let (asked, done) = write_and_decide(
        &db,
        "CREATE INDEX wr_i ON wr_t (note)",
        postgres,
        false,
        None,
    )
    .await?;
    if postgres {
        ensure!(asked.is_some() && done? == Written::RolledBack { complete: true });
        run("CREATE INDEX wr_i ON wr_t (note)").await?;
        let alone = "CREATE INDEX CONCURRENTLY wr_j ON wr_t (note)";
        let (_, done) = write_and_decide(&db, alone, true, true, None).await?;
        ensure!(done.is_err());
        let (asked, done) = write_and_decide(&db, alone, false, true, None).await?;
        ensure!(asked.is_none() && matches!(done?, Written::Committed { .. }));
        db.driver.ensure_atomic_import_target("wr_t").await?;
    } else {
        ensure!(asked.is_none() && matches!(done?, Written::Committed { .. }));
        run("CREATE TABLE wr_old (id INT) ENGINE = MyISAM").await?;
        db.driver.ensure_atomic_import_target("wr_t").await?;
        let old = db.driver.ensure_atomic_import_target("wr_old").await;
        ensure!(old.is_err());
        let sql = "INSERT INTO wr_old VALUES (1)";
        let (_, done) = write_and_decide(&db, sql, true, false, None).await?;
        ensure!(done? == Written::RolledBack { complete: false });
    }
    // The connection is lost before the COMMIT: nobody can tell, although nothing has changed.
    let kill = if postgres {
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = current_database() \
         AND state = 'idle in transaction'"
            .to_owned()
    } else {
        let sql = "SELECT MAX(id) FROM information_schema.processlist WHERE db = DATABASE() AND \
                   command = 'Sleep'";
        // The session that writes is the newest one.
        run("SELECT 1").await?;
        sql.to_owned()
    };
    let (decided, judge) = decision();
    let write = Write {
        sql: delete.to_owned(),
        transaction: true,
    };
    let answer = async {
        judge.affected.await?;
        let sets = db.driver.execute_sql(&kill).await?;
        if !postgres {
            let id = sets[0].rows[0][0].display();
            db.driver.execute_sql(&format!("KILL {id}")).await?;
        }
        let _ = judge.keep.send(true);
        anyhow::Ok(())
    };
    let (done, answered) = tokio::join!(db.driver.write_statement(write, decided), answer);
    answered?;
    ensure!(matches!(done, Ok(Written::Unknown { .. })), "{done:?}");
    ensure!(ids().await? == ["1", "2", "3", "9"]);
    // A statement that is at work can be stopped, and then has changed nothing.
    let slow = if postgres {
        "UPDATE wr_t SET note = 'slow' WHERE id > 0 AND pg_sleep(20) IS NOT NULL"
    } else {
        "UPDATE wr_t SET note = 'slow' WHERE id > 0 AND SLEEP(20) = 0"
    };
    for transaction in [true, false] {
        let started = std::time::Instant::now();
        let work = write_and_decide(&db, slow, transaction, false, None);
        tokio::pin!(work);
        let early = tokio::time::timeout(std::time::Duration::from_secs(1), &mut work).await;
        ensure!(early.is_err(), "the slow statement has ended");
        db.driver.cancel_running_query().await?;
        let (_, done) = tokio::time::timeout(std::time::Duration::from_secs(10), work).await??;
        ensure!(!matches!(done, Ok(Written::Unknown { .. })), "{done:?}");
        ensure!(started.elapsed().as_secs() < 15);
    }
    let sets = run("SELECT COUNT(*) FROM wr_t WHERE note = 'slow'").await?;
    ensure!(sets[0].rows[0][0].display() == "0");
    // Later tests need an empty database.
    run("DROP TABLE wr_t").await?;
    if !postgres {
        run("DROP TABLE wr_old").await?;
    }
    Ok(())
}

const READ_ONLY_POSTGRES: &[&str] = &[
    "CREATE TABLE ro_t (id INT)",
    "INSERT INTO ro_t VALUES (1), (2), (3)",
    "CREATE SEQUENCE ro_s",
    "CREATE FUNCTION ro_write() RETURNS INT LANGUAGE plpgsql AS $$ BEGIN INSERT INTO ro_t VALUES \
     (100); RETURN 1; END $$",
    "CREATE FUNCTION ro_unlock() RETURNS INT LANGUAGE plpgsql AS $$ BEGIN PERFORM \
     set_config('transaction_read_only', 'off', true); INSERT INTO ro_t VALUES (100); RETURN 1; \
     END $$",
    "CREATE FUNCTION ro_unlock_set() RETURNS INT LANGUAGE plpgsql AS $$ BEGIN SET TRANSACTION \
     READ WRITE; INSERT INTO ro_t VALUES (100); RETURN 1; END $$",
    "CREATE FUNCTION ro_lies() RETURNS INT IMMUTABLE LANGUAGE plpgsql AS $$ BEGIN INSERT INTO \
     ro_t VALUES (100); RETURN 1; END $$",
    "CREATE PROCEDURE ro_commit() LANGUAGE plpgsql AS $$ BEGIN COMMIT; INSERT INTO ro_t VALUES \
     (100); END $$",
];
const REFUSED_BY_POSTGRES: &[&str] = &[
    "WITH x AS (INSERT INTO ro_t VALUES (100) RETURNING id) SELECT * FROM x",
    "SELECT ro_write()",
    "SELECT ro_unlock()",
    "SELECT ro_unlock_set()",
    "SELECT ro_lies()",
    "EXPLAIN SELECT ro_lies()",
    "EXPLAIN ANALYZE INSERT INTO ro_t VALUES (100)",
    "CALL ro_commit()",
    "DO $$ BEGIN INSERT INTO ro_t VALUES (100); END $$",
    "SELECT nextval('ro_s')",
    "SELECT id INTO ro_new FROM ro_t",
    "SELECT id FROM ro_t FOR UPDATE",
    "SELECT lo_create(0)",
    "SELECT set_config('transaction_read_only', 'off', false); INSERT INTO ro_t VALUES (100)",
];
const READ_ONLY_MYSQL: &[&str] = &[
    "CREATE TABLE ro_t (id INT)",
    "INSERT INTO ro_t VALUES (1), (2), (3)",
    "CREATE TABLE ro_big AS SELECT 1 AS id UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT \
     4",
    "INSERT INTO ro_big SELECT a.id FROM ro_big a, ro_big b, ro_big c, ro_big d",
    "CREATE TABLE ro_myisam (id INT) ENGINE=MyISAM",
    "CREATE FUNCTION ro_write() RETURNS INT BEGIN INSERT INTO ro_t VALUES (100); RETURN 1; END",
    "CREATE FUNCTION ro_write_myisam() RETURNS INT BEGIN INSERT INTO ro_myisam VALUES (100); \
     RETURN 1; END",
    "CREATE FUNCTION ro_unlock() RETURNS INT BEGIN SET SESSION TRANSACTION READ WRITE; INSERT \
     INTO ro_t VALUES (100); RETURN 1; END",
];
const REFUSED_BY_MYSQL: &[&str] = &[
    "SELECT ro_write()",
    "SELECT ro_write_myisam()",
    "SELECT ro_unlock()",
    "INSERT INTO ro_myisam VALUES (100)",
    "START TRANSACTION READ WRITE; INSERT INTO ro_t VALUES (100)",
    "UPDATE ro_t SET id = 100",
    "ANALYZE TABLE ro_t; INSERT INTO ro_t VALUES (100)",
];
const READ_ONLY_CLICKHOUSE: &[&str] = &[
    "CREATE TABLE ro_t (id Int32) ENGINE = MergeTree ORDER BY id",
    "INSERT INTO ro_t VALUES (1), (2), (3)",
];
const REFUSED_BY_CLICKHOUSE: &[&str] = &[
    "SELECT 1 SETTINGS readonly = 0",
    "SET readonly = 0",
    "INSERT INTO ro_t SELECT 100 SETTINGS readonly = 0",
    "INSERT INTO FUNCTION file('ro.csv', 'CSV', 'a Int32') VALUES (1)",
    "SELECT * FROM url('http://127.0.0.1:8123/?query=SELECT+1', 'CSV', 'a Int32')",
    "SELECT * FROM file('ro.csv', 'CSV', 'a Int32')",
    "SELECT * FROM remote('127.0.0.1', system.one)",
    "ALTER TABLE ro_t DELETE WHERE 1",
    "SYSTEM FLUSH LOGS",
];
