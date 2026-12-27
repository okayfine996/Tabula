//! PostgreSQL table metadata. The catalog supplies constraint definitions in
//! database order, including composite keys, CHECKs and deferrability.
use sqlx::postgres::{PgConnection, PgRow};

use super::*;
use crate::i18n::{tf, tr};

fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
fn literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

const COLUMN_SQL: &str = r#"
SELECT a.attname AS name, format_type(a.atttypid,a.atttypmod) AS data_type,
       NOT a.attnotnull AS nullable, pg_get_expr(d.adbin,d.adrelid) AS expression,
       a.attidentity::text AS identity_kind, a.attgenerated::text AS generated,
       EXISTS(SELECT 1 FROM pg_constraint k WHERE k.conrelid=t.oid
              AND k.contype='p' AND a.attnum=ANY(k.conkey)) AS primary_key,
       col_description(t.oid,a.attnum) AS comment,
       s.sequencename, s.last_value, s.start_value, s.increment_by
FROM pg_class t
JOIN pg_namespace n ON t.relnamespace=n.oid
JOIN pg_attribute a ON a.attrelid=t.oid AND a.attnum>0 AND NOT a.attisdropped
LEFT JOIN pg_attrdef d ON d.adrelid=t.oid AND d.adnum=a.attnum
LEFT JOIN pg_sequences s ON s.schemaname=n.nspname AND
      format('%I.%I',s.schemaname,s.sequencename)=pg_get_serial_sequence(format('%I.%I',n.nspname,t.relname),a.attname)
WHERE n.nspname=$1 AND t.relname=$2 ORDER BY a.attnum
"#;

const INDEX_SQL: &str = r#"
SELECT i.relname AS name, ix.indisunique AS is_unique,
       am.amname AS index_type, pg_get_indexdef(ix.indexrelid) AS ddl,
       EXISTS(SELECT 1 FROM pg_constraint c WHERE c.conindid=i.oid AND c.contype IN ('p','u','x')) AS from_constraint,
       coalesce(a.attname::text, pg_get_indexdef(ix.indexrelid,k.ord::int,true)) AS column_name,
       (ix.indpred IS NULL AND ix.indnkeyatts=ix.indnatts AND a.attname IS NOT NULL
        AND pg_get_indexdef(ix.indexrelid,k.ord::int,true) = quote_ident(a.attname)
        AND ix.indoption[k.ord::int-1]=0 AND ix.indcollation[k.ord::int-1]=a.attcollation
        AND EXISTS(SELECT 1 FROM pg_opclass oc WHERE oc.oid=ix.indclass[k.ord::int-1] AND oc.opcdefault)
        AND ix.indisvalid AND ix.indisready) AS simple,
       ix.indpred IS NOT NULL AS partial,
       t.oid::regclass::text AS rendered_table
FROM pg_class t JOIN pg_namespace n ON n.oid=t.relnamespace
JOIN pg_index ix ON ix.indrelid=t.oid JOIN pg_class i ON i.oid=ix.indexrelid
JOIN pg_am am ON am.oid=i.relam
JOIN LATERAL unnest(ix.indkey) WITH ORDINALITY k(attnum,ord) ON true
LEFT JOIN pg_attribute a ON a.attrelid=t.oid AND a.attnum=k.attnum
WHERE n.nspname=$1 AND t.relname=$2 ORDER BY i.relname,k.ord
"#;

const CONSTRAINT_SQL: &str = r#"
SELECT c.conname AS name,c.contype::text AS kind,pg_get_constraintdef(c.oid,false) AS ddl,
       c.confupdtype::text AS on_update,c.confdeltype::text AS on_delete,
       local_col.attname AS local_column, remote_col.attname AS remote_column,
       ref.relname AS remote_table, rn.nspname AS remote_schema,
       ref.oid::regclass::text AS rendered_reference
FROM pg_constraint c
JOIN pg_class t ON c.conrelid=t.oid JOIN pg_namespace n ON n.oid=t.relnamespace
LEFT JOIN pg_class ref ON c.confrelid=ref.oid LEFT JOIN pg_namespace rn ON rn.oid=ref.relnamespace
LEFT JOIN LATERAL unnest(c.conkey,c.confkey) WITH ORDINALITY pair(src,dst,ord) ON c.contype='f'
LEFT JOIN pg_attribute local_col ON local_col.attrelid=c.conrelid AND local_col.attnum=pair.src
LEFT JOIN pg_attribute remote_col ON remote_col.attrelid=c.confrelid AND remote_col.attnum=pair.dst
WHERE n.nspname=$1 AND t.relname=$2 AND c.contype IN ('p','c','u','x','f')
ORDER BY c.conname,pair.ord
"#;

fn action(code: &str) -> Result<String> {
    Ok(match code {
        "a" => "NO ACTION",
        "r" => "RESTRICT",
        "c" => "CASCADE",
        "n" => "SET NULL",
        "d" => "SET DEFAULT",
        _ => anyhow::bail!(tf!(
            "未知的 PostgreSQL 外键操作 {code}",
            "Unknown PostgreSQL foreign key action {code}"
        )),
    }
    .into())
}

async fn metadata(
    conn: &mut PgConnection,
    sql: &'static str,
    schema: &str,
    table: &str,
    logger: Option<&RawQueryLogger>,
) -> Result<Vec<PgRow>> {
    let started = std::time::Instant::now();
    let rows = sqlx::query(sql)
        .bind(schema)
        .bind(table)
        .fetch_all(conn)
        .await;
    record_raw_query(
        logger,
        sql,
        started,
        rows.as_ref().map_or(0, |r| r.len() as u64),
        rows.as_ref().err().map(ToString::to_string),
    );
    Ok(rows?)
}

fn column(row: &PgRow) -> Result<TableColumn> {
    let expression = row.try_get::<Option<String>, _>("expression")?;
    let generated: String = row.try_get("generated")?;
    let data_type: String = row.try_get("data_type")?;
    let extra = match row.try_get::<&str, _>("identity_kind")? {
        generation @ ("a" | "d") => {
            let mode = if generation == "a" {
                "ALWAYS"
            } else {
                "BY DEFAULT"
            };
            let start = row.try_get::<Option<i64>, _>("start_value")?.unwrap_or(1);
            let increment = row.try_get::<Option<i64>, _>("increment_by")?.unwrap_or(1);
            let options = if (start, increment) == (1, 1) {
                String::new()
            } else {
                format!(" (START WITH {start} INCREMENT BY {increment})")
            };
            format!("GENERATED {mode} AS IDENTITY{options}")
        }
        _ if !generated.is_empty() => {
            let storage = if generated == "v" {
                "VIRTUAL"
            } else {
                "STORED"
            };
            format!(
                "GENERATED ALWAYS AS ({}) {storage}",
                expression.as_deref().context(tr("缺少生成列表达式"))?
            )
        }
        _ if row.try_get::<Option<String>, _>("sequencename")?.is_some()
            && expression
                .as_deref()
                .is_some_and(|s| s.starts_with("nextval(")) =>
        {
            match data_type.as_str() {
                "integer" => "SERIAL",
                "bigint" => "BIGSERIAL",
                "smallint" => "SMALLSERIAL",
                _ => "",
            }
            .into()
        }
        _ => String::new(),
    };
    Ok(TableColumn {
        name: row.try_get("name")?,
        data_type,
        nullable: row.try_get("nullable")?,
        default_value: expression.filter(|_| generated.is_empty()),
        primary_key: row.try_get("primary_key")?,
        extra,
        comment: row.try_get("comment")?,
    })
}

fn column_sql(column: &TableColumn) -> String {
    let serial = column.extra.ends_with("SERIAL");
    let ty = if serial {
        &column.extra
    } else {
        &column.data_type
    };
    let mut sql = format!("  {} {}", ident(&column.name), ty);
    if column.extra.starts_with("GENERATED ") {
        sql.push(' ');
        sql.push_str(&column.extra);
    } else if !serial && let Some(default) = &column.default_value {
        sql.push_str(" DEFAULT ");
        sql.push_str(default);
    }
    if !column.nullable && !serial {
        sql.push_str(" NOT NULL");
    }
    sql
}

pub(super) async fn describe(
    pool: &PgPool,
    schema: &str,
    table: &str,
    logger: Option<&RawQueryLogger>,
    dump_data: Option<bool>,
) -> Result<(TableSchema, Vec<String>)> {
    let qualified = format!("{}.{}", ident(schema), ident(table));
    let mut tx = pool.begin().await?;
    // Render references fully qualified, including those in another schema.
    sqlx::query("SET LOCAL search_path = pg_catalog")
        .execute(&mut *tx)
        .await?;
    let fields = metadata(&mut tx, COLUMN_SQL, schema, table, logger).await?;
    let indices = metadata(&mut tx, INDEX_SQL, schema, table, logger).await?;
    let constraints = metadata(&mut tx, CONSTRAINT_SQL, schema, table, logger).await?;
    tx.commit().await?;
    let columns = fields.iter().map(column).collect::<Result<Vec<_>>>()?;
    let mut definitions = columns.iter().map(column_sql).collect::<Vec<_>>();
    let mut after_data = Vec::new();
    let mut foreign_keys = Vec::new();
    let mut names = std::collections::BTreeSet::new();
    for row in constraints {
        let name: String = row.try_get("name")?;
        let fk = row.try_get::<&str, _>("kind")? == "f";
        let mut def: String = row.try_get("ddl")?;
        if fk {
            let target: String = row.try_get("remote_table")?;
            let namespace: String = row.try_get("remote_schema")?;
            let printed: String = row.try_get("rendered_reference")?;
            def = def.replacen(
                &format!("REFERENCES {printed}("),
                &format!("REFERENCES {}.{}(", ident(&namespace), ident(&target)),
                1,
            );
            foreign_keys.push(ForeignKeySchema {
                name: name.clone(),
                column: row.try_get("local_column")?,
                referenced_table: target,
                referenced_schema: Some(namespace),
                referenced_column: row.try_get("remote_column")?,
                on_update: action(row.try_get("on_update")?)?,
                on_delete: action(row.try_get("on_delete")?)?,
            });
        }
        if names.insert(name.clone()) {
            let definition = format!("CONSTRAINT {} {def}", ident(&name));
            if fk && dump_data.is_some() {
                after_data.push(format!("ALTER TABLE {qualified} ADD {definition};"));
            } else {
                definitions.push(format!("  {definition}"));
            }
        }
    }
    let mut ddl = format!(
        "CREATE TABLE {qualified} (\n{}\n);",
        definitions.join(",\n")
    );
    let mut indexes = BTreeMap::new();
    for row in indices {
        let name: String = row.try_get("name")?;
        if !indexes.contains_key(&name) && !row.try_get::<bool, _>("from_constraint")? {
            let printed: String = row.try_get("rendered_table")?;
            let index_sql = row.try_get::<&str, _>("ddl")?.replacen(
                &format!(" ON {printed} "),
                &format!(" ON {qualified} "),
                1,
            );
            ddl.push_str(&format!("\n{index_sql};"));
        }
        let index = indexes.entry(name.clone()).or_insert(IndexSchema {
            name,
            unique: row.try_get("is_unique")?,
            index_type: row.try_get("index_type")?,
            columns: Vec::new(),
            simple: true,
            partial: row.try_get("partial")?,
        });
        index.simple &= row.try_get::<bool, _>("simple")?;
        index.columns.push(row.try_get("column_name")?);
    }
    for (column, field) in columns.iter().zip(&fields) {
        if let Some(comment) = &column.comment {
            ddl.push_str(&format!(
                "\nCOMMENT ON COLUMN {qualified}.{} IS {};",
                ident(&column.name),
                literal(comment)
            ));
        }
        if dump_data == Some(true)
            && (column.extra.ends_with("SERIAL") || column.extra.contains("AS IDENTITY"))
        {
            let sequence = format!(
                "pg_catalog.pg_get_serial_sequence({}, {})",
                literal(&qualified),
                literal(&column.name)
            );
            if let Some(last) = field.try_get::<Option<i64>, _>("last_value")? {
                after_data.push(format!(
                    "SELECT pg_catalog.setval({sequence}, {last}, true);"
                ));
            } else {
                // pg_sequences.last_value may be hidden without USAGE.
                let key = ident(&column.name);
                after_data.push(format!(
                    "SELECT pg_catalog.setval({sequence}, max({key}), true) FROM {qualified} \
                     HAVING max({key}) IS NOT NULL;"
                ));
            }
        }
    }
    Ok((
        TableSchema {
            name: table.into(),
            columns,
            indexes: indexes.into_values().collect(),
            foreign_keys,
            ddl,
        },
        after_data,
    ))
}

#[cfg(test)]
mod tests {
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::{
        export::{self, SqlDumpMode},
        restore,
    };

    #[tokio::test]
    #[ignore = "requires TABULA_TEST_POSTGRES_DUMP_URI pointing to an empty disposable PostgreSQL \
                database"]
    async fn postgres_driver_live_dump_round_trip() -> Result<()> {
        let uri = std::env::var("TABULA_TEST_POSTGRES_DUMP_URI")?;
        let settings = ConnectionConfig::from_uri("test", &uri)?;
        let url = url::Url::parse(&uri)?;
        let secret = url
            .password()
            .map(|s| percent_encoding::percent_decode_str(s).decode_utf8_lossy());
        let driver = Arc::new(NetworkDriver::connect(&settings, secret.as_deref(), None).await?);
        let schemas = driver.list_schemas().await?;
        let mut found = driver.list_tables("public").await?;
        found.extend(driver.list_views("public").await?);
        anyhow::ensure!(
            schemas == ["public"] && found.is_empty(),
            "use a separate empty test database, not one with {schemas:?} and {found:?}"
        );
        let schema = format!("tabula \"shop {}\"", std::process::id());
        let ns = ident(&schema);
        driver.execute_sql(&format!(r#"
            CREATE SCHEMA {ns};
            CREATE TABLE {ns}.customers (
                id bigserial PRIMARY KEY, store int NOT NULL, name text NOT NULL,
                CONSTRAINT account UNIQUE(store,id)
            );
            COMMENT ON COLUMN {ns}.customers.name IS '用户''s 名称';
            CREATE TABLE {ns}.orders (
                id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                shop integer, customer bigint, amount numeric(34,8) CHECK(amount>0),
                doubled numeric GENERATED ALWAYS AS (amount*2) STORED,
                tags text[], payload jsonb, raw bytea,
                CONSTRAINT buyer FOREIGN KEY(shop,customer) REFERENCES {ns}.customers(store,id)
                    ON UPDATE CASCADE ON DELETE RESTRICT DEFERRABLE INITIALLY DEFERRED
            );
            CREATE INDEX idx_positive ON {ns}.orders(amount DESC) WHERE amount>10;
            CREATE VIEW {ns}.details AS SELECT o.*, c.name FROM {ns}.orders o JOIN {ns}.customers c ON c.id=o.customer;
            INSERT INTO {ns}.customers (store,name) VALUES (9,'客户; O''Neil');
            INSERT INTO {ns}.orders (shop,customer,amount,tags,payload,raw)
                VALUES (9,1,12345678901234567890.01230000,ARRAY['ab','cd,ef'],'{{"test":true}}',decode('00ff','hex'));
        "#)).await?;
        {
            let mut scoped = settings.clone();
            scoped.schema = Some(schema.clone());
            let selected = NetworkDriver::connect(&scoped, secret.as_deref(), None).await?;
            let rows = selected
                .execute_sql("SELECT current_schema()::text, name FROM customers")
                .await?;
            assert_eq!(
                rows[0].rows[0],
                [
                    DbValue::Text(schema.clone()),
                    DbValue::Text("客户; O'Neil".into())
                ]
            );
        }
        let order_schema = driver.describe_table(&schema, "orders").await?;
        assert_eq!(order_schema.foreign_keys.len(), 2);
        let partial = order_schema.indexes.iter().filter(|index| index.partial);
        assert_eq!(
            partial.map(|index| &index.name).collect::<Vec<_>>(),
            ["idx_positive"]
        );
        assert_eq!(order_schema.foreign_keys[1].referenced_column, "id");
        assert!(order_schema.ddl.contains("DEFERRABLE INITIALLY DEFERRED"));
        let data = format!("SELECT * FROM {ns}.details ORDER BY id");
        let expected = driver.execute_sql(&data).await?;
        let folder = tempfile::tempdir()?;
        let (file, objects, rows) = export::dump_database_sql(
            driver.as_ref(),
            DatabaseKind::Postgres,
            "",
            SqlDumpMode::StructureAndData,
            folder.path().join("shop.sql"),
            CancellationToken::new(),
            Arc::new(AtomicU64::new(0)),
        )
        .await?;
        assert_eq!((objects, rows), (3, 2));
        driver
            .execute_sql(&format!("DROP SCHEMA {ns} CASCADE"))
            .await?;
        let (tx, _) = tokio::sync::watch::channel(0);
        restore::restore_sql_file(
            file,
            driver.clone(),
            DatabaseKind::Postgres,
            tx,
            CancellationToken::new(),
            false,
        )
        .await?;
        let actual = driver.execute_sql(&data).await?;
        assert_eq!(expected[0].rows, actual[0].rows);
        let restored = driver.describe_table(&schema, "orders").await?;
        assert_eq!(order_schema.ddl, restored.ddl);
        assert_eq!(
            driver.describe_table(&schema, "customers").await?.columns[2]
                .comment
                .as_deref(),
            Some("用户's 名称")
        );
        let inserted = driver
            .execute_sql(&format!(
                "INSERT INTO {ns}.customers (store,name) VALUES (9,'new') RETURNING id;
            INSERT INTO {ns}.orders (shop,customer,amount) VALUES (9,2,100) RETURNING id"
            ))
            .await?;
        assert_eq!(inserted[0].rows[0][0], DbValue::Int(2));
        assert_eq!(inserted[1].rows[0][0], DbValue::Int(2));

        use crate::db::ddl::{FieldAction, TableDraft, execute_design};
        let kind = &DatabaseKind::Postgres;
        driver
            .execute_sql(&format!(
                "CREATE TABLE {ns}.edit_fixture (id serial PRIMARY KEY, label text, amount \
                 integer DEFAULT 1, memo text); INSERT INTO {ns}.edit_fixture(label) \
                 VALUES('x'),('x');"
            ))
            .await?;
        let original = driver.describe_table(&schema, "edit_fixture").await?;
        let mut draft = TableDraft::default();
        draft.stage_change(kind, &original, "label", FieldAction::Rename, "新 label")?;
        draft.stage_change(kind, &original, "amount", FieldAction::Type, "bigint")?;
        draft.stage_change(kind, &original, "memo", FieldAction::SetDefault, "'客户'")?;
        draft.add_index(
            Some(&original),
            "idx_label",
            &["新 label".into(), "amount".into()],
            true,
        )?;
        let sql = |d: &TableDraft| d.sql(kind, Some(&schema), "edit_fixture", Some(&original));
        assert!(
            execute_design(driver.as_ref(), kind, &sql(&draft)?)
                .await
                .is_err()
        );
        let rolled_back = driver.describe_table(&schema, "edit_fixture").await?;
        assert_eq!(rolled_back.ddl, original.ddl);
        draft.indexes[0].2 = false;
        execute_design(driver.as_ref(), kind, &sql(&draft)?).await?;
        let changed = driver.describe_table(&schema, "edit_fixture").await?;
        assert_eq!(changed.columns[1].name, "新 label");
        assert!(changed.columns[2].data_type.eq_ignore_ascii_case("bigint"));
        assert!(
            changed.columns[3]
                .default_value
                .as_deref()
                .is_some_and(|d| d.contains("客户"))
        );
        assert!(
            changed
                .indexes
                .iter()
                .any(|index| index.columns == ["新 label", "amount"])
        );
        driver
            .execute_sql(&format!("DROP SCHEMA {ns} CASCADE"))
            .await?;
        Ok(())
    }
}
