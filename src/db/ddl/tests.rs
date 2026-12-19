use super::*;
use crate::db::{DatabaseDriver, sqlite::SqliteDriver, value::DbValue};

fn field<'a>(name: &'a str, data_type: &'a str) -> NewColumn<'a> {
    NewColumn {
        name,
        data_type,
        default: "",
        not_null: false,
        primary: false,
        unique: false,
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
        [FieldAction::Rename]
    );
    let mut draft = TableDraft::default();
    assert!(
        draft
            .stage_change(kind, &original, "备注", FieldAction::Type, "INTEGER")
            .is_err()
    );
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
    assert_eq!(
        mysql_nullability(suffix, false)?,
        " CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL DEFAULT 'new' COMMENT '标签'"
    );
    assert_eq!(
        mysql_nullability(" DEFAULT NULL COMMENT 'NULL'", false)?,
        " NOT NULL COMMENT 'NULL'"
    );
    assert_eq!(
        mysql_nullability(" NOT NULL DEFAULT 'abc'", true)?,
        " NULL DEFAULT 'abc'"
    );
    Ok(())
}
