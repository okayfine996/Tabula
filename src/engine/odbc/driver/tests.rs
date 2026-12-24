use tokio_util::sync::CancellationToken;

use super::*;

#[test]
fn odbc_profiles_store_a_dsn_but_never_driver_paths_or_secrets() -> Result<()> {
    let p = ConnectionConfig::from_uri(
        "dsn",
        "odbc://report:p%40ss@localhost/Shipping%20East?schema=Shop",
    )?;
    assert_eq!(p.kind, DatabaseKind::Odbc);
    assert_eq!(p.database.as_deref(), Some("Shipping East"));
    assert_eq!(p.catalog_namespace(), "Shop");
    assert!(!toml::to_string(&p)?.contains("p@ss"));
    for input in [
        "odbc:///x?Driver=/tmp/path",
        "odbc:///foo%3BPWD%3Dx",
        "odbc:///..%2Ffile",
        "odbc:///a%00b",
        "odbc://server.example/dsn",
        "odbc://localhost/",
    ] {
        assert!(ConnectionConfig::from_uri("bad", input).is_err(), "{input}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires scripts/docker-tests.py --odbc-postgres-driver"]
async fn live_odbc_postgres_catalog_paging_and_import() -> Result<()> {
    let dsn = std::env::var("TABULA_TEST_ODBC_DSN")?;
    ensure!(dsn == "TabulaDocker" && std::env::var_os("ODBCSYSINI").is_some());
    let source = crate::studio::checks::scratch("TABULA_TEST_STUDIO_URI").await?;
    ensure!(source.kind == DatabaseKind::Postgres);
    let uri = url::Url::parse(&std::env::var("TABULA_TEST_STUDIO_URI")?)?;
    let sources = sources().await?;
    ensure!(
        sources.iter().any(|(k, _)| k == &dsn),
        "temporary DSN not listed"
    );
    let mut profile = ConnectionConfig::from_uri("qa", "odbc://qa@localhost/TabulaDocker")?;
    profile.read_only = true;
    let db = OdbcDriver::connect(&profile, uri.password()).await?;
    assert!(db.ping().await?.version.contains("PostgreSQL"));
    ensure!(db.current_schema().await?.as_deref() == Some("public"));
    assert!(db.list_schemas().await?.contains(&"public".into()));
    source.driver.execute_sql(r#"CREATE TABLE orders (id INTEGER PRIMARY KEY, note TEXT, amount DECIMAL(30,4), data BYTEA);
        INSERT INTO orders VALUES (1,'华南🥑',12345678901234567890.1234,decode('000001ff','hex')), (2,'',0,NULL), (3, NULL, NULL,decode('','hex'));
        CREATE VIEW order_view AS SELECT id FROM orders;
        CREATE TABLE "weird.%_""name" (id INTEGER PRIMARY KEY, parent INTEGER REFERENCES orders(id));
        INSERT INTO "weird.%_""name" VALUES (1, 3);"#).await?;
    let check = async {
        let names = db.list_tables("public").await?;
        let special = "weird.%_\"name";
        ensure!(
            names.contains(&"orders".into()) && names.contains(&special.to_owned()),
            "tables {names:?}"
        );
        ensure!(
            db.list_views("public")
                .await?
                .contains(&"order_view".into())
        );
        assert_eq!(db.count_rows("orders", Some("id>=2")).await?, 2);
        assert_eq!(db.count_rows(special, None).await?, 1);
        ensure!(
            db.count_rows("orders", Some("true; DELETE FROM orders"))
                .await
                .is_err()
        );
        let schema = db.describe_table("public", special).await?;
        ensure!(
            schema.columns.len() == 2 && schema.columns[0].primary_key,
            "columns {:?}",
            schema.columns
        );
        ensure!(
            schema.foreign_keys.len() == 1 && schema.foreign_keys[0].referenced_table == "orders",
            "foreign keys {:?}",
            schema.foreign_keys
        );
        let page = db
            .query_page(PageQueryRequest {
                table: "orders".into(),
                schema: Some("public".into()),
                order_by: vec![("id".into(), true)],
                limit: 1,
                offset: 1,
                where_clause: None,
            })
            .await?;
        assert_eq!(page.rows[0][0], DbValue::Int(2));
        assert_eq!(page.rows[0][1], DbValue::Text(String::new()));
        assert_eq!(page.rows[0][3], DbValue::Null);
        let values = db
            .execute_sql("SELECT id,note,amount,data FROM orders ORDER BY id; SELECT 2 AS num")
            .await?;
        assert_eq!(values.len(), 2);
        assert_eq!(values[0].rows[0][1].display(), "华南🥑");
        assert_eq!(values[0].rows[0][2].display(), "12345678901234567890.1234");
        assert_eq!(values[0].rows[0][3], DbValue::Bytes(vec![0, 0, 1, 255]));
        assert_eq!(values[0].rows[2][3], DbValue::Bytes(vec![]));
        assert_eq!(values[0].rows[2][1], DbValue::Null);
        assert!(db.execute_sql("DELETE FROM orders").await.is_err());
        let batch = db
            .read_for_import("orders", CancellationToken::new())
            .await?;
        assert_eq!(batch.rows.len(), 3);
        assert_eq!(batch.columns, vec!["id", "note", "amount", "data"]);
        use crate::import;
        let sqlite = crate::engine::sqlite::driver::SqliteDriver::open(":memory:")?;
        let kind = DatabaseKind::Sqlite;
        let create = import::infer_table(&kind, &batch)?.sql("odbc_result");
        sqlite.execute_sql(&create).await?;
        let schema = sqlite.describe_table("main", "odbc_result").await?;
        let mapping = import::default_mapping(&kind, &batch.columns, &schema);
        assert!(mapping.iter().all(Option::is_some));
        let inserts = import::build_insert_statements(
            &kind,
            "odbc_result",
            &batch.columns,
            &batch.rows,
            &schema,
            import::ConflictStrategy::Abort,
        )?;
        sqlite.execute_transaction(&inserts).await?;
        let readback = sqlite
            .execute_sql("SELECT id,note,amount,data FROM odbc_result ORDER BY id")
            .await?;
        assert_eq!(readback[0].rows, values[0].rows);
        sqlite
            .execute_sql("CREATE UNIQUE INDEX by_id ON odbc_result(id)")
            .await?;
        // Guarantee one successful INSERT precedes the conflicting key.
        let mut repeated = batch.rows.clone();
        repeated[0][0] = DbValue::Int(4);
        let repeated = import::build_insert_statements(
            &kind,
            "odbc_result",
            &batch.columns,
            &repeated,
            &schema,
            import::ConflictStrategy::Abort,
        )?;
        assert!(sqlite.execute_transaction(&repeated).await.is_err());
        let unchanged = sqlite
            .execute_sql("SELECT id,note,amount,data FROM odbc_result ORDER BY id")
            .await?;
        assert_eq!(unchanged[0].rows, values[0].rows);
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        assert!(db.read_for_import("orders", cancelled).await.is_err());
        anyhow::Ok(())
    }
    .await;
    source
        .driver
        .execute_sql("DROP VIEW order_view; DROP TABLE \"weird.%_\"\"name\"; DROP TABLE orders")
        .await?;
    check
}
