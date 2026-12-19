use std::sync::Arc;

use super::*;
use crate::db::sqlite::SqliteDriver;

fn demo_sql() -> &'static str {
    "CREATE TABLE owners (tenant INTEGER NOT NULL,id INTEGER NOT NULL,name VARCHAR(90), PRIMARY \
     KEY(tenant,id));
    CREATE TABLE pets(id INTEGER PRIMARY KEY,tenant INTEGER NOT NULL, owner_id INTEGER NOT \
     NULL,note VARCHAR(90) DEFAULT 'ok',
        CONSTRAINT fk_owner FOREIGN KEY (tenant,owner_id) REFERENCES owners(tenant,id) ON DELETE \
     CASCADE);
    CREATE INDEX idx_owner ON pets (tenant,owner_id);
    INSERT INTO owners VALUES (4,1,'must not import');
    DROP TABLE owners;"
}

pub(super) async fn roundtrip(db: Source) -> Result<()> {
    let name = "pets".to_owned();
    let model = Document::parse_sql(name.clone(), db.kind.clone(), demo_sql())?;
    assert_eq!(model.entities.len(), 2);
    assert_eq!(model.entities[1].table.foreign_keys.len(), 2);
    let script = model.script(&db.kind)?;
    ensure!(!script.sql.contains("DROP") && !script.sql.contains("INSERT"));
    db.driver
        .execute_sql(&script.sql)
        .await
        .context("model DDL")?;
    ensure!(db.driver.count_rows("owners", None).await? == 0);
    let mut read = Document::reverse(&db, name, &CancellationToken::new()).await?;
    assert_eq!(read.entities.len(), 2);
    assert_eq!(read.entities[1].table.foreign_keys.len(), 2);
    let cols = read.entities[1]
        .table
        .foreign_keys
        .iter()
        .map(|f| f.referenced_column.as_str())
        .collect::<Vec<_>>();
    assert_eq!(cols, ["tenant", "id"]);
    assert!(
        read.entities[1]
            .table
            .indexes
            .iter()
            .any(|i| i.name == "idx_owner")
    );
    db.driver
        .execute_sql(
            "INSERT INTO owners VALUES(4,1,'Ada');INSERT INTO pets(id,tenant,owner_id) VALUES \
             (1,4,1)",
        )
        .await?;
    assert!(
        db.driver
            .execute_sql("INSERT INTO pets(id,tenant,owner_id) VALUES (2,6,7)")
            .await
            .is_err()
    );
    db.driver
        .execute_sql("DELETE FROM owners WHERE tenant=4 AND id=1")
        .await?;
    ensure!(
        db.driver.count_rows("pets", None).await? == 0,
        "cascade missing"
    );
    let partial = Document::reverse_selected(
        &db,
        "partial".into(),
        vec!["pets".into(), "pets".into()],
        &CancellationToken::new(),
    )
    .await?;
    ensure!(partial.entities.len() == 1);
    let partial_script = partial.script(&db.kind)?;
    ensure!(
        !partial_script.sql.contains("REFERENCES")
            && partial_script.warnings.iter().any(|w| w.contains("owners"))
    );
    let rebuild = read.difference(&db, &partial)?;
    ensure!(rebuild.sql.contains("owners") && !rebuild.sql.contains("CREATE TABLE pets"));
    let mut broken = partial;
    broken.missing.insert("owners".into());
    ensure!(read.difference(&db, &broken).is_err());
    let before = read.clone();
    read.field(
        1,
        None,
        column("nickname".into(), "VARCHAR(18)".into(), false, true),
    )?;
    let diff = read.difference(&db, &before)?;
    assert!(diff.sql.contains("ADD") && diff.sql.contains("nickname"));
    db.driver.execute_sql(&diff.sql).await?;
    ensure!(
        db.schema("pets")
            .await?
            .columns
            .iter()
            .any(|c| c.name == "nickname" && c.nullable)
    );
    db.driver
        .execute_sql("DROP TABLE pets;DROP TABLE owners;")
        .await?;
    let regenerated = before.script(&db.kind)?;
    db.driver
        .execute_sql(&regenerated.sql)
        .await
        .context("rebuild reversed definition")?;
    db.driver
        .execute_sql("DROP TABLE pets;DROP TABLE owners;")
        .await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_offline_composite_keys_and_additive_patch() -> Result<()> {
    let db = Source {
        driver: Arc::new(SqliteDriver::open(":memory:")?),
        kind: Db::Sqlite,
        namespace: "main".into(),
    };
    db.driver.execute_sql("PRAGMA foreign_keys=ON").await?;
    roundtrip(db).await
}
#[test]
fn rename_cascades_and_name_collisions_are_atomic() -> Result<()> {
    let mut model = Document::parse_sql("model".into(), Db::Sqlite, demo_sql())?;
    model.rename(0, "petOwner".into())?;
    model.field(
        0,
        Some(1),
        column("OwnerId".into(), "INTEGER".into(), true, false),
    )?;
    model.normalize(Naming::Snake, "t_")?;
    assert_eq!(
        model.entities[1].table.foreign_keys[1].referenced_column,
        "owner_id"
    );
    assert_eq!(
        model.entities[1].table.foreign_keys[1].referenced_table,
        "t_pet_owner"
    );
    model.remove_field(0, 1)?;
    assert!(model.entities[1].table.foreign_keys.is_empty());
    model.create("t pet owner".into())?;
    let names = model.table_names();
    assert!(model.normalize(Naming::Snake, "").is_err());
    assert_eq!(model.table_names(), names);
    Ok(())
}
#[test]
fn untrusted_catalog_strings_are_not_executed() -> Result<()> {
    let mut model = Document::parse_sql(
        "offline".into(),
        Db::Postgres,
        "CREATE TABLE acc (id int PRIMARY KEY, n TEXT);",
    )?;
    let t = &mut model.entities[0].table;
    t.ddl = "DROP TABLE important".into();
    t.columns[1].data_type = "INT); DROP TABLE important; --".into();
    t.columns[1].default_value = Some("'1'; DROP TABLE important; --".into());
    let script = model.script(&Db::Postgres)?;
    assert!(!script.sql.contains("DROP TABLE"));
    assert!(script.warnings.len() >= 2);
    Ok(())
}
#[test]
fn exports_editable_diagram_and_graphics() -> Result<()> {
    let mut model = Document::parse_sql("联络簿".into(), Db::Sqlite, demo_sql())?;
    model.rename(0, "客户 & 顾问".into())?;
    let d = model.drawing();
    assert_eq!(d.edges.len(), 2);
    let svg = d.svg();
    assert!(svg.contains("客户 &amp; 顾问"));
    assert!(render_graphic(FileKind::Pdf, svg.clone())?.starts_with(b"%PDF-"));
    assert!(render_graphic(FileKind::Png, svg)?.starts_with(b"\x89PNG"));
    model.level = Level::Conceptual;
    assert_eq!(model.drawing().edges.len(), 1);
    Ok(())
}
#[tokio::test]
#[ignore = "requires a disposable local database from scripts/docker-tests.py"]
async fn live_model_reverse_forward_and_difference() -> Result<()> {
    let db = crate::studio::checks::scratch("TABULA_TEST_STUDIO_URI").await?;
    roundtrip(db).await
}
