//! The optional network checks require an explicit, disposable URI. They
//! never use the application's saved connections, history, or keychain.
use std::collections::BTreeSet;

use DatabaseKind as Db;

use super::{access::Action, monitor::Topic, *};
use crate::{
    config::connection::ConnectionConfig,
    db::{
        clickhouse::ClickHouseDriver, mongodb::MongoDriver, network::NetworkDriver,
        redis::RedisDriver, sql_splitter, sqlserver::SqlServerDriver,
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
        Db::Postgres | Db::Mysql => Arc::new(NetworkDriver::connect(&config, pass, None).await?),
        Db::SqlServer => Arc::new(SqlServerDriver::connect(&config, pass, None).await?),
        Db::Redis => Arc::new(RedisDriver::connect(&config, pass, None).await?),
        Db::Clickhouse => Arc::new(ClickHouseDriver::connect(&config, pass, None).await?),
        Db::MongoDb => Arc::new(MongoDriver::connect(&config, pass, None).await?),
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
    for &topic in Topic::available(&db.kind) {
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
    if matches!(db.kind, Db::Mysql | Db::Postgres | Db::Clickhouse) {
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
    if !matches!(db.kind, Db::Postgres | Db::Mysql | Db::Clickhouse) {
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
    let create = access::sql(&db, Action::CreateRole, None, "", &rights, role)?;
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
    for action in [Action::Grant, Action::Revoke, Action::Drop] {
        let sql = access::sql(&db, action, Some(person), table, &rights, "")?;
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
    let sql = access::sql(
        &source,
        Action::Grant,
        Some(&account),
        "item\"s",
        &rights,
        "",
    )?;
    assert!(sql.contains("TO \"name\"\"x\""));
    assert!(sql_splitter::is_unsafe_statement_with_kind(
        &sql,
        Some(&source.kind)
    ));
    rights.insert("UNLISTED".into());
    assert!(access::sql(&source, Action::Grant, Some(&account), "items", &rights, "").is_err());
    Ok(())
}

pub(crate) async fn scratch(key: &str) -> Result<Source> {
    let uri = std::env::var(key)?;
    let url = url::Url::parse(&uri)?;
    ensure!(
        matches!(
            url.scheme(),
            "postgres" | "postgresql" | "mysql" | "mariadb" | "sqlserver"
        ) && url.host_str() == Some("127.0.0.1")
            && url.path() == "/tabula_sandbox"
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
        _ => ("BLOB", "VARCHAR(90)", "X'0001ff'", "'珊瑚；O''Neil'"),
    };
    from.driver
        .execute_sql(&format!(
            "CREATE TABLE tabula_from (shard INT NOT NULL,id BIGINT NOT NULL, title {text}, \
             amount DECIMAL(23,5), payload {binary}, PRIMARY KEY(shard,id))"
        ))
        .await?;
    from.driver
        .execute_sql(&format!(
            "INSERT INTO tabula_from VALUES \
             (2,1,{quoted},1234567890123.00501,{bytes}),(2,2,NULL,NULL,NULL),(3,1,'C',0,NULL)"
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
        .rows("SELECT title,amount,payload FROM tabula_dest ORDER BY shard,id")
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
        .execute_sql("DELETE FROM tabula_dest WHERE shard=2 AND id=1")
        .await?;
    to.driver
        .execute_sql("UPDATE tabula_dest SET title='other' WHERE shard=3 AND id=1")
        .await?;
    to.driver
        .execute_sql("INSERT INTO tabula_dest (shard,id,title) VALUES (5,1,'keep')")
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
        .execute_sql("UPDATE tabula_dest SET title='changed' WHERE shard=3 AND id=1")
        .await?;
    ensure!(
        changes.apply().await.is_err(),
        "concurrent edit not detected"
    );
    ensure!(
        to.driver
            .count_rows("tabula_dest", Some("shard=2 AND id=1"))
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
    to.driver.execute_sql("DROP TABLE tabula_dest").await?;
    from.driver.execute_sql("DROP TABLE tabula_from").await?;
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
        .execute_sql(&format!(
            "CREATE TABLE qa_file (id INTEGER NOT NULL PRIMARY KEY, name {t} NOT NULL, email {t})"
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
        .rows("SELECT id,name,email FROM qa_file ORDER BY id")
        .await?;
    assert_eq!(set.rows[0][1].display(), "林溪");
    assert_eq!(set.rows[1][2], DbValue::Null);
    for format in [
        StreamFormat::Parquet,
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
        .rows("SELECT name,email FROM qa_masked ORDER BY id")
        .await?;
    assert_ne!(rows.rows[0][0].display(), "林溪");
    assert_eq!(rows.rows[0][0], rows.rows[1][0]);
    assert_eq!(rows.rows[1][1], DbValue::Null);
    assert_eq!(
        db.rows("SELECT name FROM qa_file WHERE id=1").await?.rows[0][0].display(),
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
    db.driver.execute_sql("DROP TABLE qa_masked").await?;
    db.driver.execute_sql("DROP TABLE qa_file").await?;
    Ok(())
}

async fn concurrent_grid_writes(db: Source, other: Arc<dyn DatabaseDriver>) -> Result<()> {
    use crate::{
        db::{PageQueryRequest, StaleRow},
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
        Db::Mysql => ("BLOB", "X'00ff'", "X'00fe'", "JSON"),
        Db::Sqlite => ("BLOB", "X'00ff'", "X'00fe'", "TEXT"),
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
    db.driver.execute_sql(&sql).await?;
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
            .execute_sql(&format!("UPDATE {name} SET {edit} WHERE id=2"))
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
            .execute_sql(&format!("UPDATE {name} SET {revert} WHERE id=2"))
            .await?;
    }
    assert_eq!(db.driver.execute_transaction(&batch).await?, 2);
    let refreshed = db.driver.query_page(page).await?;
    assert_eq!(&*refreshed.rows, &[a, b]);
    let last = build_delete_row_statement(kind, name, &cols, &refreshed.rows[1], &schema)?;
    assert_eq!(db.driver.execute_transaction(&[last]).await?, 1);
    db.driver.execute_sql("DROP TABLE grid_lock_items").await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_stale_grid_writes_are_atomic_across_connections() -> Result<()> {
    let home = tempfile::tempdir()?;
    let path = home.path().join("shared.sqlite");
    let file = path.to_str().unwrap();
    let driver = Arc::new(crate::db::sqlite::SqliteDriver::open(file)?);
    let other = Arc::new(crate::db::sqlite::SqliteDriver::open(file)?);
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
    concurrent_grid_writes(db, temporary().await?.driver).await
}
