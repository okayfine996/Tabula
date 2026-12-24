use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use serde_json::json;

use super::{
    OracleDriver, build_ords_endpoint, connect_descriptor, decode_ords_response, uses_ords,
};
use crate::{
    config::connection::{ConnectionConfig, DatabaseKind},
    db::{DatabaseDriver, PageQueryRequest, QueryResultSet, value::DbValue},
};

#[test]
fn test_should_build_ords_endpoint_with_schema_and_tls() -> Result<()> {
    let cfg = ConnectionConfig::from_uri(
        "ora",
        "oracles://scott:tiger@ora.example.com/FREEPDB1?mode=ords&schema=APP",
    )?;
    let url = build_ords_endpoint(&cfg)?;
    assert_eq!(url.as_str(), "https://ora.example.com/ords/app/_/sql");
    Ok(())
}

#[test]
fn test_should_decode_ords_result_set_and_ora_errors() -> Result<()> {
    let ok_body = json!({
        "items": [{
            "resultSet": {
                "metadata": [
                    { "columnName": "ID" },
                    { "columnName": "NAME" }
                ],
                "items": [
                    { "id": 1, "name": "Alice" },
                    { "ID": 2, "NAME": null }
                ]
            }
        }]
    });
    let set = decode_ords_response(&ok_body)?;
    assert_eq!(set.columns.len(), 2);
    assert_eq!(set.rows.len(), 2);
    assert!(matches!(set.rows[0][0], DbValue::Int(1)));
    assert!(matches!(&set.rows[0][1], DbValue::Text(s) if s == "Alice"));
    assert!(matches!(set.rows[1][1], DbValue::Null));

    let err_body = json!({
        "items": [{
            "errorCode": 942,
            "errorDetails": "table or view does not exist"
        }]
    });
    assert!(decode_ords_response(&err_body).is_err_and(|e| e.to_string().contains("ORA-00942")));
    Ok(())
}

fn target(uri: &str) -> Result<(ConnectionConfig, Option<String>)> {
    let password = url::Url::parse(uri)?.password().map(ToOwned::to_owned);
    Ok((ConnectionConfig::from_uri("oracle", uri)?, password))
}

#[test]
fn test_should_choose_the_backend_without_breaking_saved_profiles() -> Result<()> {
    for (uri, ords) in [
        ("oracle://u:p@h:1521/FREEPDB1", false),
        ("oracle://u:p@h:1521/FREEPDB1?mode=ords", true),
        ("oracle://u:p@h:8080/FREEPDB1", true),
        ("oracles://u:p@h/FREEPDB1", true),
        ("oracles://u:p@h/FREEPDB1?mode=native", false),
        ("oracle://u:p@h:1521/x?dsn=ORA", false),
    ] {
        assert_eq!(uses_ords(&target(uri)?.0), ords, "{uri}");
    }
    Ok(())
}

#[test]
fn test_should_refuse_values_that_change_the_connect_descriptor() -> Result<()> {
    let (config, _) = target("oracle://u:p@db.example:1522/FREEPDB1?mode=native&sslmode=disable")?;
    assert_eq!(
        connect_descriptor(&config, None)?,
        "(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=db.\
         example)(PORT=1522))(CONNECT_DATA=(SERVICE_NAME=FREEPDB1)))"
    );
    assert!(
        connect_descriptor(&config, Some("127.0.0.1:9".parse()?))?
            .contains("(HOST=127.0.0.1)(PORT=9)")
    );
    let mut sid = config.clone();
    sid.uri_options = Some("mode=native&sid=ORCL".into());
    assert!(connect_descriptor(&sid, None)?.contains("(SID=ORCL)"));
    let mut injected = config.clone();
    injected.database = Some("X)(SERVER=DEDICATED".into());
    assert!(connect_descriptor(&injected, None).is_err());
    let mut insecure = config;
    insecure.ssl_mode = "no-verify".into();
    assert!(connect_descriptor(&insecure, None).is_err());
    Ok(())
}

pub(super) async fn live(change: impl FnOnce(&mut ConnectionConfig)) -> Result<OracleDriver> {
    let uri = std::env::var("TABULA_TEST_ORACLE_URI")?;
    let (mut config, password) = target(&uri)?;
    anyhow::ensure!(
        config.host.as_deref() == Some("127.0.0.1") && config.username.as_deref() == Some("qa"),
        "use a disposable local container"
    );
    change(&mut config);
    OracleDriver::connect(&config, password.as_deref(), None, None, None).await
}

fn first(sets: &[QueryResultSet]) -> &[DbValue] {
    sets.first()
        .and_then(|set| set.rows.first())
        .map_or(&[], Vec::as_slice)
}

const TYPES: &str = "CREATE TABLE \"Mixed Case\" (id NUMBER(10) GENERATED ALWAYS AS IDENTITY \
                     PRIMARY KEY, n NUMBER, d NUMBER(20,6) DEFAULT 1.5 NOT NULL, s VARCHAR2(200 \
                     CHAR), c CLOB, b BLOB, r RAW(20), dt DATE DEFAULT SYSDATE, ts TIMESTAMP(6), \
                     tz TIMESTAMP(3) WITH TIME ZONE, f BINARY_DOUBLE, f4 BINARY_FLOAT, nv \
                     NVARCHAR2(50), iv INTERVAL DAY TO SECOND, iy INTERVAL YEAR TO MONTH, ch \
                     CHAR(4), bo BOOLEAN, js JSON, x XMLTYPE, twice AS (n * 2))";

#[tokio::test]
#[ignore = "requires TABULA_TEST_ORACLE_URI for a disposable Oracle container"]
async fn oracle_driver_live_types_catalog_and_paging() -> Result<()> {
    let db = live(|_| {}).await?;
    assert_eq!(db.current_schema().await?.as_deref(), Some("QA"));
    assert!(db.ping().await?.version.contains("Oracle"));
    db.execute_sql(TYPES).await?;
    db.execute_sql(
        "COMMENT ON COLUMN \"Mixed Case\".s IS 'it''s; text';
         CREATE INDEX mixed_s ON \"Mixed Case\"(UPPER(s), n);
         CREATE TABLE child(a NUMBER(10) CONSTRAINT child_fk REFERENCES \"Mixed Case\"(id) ON \
         DELETE CASCADE)",
    )
    .await?;
    db.execute_sql(
        "INSERT INTO \"Mixed Case\"(n,d,s,c,b,r,dt,ts,tz,f,f4,nv,iv,iy,ch,bo,js,x) \
         VALUES(12345678901234567890123456789,-0.000001,'中文 😀 \
         ''q''',TO_CLOB('大')||RPAD('x',3000,'y'),HEXTORAW('00FF10'),HEXTORAW('DEADBEEF'),'\
         2026-01-02','2026-01-02 03:04:05.123456','2026-01-02 03:04:05.5 \
         +08:00',1.5,1.1,N'宽😀','-3 \
         04:05:06.7','2-3','ab',TRUE,'{\"b\":1,\"a\":[null,1.50]}','<a>1</a>')",
    )
    .await?;
    let page = db
        .query_page(PageQueryRequest {
            table: "Mixed Case".into(),
            schema: None,
            limit: 10,
            offset: 0,
            order_by: vec![("ID".into(), false)],
            where_clause: Some("s LIKE '%*%' OR id = 1".into()),
        })
        .await?;
    let text = |value: &str| DbValue::Text(value.into());
    let time = |value: &str| DbValue::DateTime(value.into());
    let row = &page.rows[0];
    assert_eq!(row[0], DbValue::Int(1));
    assert_eq!(row[1], text("12345678901234567890123456789"));
    assert_eq!(row[2], text("-0.000001"));
    assert_eq!(row[3], text("中文 😀 'q'"));
    assert_eq!(row[4].display().chars().count(), 3001);
    assert_eq!(row[5], DbValue::Bytes(vec![0, 255, 16]));
    assert_eq!(row[7], time("2026-01-02 00:00:00"));
    assert_eq!(row[8], time("2026-01-02 03:04:05.123456"));
    assert_eq!(row[9], time("2026-01-01 19:04:05.5 +00:00"));
    assert_eq!(row[10], DbValue::Float(1.5));
    assert_eq!(row[11], DbValue::Float(1.1));
    assert_eq!(row[12], text("宽😀"));
    assert_eq!(row[13], text("-03 04:05:06.7"));
    assert_eq!(row[14], text("+02-03"));
    assert_eq!(row[15], text("ab  "));
    assert_eq!(row[16], DbValue::Bool(true));
    assert_eq!(row[17], DbValue::Json(r#"{"a":[null,1.5],"b":1}"#.into()));
    assert!(row[18].display().contains("<a>1</a>"));
    assert_eq!(db.count_rows("Mixed Case", Some("n > 1")).await?, 1);

    let table = db.describe_table("", "Mixed Case").await?;
    let column = |name: &str| table.columns.iter().find(|c| c.name == name).cloned();
    let id = column("ID").context("identity column")?;
    assert!(id.primary_key && id.extra == "GENERATED ALWAYS AS IDENTITY");
    let d = column("D").context("decimal column")?;
    assert_eq!((d.data_type.as_str(), d.nullable), ("NUMBER(20,6)", false));
    assert_eq!(d.default_value.as_deref(), Some("1.5"));
    let s = column("S").context("text column")?;
    assert_eq!(s.data_type, "VARCHAR2(200 CHAR)");
    assert_eq!(s.comment.as_deref(), Some("it's; text"));
    assert_eq!(
        column("TWICE").context("virtual column")?.extra,
        "GENERATED ALWAYS AS (\"N\"*2) VIRTUAL"
    );
    let index = table
        .indexes
        .iter()
        .find(|index| index.name == "MIXED_S")
        .context("expression index")?;
    assert_eq!(index.columns, ["UPPER(\"S\")", "N"]);
    let child = db.describe_table("QA", "CHILD").await?;
    assert_eq!(child.foreign_keys[0].referenced_table, "Mixed Case");
    assert_eq!(child.foreign_keys[0].on_delete, "CASCADE");
    assert!(db.describe_table("", "missing").await.is_err());
    db.execute_sql("DROP TABLE child PURGE; DROP TABLE \"Mixed Case\" PURGE")
        .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires TABULA_TEST_ORACLE_URI for a disposable Oracle container"]
async fn oracle_driver_live_scripts_and_transactions() -> Result<()> {
    let db = live(|_| {}).await?;
    let sets = db
        .execute_sql(
            "CREATE TABLE tx(id NUMBER PRIMARY KEY, a VARCHAR2(20));
             CREATE OR REPLACE PROCEDURE add_tx(n NUMBER) AS
             BEGIN
               INSERT INTO tx VALUES(n, 'p');
               DBMS_OUTPUT.PUT_LINE('added ' || n);
               DBMS_OUTPUT.PUT_LINE('');
             END;
             /
             EXEC add_tx(1);
             INSERT INTO tx VALUES(2, 'b');
             SELECT COUNT(*) FROM tx;",
        )
        .await?;
    let printed = sets
        .iter()
        .find(|set| set.columns.iter().any(|c| c.name == "DBMS_OUTPUT"))
        .context("printed output")?;
    assert_eq!(printed.rows[0][0], DbValue::Text("added 1".into()));
    assert_eq!(first(&sets[sets.len() - 1..]), [DbValue::Int(2)]);
    assert_eq!(
        db.count_rows("TX", None).await?,
        2,
        "each statement commits"
    );

    let error = db
        .execute_sql("CREATE OR REPLACE FUNCTION broken RETURN NUMBER AS BEGIN RETURN nope; END;")
        .await
        .err()
        .context("a compile error is reported")?;
    assert!(format!("{error:#}").contains("NOPE"), "{error:#}");

    // A transaction belongs to the editor. The browser session must not see it.
    db.execute_sql("BEGIN; UPDATE tx SET a = 'x'; SELECT 1/0 FROM dual")
        .await
        .err()
        .context("division by zero")?;
    assert!(db.editor_transaction().is_open());
    assert_eq!(db.count_rows("TX", Some("a = 'x'")).await?, 0);
    db.execute_transaction(&["INSERT INTO tx VALUES(3, 'c')".into()])
        .await?;
    assert!(db.editor_transaction().is_open());
    db.execute_sql("ROLLBACK").await?;
    assert!(!db.editor_transaction().is_open());
    assert_eq!(db.count_rows("TX", Some("a = 'x'")).await?, 0);
    assert_eq!(db.count_rows("TX", None).await?, 3);

    // A failed batch leaves nothing behind.
    let failed = db
        .execute_transaction(&[
            "UPDATE tx SET a = 'y' WHERE id = 1".into(),
            "INSERT INTO tx VALUES(2, 'duplicate')".into(),
        ])
        .await;
    assert!(failed.is_err_and(|e| format!("{e:#}").contains("IMPORT_ROW_INDEX=1")));
    assert_eq!(db.count_rows("TX", Some("a = 'y'")).await?, 0);
    assert!(
        db.execute_transaction(&["DROP TABLE tx".into()])
            .await
            .is_err()
    );

    let plan = db
        .explain_query(
            &DatabaseKind::Oracle,
            "SELECT * FROM tx WHERE id = 1",
            false,
        )
        .await?;
    assert!(
        crate::db::explain::render_plan(&DatabaseKind::Oracle, &plan)
            .is_some_and(|plan| plan.contains("INDEX UNIQUE SCAN"))
    );
    db.execute_sql("DROP PROCEDURE add_tx; DROP FUNCTION broken; DROP TABLE tx PURGE")
        .await?;
    Ok(())
}

const SLOW: &str = "SELECT COUNT(*) FROM (SELECT level a FROM dual CONNECT BY level<100000) \
                    x,(SELECT level b FROM dual CONNECT BY level<100000) y WHERE MOD(a*b,7)=3";

#[tokio::test]
#[ignore = "requires TABULA_TEST_ORACLE_URI for a disposable Oracle container"]
async fn oracle_driver_live_cancel_timeout_and_read_only() -> Result<()> {
    let db = Arc::new(live(|_| {}).await?);
    let running = {
        let db = db.clone();
        tokio::spawn(async move { db.execute_sql(SLOW).await })
    };
    tokio::time::sleep(Duration::from_millis(700)).await;
    // The browser stays usable while the editor is busy.
    tokio::time::timeout(Duration::from_secs(10), db.list_tables("")).await??;
    let started = Instant::now();
    db.cancel_running_query().await?;
    assert!(started.elapsed() < Duration::from_secs(8));
    assert!(
        running
            .await?
            .is_err_and(|e| format!("{e:#}").contains("ORA-01013"))
    );
    assert_eq!(
        first(&db.execute_sql("SELECT 7 FROM dual").await?),
        [DbValue::Int(7)]
    );

    let hurried = live(|config| config.query_timeout_secs = Some(1)).await?;
    let started = Instant::now();
    assert!(hurried.execute_sql(SLOW).await.is_err());
    assert!(started.elapsed() < Duration::from_secs(8));
    assert_eq!(
        first(&hurried.execute_sql("SELECT 8 FROM dual").await?),
        [DbValue::Int(8)]
    );

    db.execute_sql("CREATE TABLE ro(a NUMBER); INSERT INTO ro VALUES(1)")
        .await?;
    // An account without ALTER SYSTEM loses its session instead of hanging.
    db.execute_sql(
        "CREATE USER plain IDENTIFIED BY \"plain_Pw1\"; GRANT CREATE SESSION TO plain; GRANT \
         SELECT, INSERT ON ro TO plain",
    )
    .await?;
    let uri = std::env::var("TABULA_TEST_ORACLE_URI")?;
    let mut config = target(&uri)?.0;
    config.username = Some("plain".into());
    config.schema = Some("qa".into());
    let plain =
        Arc::new(OracleDriver::connect(&config, Some("plain_Pw1"), None, None, None).await?);
    assert_eq!(plain.current_schema().await?.as_deref(), Some("QA"));
    plain.execute_sql("BEGIN; INSERT INTO ro VALUES(2)").await?;
    let running = {
        let plain = plain.clone();
        tokio::spawn(async move { plain.execute_sql(SLOW).await })
    };
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(plain.cancel_running_query().await.is_err());
    assert!(running.await?.is_err());
    assert!(!plain.editor_transaction().is_open());
    assert_eq!(
        first(&plain.execute_sql("SELECT COUNT(*) FROM ro").await?),
        [DbValue::Int(1)]
    );

    // A read-only snapshot cannot be older than the last change of the table definition.
    tokio::time::sleep(Duration::from_secs(4)).await;
    let reader = live(|config| config.read_only = true).await?;
    assert_eq!(
        first(&reader.execute_sql("SELECT a FROM ro").await?),
        [DbValue::Int(1)]
    );
    for write in [
        "DELETE FROM ro",
        "BEGIN DELETE FROM ro; END;",
        "DROP TABLE ro",
    ] {
        assert!(reader.execute_sql(write).await.is_err(), "{write}");
    }
    assert!(
        reader
            .execute_transaction(&["DELETE FROM ro WHERE a = 1".into()])
            .await
            .is_err()
    );
    assert_eq!(db.count_rows("RO", None).await?, 1);
    drop((plain, reader));
    // Nobody could cancel the statement of the plain account, so the server still runs it.
    db.execute_sql(
        "BEGIN FOR s IN (SELECT sid, serial# n FROM v$session WHERE username = 'PLAIN') LOOP \
         EXECUTE IMMEDIATE 'ALTER SYSTEM KILL SESSION ''' || s.sid || ',' || s.n || ''' \
         IMMEDIATE'; END LOOP; EXCEPTION WHEN OTHERS THEN IF SQLCODE <> -31 THEN RAISE; END IF; \
         END;",
    )
    .await?;
    let started = Instant::now();
    while let Err(error) = db.execute_sql("DROP TABLE ro PURGE; DROP USER plain").await {
        anyhow::ensure!(started.elapsed() < Duration::from_secs(30), error);
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Ok(())
}
