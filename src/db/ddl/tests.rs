use super::*;
use crate::{
    db::{DatabaseDriver, value::DbValue},
    engine::sqlite::driver::SqliteDriver,
};

fn field<'a>(name: &'a str, data_type: &'a str) -> NewColumn<'a> {
    NewColumn {
        name,
        data_type,
        default: "",
        not_null: false,
        primary: false,
        unique: false,
        auto_increment: false,
        comment: "",
    }
}

#[tokio::test]
async fn designer_quotes_names_and_indexes_renamed_columns_in_pick_order() -> Result<()> {
    let kind = &DatabaseKind::Sqlite;
    let driver = SqliteDriver::open(":memory:")?;
    let name = "用户 \"备注\"";
    let mut create = TableDraft::default();
    create.add_column(
        kind,
        None,
        NewColumn {
            primary: true,
            ..field("user id", "INTEGER")
        },
    )?;
    create.add_column(
        kind,
        None,
        NewColumn {
            default: "'a; b''s'",
            ..field("备注", "TEXT")
        },
    )?;
    let sql = create.sql(kind, None, name, None)?;
    execute_design(&driver, kind, &sql).await?;
    driver
        .execute_sql(r#"INSERT INTO "用户 ""备注""" DEFAULT VALUES"#)
        .await?;
    let original = driver.describe_table("main", name).await?;
    assert_eq!(
        FieldAction::choices(kind, &original.columns[1]),
        [
            FieldAction::Rename,
            FieldAction::Type,
            FieldAction::RequireValue,
            FieldAction::SetDefault,
            FieldAction::DropDefault
        ]
    );
    let mut draft = TableDraft::default();
    assert!(
        draft
            .stage_change(kind, &original, "备注", FieldAction::Rename, "user id")
            .is_err()
    );
    draft.stage_change(kind, &original, "备注", FieldAction::Rename, "新备注")?;
    assert!(
        draft
            .add_index(Some(&original), "idx", &["备注".into()], false)
            .is_err()
    );
    draft.add_index(
        Some(&original),
        "复合 索引",
        &["新备注".into(), "user id".into()],
        true,
    )?;
    let sql = draft.sql(kind, None, name, Some(&original))?;
    execute_design(&driver, kind, &sql).await?;
    let changed = driver.describe_table("main", name).await?;
    assert_eq!(changed.columns[1].name, "新备注");
    assert_eq!(changed.indexes[0].columns, ["新备注", "user id"]);
    assert!(changed.indexes[0].unique);
    assert_eq!(
        driver
            .execute_sql(r#"SELECT "新备注" FROM "用户 ""备注""""#)
            .await?[0]
            .rows[0][0],
        DbValue::Text("a; b's".into())
    );
    Ok(())
}

#[tokio::test]
async fn designer_rolls_back_added_column_when_unique_index_fails() -> Result<()> {
    let driver = SqliteDriver::open(":memory:")?;
    driver
        .execute_sql(
            "CREATE TABLE people (id integer primary key, city text); INSERT INTO people(city) \
             VALUES ('深圳'),('深圳');",
        )
        .await?;
    let schema = driver.describe_table("main", "people").await?;
    let kind = &DatabaseKind::Sqlite;
    let mut draft = TableDraft::default();
    draft.add_column(kind, Some(&schema), field("mark", "TEXT"))?;
    draft.add_index(Some(&schema), "unique_city", &["city".into()], true)?;
    let sql = draft.sql(kind, None, "people", Some(&schema))?;
    let error = execute_design(&driver, kind, &sql).await.unwrap_err();
    assert!(error.to_string().contains("第 2 条"), "{error:#}");
    let after = driver.describe_table("main", "people").await?;
    assert_eq!(after.columns.len(), 2);
    assert!(after.indexes.is_empty());
    draft.indexes[0].2 = false;
    execute_design(
        &driver,
        kind,
        &draft.sql(kind, None, "people", Some(&after))?,
    )
    .await?;
    assert_eq!(
        driver.describe_table("main", "people").await?.columns.len(),
        3
    );
    Ok(())
}

#[test]
fn reject_malformed_types_defaults_and_duplicate_columns() -> Result<()> {
    for ty in [
        "DECIMAL(10, 2)",
        "varchar(512)",
        "BIGINT UNSIGNED",
        "double precision",
        "timestamp(6) with time zone",
        "TEXT[]",
        "nvarchar(max)",
    ] {
        assert!(valid_type(ty), "{ty}");
    }
    for ty in [
        "VARCHAR(",
        "TEXT, ADD extra text",
        "TEXT DEFAULT 1",
        "int);",
        "X CHECK (1)",
    ] {
        assert!(!valid_type(ty), "{ty}");
    }
    assert!(!valid_default(&DatabaseKind::Mysql, "'a\\'"));
    assert!(!valid_default(&DatabaseKind::Sqlite, "'a' 'b'"));
    let mut draft = TableDraft::default();
    let kind = &DatabaseKind::Postgres;
    draft.add_column(kind, None, field("客户", "text"))?;
    assert!(draft.add_column(kind, None, field("客户", "text")).is_err());
    assert!(
        draft
            .add_index(None, "idx", &["客户".into(), "客户".into()], true)
            .is_err()
    );
    assert_eq!(
        draft.sql(kind, Some("自定义 schema"), "T", None)?,
        "CREATE TABLE \"自定义 schema\".\"T\" (\n  \"客户\" text\n);"
    );
    Ok(())
}

#[test]
fn mysql_modification_preserves_the_quoted_default_collation_and_comment() -> Result<()> {
    let kind = &DatabaseKind::Mysql;
    let column = TableColumn {
        name: "label".into(),
        data_type: "varchar(24)".into(),
        nullable: true,
        default_value: Some("new".into()),
        primary_key: false,
        extra: String::new(),
        comment: Some("标签".into()),
    };
    let suffix = " CHARACTER SET utf8mb4 COLLATE utf8mb4_bin DEFAULT 'new' COMMENT '标签'";
    let schema = TableSchema {
        name: "t".into(),
        columns: vec![column],
        indexes: vec![],
        foreign_keys: vec![],
        ddl: format!(
            "CREATE TABLE t (\n  {} varchar(24){suffix}\n)",
            quote_identifier(kind, "label")
        ),
    };
    let mut draft = TableDraft::default();
    draft.stage_change(kind, &schema, "label", FieldAction::Type, "varchar(48)")?;
    assert!(
        draft
            .sql(kind, None, "t", Some(&schema))?
            .contains(&format!("varchar(48){suffix}"))
    );
    Ok(())
}

#[tokio::test]
async fn sqlite_table_rebuild_preserves_data_and_applies_constraints() -> Result<()> {
    let kind = &DatabaseKind::Sqlite;
    let driver = SqliteDriver::open(":memory:")?;
    driver
        .execute_sql(
            "CREATE TABLE parents (id INTEGER PRIMARY KEY); CREATE TABLE items (id INTEGER \
             PRIMARY KEY, label TEXT, parent_id INTEGER); CREATE INDEX idx_items_label ON items \
             (label); INSERT INTO parents VALUES (1); INSERT INTO items VALUES (10, 'alpha', 1);",
        )
        .await?;
    let schema = driver.describe_table("main", "items").await?;
    let mut draft = TableDraft::default();
    draft.stage_change(kind, &schema, "label", FieldAction::RequireValue, "")?;
    draft.add_foreign_key(
        Some(&schema),
        NewForeignKey {
            name: "fk_items_parent".into(),
            columns: vec!["parent_id".into()],
            referenced_table: "parents".into(),
            referenced_columns: vec!["id".into()],
            on_update: "NO ACTION".into(),
            on_delete: "CASCADE".into(),
        },
    )?;
    draft.add_check("chk_id_pos", "id > 0")?;
    let sql = draft.sql(kind, None, "items", Some(&schema))?;
    assert!(sql.contains("__tabula_rebuild_items"));
    assert!(sql.contains("CREATE INDEX main.\"idx_items_label\""));
    execute_design(&driver, kind, &sql).await?;

    let rows = driver
        .execute_sql("SELECT id, label, parent_id FROM items")
        .await?;
    assert_eq!(rows[0].rows.len(), 1);
    assert_eq!(rows[0].rows[0][1], DbValue::Text("alpha".into()));
    let after = driver.describe_table("main", "items").await?;
    assert!(!after.columns[1].nullable);
    assert_eq!(after.foreign_keys.len(), 1);
    assert_eq!(after.indexes.len(), 1);
    Ok(())
}

#[test]
fn composite_pk_comments_checks_and_sqlserver_sp_rename_generate_valid_ddl() -> Result<()> {
    let mut create = TableDraft::default();
    create.add_column(
        &DatabaseKind::Postgres,
        None,
        NewColumn {
            primary: true,
            comment: "tenant id",
            ..field("tenant_id", "BIGINT")
        },
    )?;
    create.add_column(
        &DatabaseKind::Postgres,
        None,
        NewColumn {
            primary: true,
            auto_increment: true,
            ..field("seq", "BIGINT")
        },
    )?;
    create.add_check("chk_seq", "seq > 0")?;
    assert!(create.add_check("bad", "seq > 0; DROP TABLE x").is_err());
    create.options.comment = Some("orders table".into());
    let pg_sql = create.sql(&DatabaseKind::Postgres, Some("shop"), "orders", None)?;
    assert!(pg_sql.contains("PRIMARY KEY (\"tenant_id\", \"seq\")"));
    assert!(pg_sql.contains("GENERATED BY DEFAULT AS IDENTITY"));
    assert!(pg_sql.contains("CONSTRAINT \"chk_seq\" CHECK (seq > 0)"));
    assert!(pg_sql.contains("COMMENT ON TABLE \"shop\".\"orders\" IS 'orders table';"));
    assert!(pg_sql.contains("COMMENT ON COLUMN \"shop\".\"orders\".\"tenant_id\" IS 'tenant id';"));

    let mssql_schema = TableSchema {
        name: "users".into(),
        columns: vec![TableColumn {
            name: "old_col".into(),
            data_type: "NVARCHAR(50)".into(),
            nullable: true,
            default_value: None,
            primary_key: false,
            extra: String::new(),
            comment: None,
        }],
        indexes: vec![],
        foreign_keys: vec![],
        ddl: String::new(),
    };
    let mut mssql = TableDraft::default();
    mssql.stage_change(
        &DatabaseKind::SqlServer,
        &mssql_schema,
        "old_col",
        FieldAction::Rename,
        "new_col",
    )?;
    let mssql_sql = mssql.sql(&DatabaseKind::SqlServer, None, "users", Some(&mssql_schema))?;
    assert_eq!(
        mssql_sql,
        "EXEC sp_rename N'[dbo].[users].[old_col]', N'new_col', N'COLUMN';"
    );
    Ok(())
}

#[test]
fn test_should_escape_backslashes_in_column_and_table_comments() -> Result<()> {
    for kind in [
        DatabaseKind::Mysql,
        DatabaseKind::Clickhouse,
        DatabaseKind::Snowflake,
    ] {
        assert_eq!(
            super::super::string_literal(&kind, r"path C:\'x\"),
            r"'path C:\\''x\\'"
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "local disposable Docker test database"]
async fn live_column_comments_change_nothing_else() -> Result<()> {
    use crate::studio::checks::{named, scratch};
    let db = scratch("TABULA_TEST_STUDIO_URI").await?;
    let kind = &db.kind;
    let ddl = match kind {
        DatabaseKind::Clickhouse => {
            "CREATE TABLE noted(id UInt32, label String DEFAULT 'x') ENGINE=MergeTree ORDER BY id"
        }
        DatabaseKind::Mysql | DatabaseKind::MariaDb => {
            "CREATE TABLE noted(id INT PRIMARY KEY AUTO_INCREMENT, label VARCHAR(20) DEFAULT \
             'it''s' NOT NULL COMMENT 'old')"
        }
        _ => "CREATE TABLE noted(id INT PRIMARY KEY, label VARCHAR(20) DEFAULT 'it''s' NOT NULL)",
    };
    db.driver.execute_sql(&named(kind, ddl)).await?;
    let original = db.schema("noted").await?;
    for text in [r"客户 O'Neil \ 路径", ""] {
        let schema = db.schema("noted").await?;
        let mut draft = TableDraft::default();
        for name in ["id", "label"] {
            let changed = draft.stage_change(kind, &schema, name, FieldAction::Comment, text);
            let same = schema
                .columns
                .iter()
                .any(|c| c.name == name && c.comment.as_deref().unwrap_or_default() == text);
            assert_eq!(changed.is_err(), same);
        }
        let namespace = (*kind == DatabaseKind::Postgres).then_some(db.namespace.as_str());
        let sql = draft.sql(kind, namespace, "noted", Some(&schema))?;
        execute_design(db.driver.as_ref(), kind, &sql).await?;
        let after = db.schema("noted").await?;
        for (old, new) in original.columns.iter().zip(&after.columns) {
            assert_eq!(new.comment.as_deref().unwrap_or_default(), text, "{sql}");
            let plain = |c: &TableColumn| TableColumn {
                comment: None,
                ..c.clone()
            };
            assert_eq!(plain(old), plain(new));
        }
    }
    db.driver
        .execute_sql(&named(kind, "DROP TABLE noted"))
        .await?;
    Ok(())
}
