use super::*;
use crate::{engine::sqlite::driver::SqliteDriver, studio::checks::named};
fn sqlite() -> Result<Source> {
    Ok(Source {
        driver: Arc::new(SqliteDriver::open(":memory:")?),
        kind: Db::Sqlite,
        namespace: "main".into(),
    })
}
fn destination(db: &Source) -> Destination {
    Destination {
        db: db.clone(),
        label: "target".into(),
        read_only: false,
    }
}
async fn sql(db: &Source, text: &str) -> Result<()> {
    db.driver.execute_sql(&named(&db.kind, text)).await?;
    Ok(())
}

async fn exercise(a: &Source, b: &Source) -> Result<()> {
    let c = CancellationToken::new();
    if a.kind == Db::Sqlite {
        sql(a, "PRAGMA foreign_keys=ON").await?;
    }
    if b.kind == Db::Sqlite {
        sql(b, "PRAGMA foreign_keys=ON").await?;
    }
    let dest = destination(b);
    sql(
        a,
        "CREATE TABLE z_customers (id INT PRIMARY KEY, name VARCHAR(32) NOT NULL)",
    )
    .await?;
    sql(
        a,
        "CREATE TABLE a_orders (id INT PRIMARY KEY, owner_id INT NOT NULL, amount DECIMAL(12,2), \
         FOREIGN KEY(owner_id) REFERENCES z_customers(id) ON DELETE RESTRICT)",
    )
    .await?;
    sql(a, "INSERT INTO z_customers VALUES (1,'小陈'),(2,'O''Neil')").await?;
    sql(a, "INSERT INTO a_orders VALUES (1,1,6.25),(2,2,11.75)").await?;
    let mut opts = Options {
        tables: vec!["a_orders".into(), "z_customers".into()],
        ..Options::default()
    };
    let mut limited = opts.clone();
    limited.limit = 1;
    assert!(limited.prepare(a, dest.clone(), &c).await.is_err());
    limited.schema_only = true;
    let schema = limited.prepare(a, dest.clone(), &c).await?;
    assert_eq!(
        schema.counts(),
        Counts {
            creates: 2,
            links: 1,
            ..Counts::default()
        }
    );
    let plan = opts.prepare(a, dest.clone(), &c).await?;
    assert_eq!(
        plan.counts(),
        Counts {
            creates: 2,
            inserts: 4,
            links: 1,
            ..Counts::default()
        }
    );
    assert!(plan.warnings.is_empty());
    assert!(b.driver.list_tables(&b.namespace).await?.is_empty());
    let customers = listed_name(&b.kind, "copy_z_customers");
    assert_eq!(plan.plans[0].table.name, customers);
    let mut readonly = dest.clone();
    readonly.read_only = true;
    assert!(opts.prepare(a, readonly, &c).await?.apply().await.is_err());
    plan.apply().await.context("initial copy")?;
    let order = b.schema("copy_a_orders").await?;
    assert_eq!(order.foreign_keys[0].referenced_table, customers);
    assert_eq!(b.driver.count_rows("copy_a_orders", None).await?, 2);
    ensure!(plan.apply().await.is_err(), "reused create preview");
    opts.method = Method::Sync;
    assert!(opts.prepare(a, dest.clone(), &c).await?.empty());
    sql(a, "INSERT INTO z_customers VALUES (3,'三')").await?;
    sql(a, "INSERT INTO a_orders VALUES(3,3,0.15)").await?;
    sql(b, "UPDATE copy_a_orders SET amount=22.00 WHERE id=1").await?;
    sql(b, "INSERT INTO copy_z_customers VALUES (4,'extra')").await?;
    sql(b, "INSERT INTO copy_a_orders VALUES (4,4,NULL)").await?;
    let retain = opts.prepare(a, dest.clone(), &c).await?;
    assert_eq!(retain.counts().retained, 2);
    opts.delete = true;
    let guarded = opts.prepare(a, dest.clone(), &c).await?;
    assert_eq!(
        guarded.counts(),
        Counts {
            inserts: 2,
            updates: 1,
            deletes: 2,
            unchanged: 3,
            ..Counts::default()
        }
    );
    sql(b, "UPDATE copy_a_orders SET amount=23.00 WHERE id=1").await?;
    assert!(
        guarded.apply().await.is_err(),
        "concurrent change not detected"
    );
    assert_eq!(
        b.driver
            .count_rows("copy_z_customers", Some(&named(&b.kind, "id=3")))
            .await?,
        0,
        "parent insert did not roll back"
    );
    let next = opts.prepare(a, dest.clone(), &c).await?;
    next.apply().await.context("apply incremental changes")?;
    assert!(opts.prepare(a, dest.clone(), &c).await?.empty());
    let names = b
        .rows(&named(
            &b.kind,
            "SELECT name FROM copy_z_customers ORDER BY id",
        ))
        .await?;
    assert_eq!(names.rows[0][0].display(), "小陈");
    assert_eq!(names.rows[1][0].display(), "O'Neil");
    assert_eq!(names.rows.len(), 3);
    sql(b, "DROP TABLE copy_a_orders").await?;
    opts.create_missing = true;
    let missing = opts.prepare(a, dest.clone(), &c).await?;
    assert_eq!(missing.counts().creates, 1);
    missing.apply().await?;
    assert!(opts.prepare(a, dest, &c).await?.empty());
    for (db, prefix) in [(b, "copy_"), (a, "")] {
        for name in ["a_orders", "z_customers"] {
            sql(db, &format!("DROP TABLE {prefix}{name}")).await?;
        }
    }
    Ok(())
}
#[tokio::test]
async fn sqlite_multitable_order_guards_and_rollbacks() -> Result<()> {
    exercise(&sqlite()?, &sqlite()?).await
}
#[tokio::test]
async fn overlapping_and_cascading_writes_are_blocked() -> Result<()> {
    let c = CancellationToken::new();
    let db = sqlite()?;
    sql(
        &db,
        "CREATE TABLE a (id INTEGER PRIMARY KEY);
        CREATE TABLE copy_a (id INTEGER PRIMARY KEY);
        CREATE TABLE links (a_id INTEGER REFERENCES copy_a(id) ON DELETE CASCADE);
        INSERT INTO copy_a VALUES(1);INSERT INTO links VALUES(1);",
    )
    .await?;
    let mut opts = Options {
        tables: vec!["a".into()],
        method: Method::Sync,
        delete: true,
        ..Options::default()
    };
    let dest = destination(&db);
    let err = opts
        .prepare(&db, dest.clone(), &c)
        .await
        .err()
        .unwrap()
        .to_string();
    ensure!(err.contains("links"), "{err}");
    opts.prefix.clear();
    assert!(opts.prepare(&db, dest.clone(), &c).await.is_err());
    c.cancel();
    assert!(opts.prepare(&db, dest, &c).await.is_err());
    Ok(())
}
#[tokio::test]
#[ignore = "two disposable, empty Docker instances"]
async fn live_multitable_copy_sync_and_conflict() -> Result<()> {
    use crate::studio::checks::scratch;
    let db = scratch("TABULA_TEST_STUDIO_URI").await?;
    let dest = scratch("TABULA_TEST_DESTINATION_URI").await?;
    exercise(&db, &dest).await
}

#[test]
fn oracle_foreign_keys_leave_out_unsupported_rules() -> Result<()> {
    for (update, delete, clause, dropped) in [
        ("NO ACTION", "NO ACTION", "", false),
        ("RESTRICT", "RESTRICT", "", false),
        ("CASCADE", "CASCADE", " ON DELETE CASCADE", true),
        ("SET NULL", "SET NULL", " ON DELETE SET NULL", true),
    ] {
        assert_eq!(
            rules(update, delete, &Db::Oracle)?,
            (clause.to_owned(), dropped)
        );
    }
    assert_eq!(
        rules("CASCADE", "", &Db::Mysql)?,
        (" ON UPDATE CASCADE ON DELETE NO ACTION".to_owned(), false)
    );
    assert!(rules("SET DEFAULT", "", &Db::Oracle).is_err());
    assert!(renamed(&"a".repeat(129), &Db::Oracle, &Db::Oracle, "", "").is_err());
    Ok(())
}
