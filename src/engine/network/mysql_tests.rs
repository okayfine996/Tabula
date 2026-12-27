//! Live round trips use an explicitly selected, empty disposable database only.
use tokio_util::sync::CancellationToken;

use super::*;
use crate::{
    export::{self, SqlDumpMode},
    restore,
};

#[tokio::test]
#[ignore = "requires TABULA_TEST_MYSQL_DUMP_URI pointing to an empty disposable MySQL database"]
async fn mysql_driver_live_dump_round_trip() -> Result<()> {
    round_trip("TABULA_TEST_MYSQL_DUMP_URI").await
}

#[tokio::test]
#[ignore = "requires TABULA_TEST_MARIADB_DUMP_URI pointing to an empty disposable MariaDB database"]
async fn mariadb_driver_live_dump_round_trip() -> Result<()> {
    round_trip("TABULA_TEST_MARIADB_DUMP_URI").await?;
    history_round_trip("TABULA_TEST_MARIADB_DUMP_URI").await
}

/// A dump of a table that keeps history has its current rows, and restores as such a table.
async fn history_round_trip(variable: &str) -> Result<()> {
    let settings = ConnectionConfig::from_uri("test", &std::env::var(variable)?)?;
    let database = settings.catalog_namespace();
    let driver = Arc::new(NetworkDriver::connect(&settings, None, None).await?);
    driver
        .execute_sql(
            "CREATE TABLE tabula_history (id INT PRIMARY KEY, code UUID DEFAULT UUID(), ip INET6) \
             WITH SYSTEM VERSIONING; INSERT INTO tabula_history (id, ip) VALUES (1, '::1'), (2, \
             '::3'); UPDATE tabula_history SET ip = '::2' WHERE id = 1; DELETE FROM \
             tabula_history WHERE id = 2",
        )
        .await?;
    let query = "SELECT * FROM tabula_history";
    let expected = driver.execute_sql(query).await?;
    let schema = driver.describe_table(database, "tabula_history").await?;
    let folder = tempfile::tempdir()?;
    let (file, objects, rows) = export::dump_database_sql(
        driver.as_ref(),
        settings.kind.clone(),
        database,
        SqlDumpMode::StructureAndData,
        folder.path().join("history.sql"),
        CancellationToken::new(),
        Arc::new(AtomicU64::new(0)),
    )
    .await?;
    assert_eq!((objects, rows), (1, 1));
    driver.execute_sql("DROP TABLE tabula_history").await?;
    let (tx, _) = tokio::sync::watch::channel(0);
    restore::restore_sql_file(
        file,
        driver.clone(),
        settings.kind.clone(),
        tx,
        CancellationToken::new(),
        false,
    )
    .await?;
    let actual = driver.execute_sql(query).await?;
    let restored = driver.describe_table(database, "tabula_history").await?;
    driver.execute_sql("DROP TABLE tabula_history").await?;
    assert_eq!(expected[0].rows, actual[0].rows);
    assert_eq!(schema.ddl, restored.ddl);
    Ok(())
}

async fn round_trip(variable: &str) -> Result<()> {
    let uri = std::env::var(variable)?;
    let settings = ConnectionConfig::from_uri("test", &uri)?;
    let url = url::Url::parse(&uri)?;
    let secret = url
        .password()
        .map(|s| percent_encoding::percent_decode_str(s).decode_utf8_lossy());
    let database = settings.catalog_namespace();
    anyhow::ensure!(settings.kind.is_mysql_family() && !database.is_empty());
    let driver = Arc::new(NetworkDriver::connect(&settings, secret.as_deref(), None).await?);
    let mut found = driver.list_tables(database).await?;
    found.extend(driver.list_views(database).await?);
    anyhow::ensure!(
        found.is_empty(),
        "use a separate empty test database, not one with {found:?}"
    );
    // Both table names are test fixtures. No DROP or replacement of pre-existing objects.
    driver.execute_sql(r#"
        CREATE TABLE `tabula customers` (
            id BIGINT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(100) NOT NULL COMMENT '姓名'
        ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;
        CREATE TABLE tabula_orders (
            id INT PRIMARY KEY AUTO_INCREMENT,
            buyer BIGINT NOT NULL,
            amount DECIMAL(34,8) NOT NULL,
            ordered_at DATETIME(6) NOT NULL,
            paid_at TIMESTAMP(6) NULL,
            payload BLOB,
            note TEXT,
            doubled DECIMAL(36,8) GENERATED ALWAYS AS (amount*2) STORED,
            CONSTRAINT fk_buyer FOREIGN KEY(buyer) REFERENCES `tabula customers`(id) ON DELETE CASCADE,
            UNIQUE KEY ix_buyer_date(buyer,ordered_at)
        ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;
        INSERT INTO `tabula customers` (name) VALUES ('客户; O''Neil');
        INSERT INTO tabula_orders (buyer,amount,ordered_at,paid_at,payload,note)
            VALUES (1,12345678901234567890.01230000,'2026-02-03 12:34:56.789123','2026-02-04 12:34:56.345123',X'00ff',CONCAT('A',CHAR(0),'文;'));
        CREATE VIEW tabula_details AS SELECT o.*, c.name FROM tabula_orders o JOIN `tabula customers` c ON c.id=o.buyer;
    "#).await?;
    let schema = driver.describe_table(database, "tabula_orders").await?;
    assert!(
        schema.columns[0]
            .extra
            .to_ascii_lowercase()
            .contains("auto_increment")
    );
    assert_eq!(schema.foreign_keys.len(), 1);
    assert_eq!(schema.foreign_keys[0].referenced_table, "tabula customers");
    assert_eq!(schema.foreign_keys[0].on_delete, "CASCADE");
    assert!(
        schema
            .indexes
            .iter()
            .any(|i| i.unique && i.columns == ["buyer", "ordered_at"])
    );
    assert_eq!(
        driver
            .describe_table(database, "tabula customers")
            .await?
            .columns[1]
            .comment
            .as_deref(),
        Some("姓名")
    );
    let query = "SELECT * FROM tabula_details ORDER BY id";
    let expected = driver.execute_sql(query).await?;
    assert_eq!(
        expected[0].rows[0][2],
        DbValue::Text("12345678901234567890.01230000".into())
    );
    assert_eq!(
        expected[0].rows[0][3],
        DbValue::DateTime("2026-02-03 12:34:56.789123".into())
    );
    assert_eq!(
        expected[0].rows[0][4],
        DbValue::DateTime("2026-02-04 12:34:56.345123".into())
    );
    assert_eq!(expected[0].rows[0][5], DbValue::Bytes(vec![0, 255]));
    assert_eq!(expected[0].rows[0][6], DbValue::Text("A\0文;".into()));
    let folder = tempfile::tempdir()?;
    let (file, objects, rows) = export::dump_database_sql(
        driver.as_ref(),
        settings.kind.clone(),
        database,
        SqlDumpMode::StructureAndData,
        folder.path().join("shop.sql"),
        CancellationToken::new(),
        Arc::new(AtomicU64::new(0)),
    )
    .await?;
    assert_eq!((objects, rows), (3, 2));
    let cleanup =
        "DROP VIEW tabula_details; DROP TABLE tabula_orders; DROP TABLE `tabula customers`";
    driver.execute_sql(cleanup).await?;
    let (tx, _) = tokio::sync::watch::channel(0);
    restore::restore_sql_file(
        file,
        driver.clone(),
        settings.kind.clone(),
        tx,
        CancellationToken::new(),
        false,
    )
    .await?;
    let actual = driver.execute_sql(query).await?;
    assert_eq!(expected[0].rows, actual[0].rows);
    let restored = driver.describe_table(database, "tabula_orders").await?;
    assert_eq!(schema.ddl, restored.ddl);
    driver
        .execute_sql("INSERT INTO `tabula customers` (name) VALUES ('next')")
        .await?;
    assert_eq!(
        driver
            .execute_sql("SELECT MAX(id) FROM `tabula customers`")
            .await?[0]
            .rows[0][0],
        DbValue::Int(2)
    );
    driver.execute_sql(cleanup).await?;

    // Exercise the same change builder used by the visual field editor.
    use crate::db::ddl::{FieldAction, TableDraft, execute_design};
    let kind = &settings.kind;
    driver
        .execute_sql(
            "CREATE TABLE edit_fixture (
        id INT PRIMARY KEY, label VARCHAR(24) COLLATE utf8mb4_bin NOT NULL DEFAULT 'new' COMMENT \
             '标签',
        amount DECIMAL(10,2) DEFAULT NULL, memo VARCHAR(50) DEFAULT 'ok', ts TIMESTAMP DEFAULT \
             CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP,
        binary_sample VARBINARY(20) DEFAULT 'new'
    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4; INSERT INTO edit_fixture (id, amount) VALUES (1,1.20)",
        )
        .await?;
    let schema = driver.describe_table(database, "edit_fixture").await?;
    let mut draft = TableDraft::default();
    draft.stage_change(kind, &schema, "label", FieldAction::Type, "VARCHAR(48)")?;
    draft.stage_change(kind, &schema, "amount", FieldAction::RequireValue, "")?;
    draft.stage_change(kind, &schema, "memo", FieldAction::Rename, "记录")?;
    draft.stage_change(kind, &schema, "ts", FieldAction::Rename, "modified at")?;
    draft.add_index(
        Some(&schema),
        "ix_memo_label",
        &["记录".into(), "label".into()],
        true,
    )?;
    execute_design(
        driver.as_ref(),
        kind,
        &draft.sql(kind, None, "edit_fixture", Some(&schema))?,
    )
    .await?;
    let changed = driver.describe_table(database, "edit_fixture").await?;
    assert!(
        changed.columns[1]
            .data_type
            .eq_ignore_ascii_case("varchar(48)")
    );
    assert_eq!(
        changed.columns[1].default_value,
        schema.columns[1].default_value
    );
    assert_eq!(changed.columns[1].comment.as_deref(), Some("标签"));
    assert!(!changed.columns[2].nullable);
    assert_eq!(changed.columns[3].name, "记录");
    assert_eq!(changed.columns[4].name, "modified at");
    assert!(
        changed
            .ddl
            .to_lowercase()
            .contains("on update current_timestamp")
    );
    assert!(changed.ddl.contains("utf8mb4_bin"));
    assert!(
        changed
            .indexes
            .iter()
            .any(|index| index.unique && index.columns == ["记录", "label"])
    );
    let mut defaults = TableDraft::default();
    defaults.stage_change(kind, &changed, "label", FieldAction::SetDefault, "'修改后'")?;
    defaults.stage_change(kind, &changed, "记录", FieldAction::DropDefault, "")?;
    execute_design(
        driver.as_ref(),
        kind,
        &defaults.sql(kind, None, "edit_fixture", Some(&changed))?,
    )
    .await?;
    let result = driver.describe_table(database, "edit_fixture").await?;
    assert!(!result.ddl.contains("DEFAULT 'ok'"));
    assert!(result.columns[3].nullable);
    driver
        .execute_sql("INSERT INTO edit_fixture (id, amount, 记录) VALUES (2,4.20,NULL)")
        .await?;
    let page = driver
        .query_page(PageQueryRequest {
            table: "edit_fixture".into(),
            schema: None,
            limit: 10,
            offset: 0,
            order_by: vec![("id".into(), false)],
            where_clause: None,
        })
        .await?;
    assert_eq!(page.rows[0][1], DbValue::Text("new".into()));
    assert_eq!(page.rows[1][1], DbValue::Text("修改后".into()));
    assert_eq!(page.rows[0][5], DbValue::Bytes(b"new".to_vec()));
    driver.execute_sql("DROP TABLE edit_fixture").await?;
    Ok(())
}
